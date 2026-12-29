//! TCP connection manager, one connection per peer, keyed by `UserId`.
//!
//! Flow: connect/accept -> Noise XX handshake -> `Hello` exchange (identifies the peer,
//! checked against the TOFU store) -> reader/writer tasks.
//!
//! Duplicate connections (both sides dialing at once) are resolved deterministically:
//! the connection dialed by the smaller `UserId` wins, on both sides.

use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use anyhow::{anyhow, bail, Context, Result};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadHalf, WriteHalf},
    net::{TcpListener, TcpStream},
    sync::mpsc,
    task::AbortHandle,
    time::{sleep, timeout},
};

use crate::{
    identity::{Identity, UserId},
    model::Profile,
    protocol::{Packet, CAPS},
    secure::{self, RemoteKey, SecureReader, SecureWriter},
    trust::{Trust, TrustStore},
};

const OUTBOX: usize = 256;
const EVENTS: usize = 256;
const IO_TIMEOUT: Duration = Duration::from_secs(5);
/// `connect_any` starts the dial to each further address this long after the previous one.
const DIAL_STAGGER: Duration = Duration::from_millis(250);
/// A single packet write that takes longer than this means the peer stopped reading: drop the link.
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);
/// TCP keepalive idle time and probe interval: a half-open link (Wi-Fi drop, powered-off peer) is
/// detected after roughly a minute and then reported as `Disconnected`.
const KEEPALIVE_IDLE: Duration = Duration::from_secs(10);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub enum NetEvent {
    /// A peer finished the handshake (also fires again if a connection is replaced).
    Connected(Profile),
    Disconnected(UserId),
    Packet { from: UserId, packet: Packet },
    /// A known peer presented a different key than the one we pinned (e.g. it reinstalled). The new key
    /// was accepted and pinned automatically; fires right after that peer's `Connected`.
    KeyChanged(UserId),
}

struct Conn {
    conn_id: u64,
    dialer: UserId,
    tx: mpsc::Sender<Packet>,
    reader: AbortHandle,
    /// Remote IP of the TCP connection (None for in-memory test streams).
    ip: Option<IpAddr>,
    /// Capability bits the peer announced in its `Hello`.
    caps: u32,
}

struct Inner {
    my_id: UserId,
    me: Mutex<Profile>,
    private_key: [u8; 32],
    trust: Mutex<TrustStore>,
    conns: Mutex<HashMap<UserId, Conn>>,
    events: mpsc::Sender<NetEvent>,
    next_id: AtomicU64,
    listener: Mutex<Option<AbortHandle>>,
}

/// Cheap to clone; all clones share the same connections.
#[derive(Clone)]
pub struct Network {
    inner: Arc<Inner>,
    local_addr: SocketAddr,
}

impl Network {
    /// Listen on `listen` (use port 0 for any free port) and return the event stream.
    /// `me.id` must equal `identity.id`.
    pub async fn start(
        me: Profile,
        identity: &Identity,
        trust: TrustStore,
        listen: SocketAddr,
    ) -> Result<(Network, mpsc::Receiver<NetEvent>)> {
        debug_assert_eq!(me.id, identity.id);
        let listener = TcpListener::bind(listen).await?;
        let local_addr = listener.local_addr()?;
        let (events, rx) = mpsc::channel(EVENTS);
        let inner = Arc::new(Inner {
            my_id: me.id.clone(),
            me: Mutex::new(me),
            private_key: *identity.private_key(),
            trust: Mutex::new(trust),
            conns: Mutex::new(HashMap::new()),
            events,
            next_id: AtomicU64::new(1),
            listener: Mutex::new(None),
        });
        let task = tokio::spawn(accept_loop(inner.clone(), listener));
        *inner.listener.lock().unwrap() = Some(task.abort_handle());
        Ok((Network { inner, local_addr }, rx))
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn local_port(&self) -> u16 {
        self.local_addr.port()
    }

    /// Dial a peer; returns its `UserId` once the handshake is done.
    pub async fn connect(&self, addr: SocketAddr) -> Result<UserId> {
        let stream = timeout(IO_TIMEOUT, TcpStream::connect(addr))
            .await
            .context("connect timed out")??;
        stream.set_nodelay(true)?;
        enable_keepalive(&stream);
        establish(self.inner.clone(), stream, true, Some(addr.ip())).await
    }

    /// Dial a peer that may be reachable on several networks. Each address is dialled `DIAL_STAGGER` after
    /// the one before it, without waiting for that one to fail; the first TCP connection wins, the rest are
    /// dropped, and the handshake runs on the winner.
    pub async fn connect_any(&self, addrs: &[SocketAddr]) -> Result<UserId> {
        let mut dials = tokio::task::JoinSet::new();
        for (i, addr) in addrs.iter().copied().enumerate() {
            dials.spawn(async move {
                sleep(DIAL_STAGGER * i as u32).await;
                let stream = timeout(IO_TIMEOUT, TcpStream::connect(addr)).await.context("connect timed out")??;
                Ok::<_, anyhow::Error>((stream, addr))
            });
        }
        let mut last = anyhow!("no address to dial");
        while let Some(done) = dials.join_next().await {
            match done {
                Ok(Ok((stream, addr))) => {
                    dials.abort_all();
                    stream.set_nodelay(true)?;
                    enable_keepalive(&stream);
                    return establish(self.inner.clone(), stream, true, Some(addr.ip())).await;
                }
                Ok(Err(e)) => last = e,
                Err(_) => {}
            }
        }
        Err(last)
    }

    pub async fn send(&self, to: &UserId, packet: Packet) -> Result<()> {
        let tx = self
            .inner
            .conns
            .lock()
            .unwrap()
            .get(to)
            .map(|c| c.tx.clone())
            .with_context(|| format!("not connected to {to}"))?;
        tx.send(packet).await.map_err(|_| anyhow!("connection closed"))
    }

    /// IP address the live connection to `id` goes to or comes from (used to aim voice UDP at it).
    pub fn peer_ip(&self, id: &UserId) -> Option<IpAddr> {
        self.inner.conns.lock().unwrap().get(id).and_then(|c| c.ip)
    }

    /// Whether the live connection to `id` announced all bits of `cap` (false if not connected).
    pub fn peer_supports(&self, id: &UserId, cap: u32) -> bool {
        self.inner.conns.lock().unwrap().get(id).is_some_and(|c| c.caps & cap == cap)
    }

    pub fn is_connected(&self, id: &UserId) -> bool {
        self.inner.conns.lock().unwrap().contains_key(id)
    }

    pub fn peers(&self) -> Vec<UserId> {
        self.inner.conns.lock().unwrap().keys().cloned().collect()
    }

    /// Our current profile (sent in `Hello` to new connections).
    pub fn profile(&self) -> Profile {
        self.inner.me.lock().unwrap().clone()
    }

    /// Change our profile (name, avatar, status, group) and tell every connected peer.
    /// Setting `Status::Stealth` makes peers show us as offline (see `presence`).
    /// The id cannot change.
    pub async fn set_profile(&self, profile: Profile) -> Result<()> {
        if profile.id != self.inner.my_id {
            bail!("cannot change own id");
        }
        *self.inner.me.lock().unwrap() = profile.clone();
        let senders: Vec<_> =
            self.inner.conns.lock().unwrap().values().map(|c| c.tx.clone()).collect();
        for tx in senders {
            // Never wait on one slow peer: queue directly, or hand a full queue to its own task.
            match tx.try_send(Packet::ProfileUpdate(profile.clone())) {
                Err(mpsc::error::TrySendError::Full(p)) => {
                    tokio::spawn(async move {
                        let _ = tx.send(p).await;
                    });
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Stop listening and close every connection (no events are emitted).
    pub fn shutdown(&self) {
        if let Some(h) = self.inner.listener.lock().unwrap().take() {
            h.abort();
        }
        for (_, c) in self.inner.conns.lock().unwrap().drain() {
            c.reader.abort();
        }
    }
}

fn enable_keepalive(stream: &TcpStream) {
    let ka = socket2::TcpKeepalive::new()
        .with_time(KEEPALIVE_IDLE)
        .with_interval(KEEPALIVE_INTERVAL);
    if let Err(e) = socket2::SockRef::from(stream).set_tcp_keepalive(&ka) {
        tracing::debug!("cannot enable TCP keepalive: {e}");
    }
}

async fn accept_loop(inner: Arc<Inner>, listener: TcpListener) {
    loop {
        match listener.accept().await {
            Ok((stream, remote)) => {
                let _ = stream.set_nodelay(true);
                enable_keepalive(&stream);
                let inner = inner.clone();
                tokio::spawn(async move {
                    if let Err(e) = establish(inner, stream, false, Some(remote.ip())).await {
                        tracing::debug!("incoming connection failed: {e:#}");
                    }
                });
            }
            Err(e) => {
                tracing::warn!("accept failed: {e}");
                sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

type Handshaken<S> = (Profile, u32, RemoteKey, SecureReader<ReadHalf<S>>, SecureWriter<WriteHalf<S>>);

/// Noise handshake, then exchange `Hello` over the encrypted channel.
async fn handshake<S>(stream: S, inner: &Inner, initiator: bool) -> Result<Handshaken<S>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (mut rd, mut wr, remote) =
        timeout(IO_TIMEOUT, secure::handshake(stream, &inner.private_key, initiator))
            .await
            .context("noise handshake timed out")??;
    let hello = Packet::Hello { profile: inner.me.lock().unwrap().clone(), caps: CAPS };
    wr.write_packet(&hello).await?;
    let first = timeout(IO_TIMEOUT, rd.read_packet()).await.context("hello timed out")??;
    match first {
        Packet::Hello { profile, caps } => Ok((profile, caps, remote, rd, wr)),
        other => bail!("expected Hello, got {other:?}"),
    }
}

async fn establish<S>(inner: Arc<Inner>, stream: S, outgoing: bool, ip: Option<IpAddr>) -> Result<UserId>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (peer, caps, remote_key, rd, wr) = handshake(stream, &inner, outgoing).await?;
    if peer.id == inner.my_id {
        bail!("refusing connection to self");
    }
    // A changed key is accepted on purpose (trusted-LAN decision: peers reinstall, and a prompt nobody
    // can reach is worse): pin the new key and report it to the user as a chat event.
    let key_changed = {
        let mut store = inner.trust.lock().unwrap();
        let changed = store.check_and_remember(&peer.id, &remote_key)? == Trust::Mismatch;
        if changed {
            store.forget(&peer.id)?;
            store.check_and_remember(&peer.id, &remote_key)?;
        }
        changed
    };

    let peer_id = peer.id.clone();
    let dialer = if outgoing { inner.my_id.clone() } else { peer_id.clone() };
    let conn_id = inner.next_id.fetch_add(1, Ordering::SeqCst);
    let (tx, rx) = mpsc::channel(OUTBOX);

    {
        let mut conns = inner.conns.lock().unwrap();
        if let Some(old) = conns.get(&peer_id) {
            if old.dialer < dialer {
                return Ok(peer_id); // existing connection wins; new one is dropped
            }
            old.reader.abort(); // replaced (its tx is dropped below, closing the writer)
        }
        // Spawned while holding the lock so a fast-ending reader can't clean up before we insert.
        let reader = tokio::spawn(read_loop(inner.clone(), peer_id.clone(), conn_id, rd));
        tokio::spawn(write_loop(inner.clone(), peer_id.clone(), conn_id, wr, rx));
        conns.insert(peer_id.clone(), Conn { conn_id, dialer, tx, reader: reader.abort_handle(), ip, caps });
    }

    let _ = inner.events.send(NetEvent::Connected(peer)).await;
    if key_changed {
        let _ = inner.events.send(NetEvent::KeyChanged(peer_id.clone())).await;
    }
    Ok(peer_id)
}

async fn read_loop<S>(inner: Arc<Inner>, peer: UserId, conn_id: u64, mut rd: SecureReader<ReadHalf<S>>)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    while let Ok(packet) = rd.read_packet().await {
        let ev = NetEvent::Packet { from: peer.clone(), packet };
        if inner.events.send(ev).await.is_err() {
            break;
        }
    }
    close_conn(&inner, peer, conn_id, false).await;
}

/// Remove `peer`'s connection if it is still the one with `conn_id`, and report it as closed.
/// `abort_reader` is false when called from the reader itself (it must not cancel its own event).
async fn close_conn(inner: &Inner, peer: UserId, conn_id: u64, abort_reader: bool) {
    let removed = {
        let mut conns = inner.conns.lock().unwrap();
        match conns.get(&peer) {
            Some(c) if c.conn_id == conn_id => conns.remove(&peer),
            _ => None,
        }
    };
    if let Some(c) = removed {
        if abort_reader {
            c.reader.abort();
        }
        let _ = inner.events.send(NetEvent::Disconnected(peer)).await;
    }
}

async fn write_loop<S>(
    inner: Arc<Inner>,
    peer: UserId,
    conn_id: u64,
    mut wr: SecureWriter<WriteHalf<S>>,
    mut rx: mpsc::Receiver<Packet>,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    while let Some(p) = rx.recv().await {
        if !matches!(timeout(WRITE_TIMEOUT, wr.write_packet(&p)).await, Ok(Ok(_))) {
            // Write failed or stalled: tear the connection down so senders stop queueing into it.
            close_conn(&inner, peer, conn_id, true).await;
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{model::Status, protocol::write_packet};
    use uuid::Uuid;

    fn profile(name: &str) -> Profile {
        Profile {
            id: UserId(format!("{name}@t")),
            name: name.into(),
            avatar: None,
            status: Status::Online,
            role: None,
            display_name: String::new(),
        }
    }

    async fn node_with(identity: &Identity, name: &str) -> (Network, mpsc::Receiver<NetEvent>) {
        Network::start(profile(name), identity, TrustStore::in_memory(), "127.0.0.1:0".parse().unwrap())
            .await
            .unwrap()
    }

    async fn node(name: &str) -> (Network, mpsc::Receiver<NetEvent>) {
        let identity = Identity::generate(UserId(format!("{name}@t"))).unwrap();
        node_with(&identity, name).await
    }

    async fn recv(rx: &mut mpsc::Receiver<NetEvent>) -> NetEvent {
        timeout(Duration::from_secs(3), rx.recv()).await.expect("timed out").expect("closed")
    }

    fn text(s: &str) -> Packet {
        Packet::Text { id: Uuid::new_v4(), group: None, text: s.into() }
    }

    /// Send until the other side reports a Text packet (tolerates transient reconnects).
    async fn deliver(from: &Network, to: &UserId, rx: &mut mpsc::Receiver<NetEvent>) -> bool {
        for _ in 0..20 {
            let _ = from.send(to, text("ping")).await;
            let end = tokio::time::Instant::now() + Duration::from_millis(100);
            while let Ok(Some(ev)) = timeout(end - tokio::time::Instant::now(), rx.recv()).await {
                if matches!(ev, NetEvent::Packet { packet: Packet::Text { .. }, .. }) {
                    return true;
                }
            }
        }
        false
    }

    #[tokio::test]
    async fn connect_and_exchange() {
        let (a, mut ra) = node("a").await;
        let (b, mut rb) = node("b").await;
        let id_b = a.connect(b.local_addr()).await.unwrap();
        assert_eq!(id_b, UserId("b@t".into()));

        assert!(matches!(recv(&mut ra).await, NetEvent::Connected(p) if p.name == "b"));
        assert!(matches!(recv(&mut rb).await, NetEvent::Connected(p) if p.name == "a"));
        assert!(a.is_connected(&id_b));

        a.send(&id_b, text("hello")).await.unwrap();
        match recv(&mut rb).await {
            NetEvent::Packet { from, packet: Packet::Text { text, .. } } => {
                assert_eq!(from, UserId("a@t".into()));
                assert_eq!(text, "hello");
            }
            e => panic!("unexpected {e:?}"),
        }
        b.send(&UserId("a@t".into()), text("back")).await.unwrap();
        assert!(matches!(recv(&mut ra).await, NetEvent::Packet { .. }));
    }

    #[tokio::test]
    async fn disconnect_event() {
        let (a, mut ra) = node("a").await;
        let (b, _rb) = node("b").await;
        let id_b = a.connect(b.local_addr()).await.unwrap();
        assert!(matches!(recv(&mut ra).await, NetEvent::Connected(_)));
        b.shutdown();
        assert!(matches!(recv(&mut ra).await, NetEvent::Disconnected(id) if id == id_b));
        assert!(a.peers().is_empty());
        assert!(a.send(&id_b, text("x")).await.is_err());
    }

    #[tokio::test]
    async fn simultaneous_dial_ends_with_one_working_connection() {
        let (a, mut ra) = node("a").await;
        let (b, mut rb) = node("b").await;
        let (id_a, id_b) = (UserId("a@t".into()), UserId("b@t".into()));
        let (r1, r2) = tokio::join!(a.connect(b.local_addr()), b.connect(a.local_addr()));
        r1.unwrap();
        r2.unwrap();
        assert!(deliver(&a, &id_b, &mut rb).await);
        assert!(deliver(&b, &id_a, &mut ra).await);
        assert_eq!(a.peers().len(), 1);
        assert_eq!(b.peers().len(), 1);
    }

    #[tokio::test]
    async fn plaintext_peer_rejected() {
        let (a, mut ra) = node("a").await;
        let mut raw = TcpStream::connect(a.local_addr()).await.unwrap();
        write_packet(&mut raw, &Packet::Ack { id: Uuid::new_v4() }).await.unwrap();
        assert!(timeout(Duration::from_millis(300), ra.recv()).await.is_err());
        assert!(a.peers().is_empty());
    }

    #[tokio::test]
    async fn changed_key_is_accepted_and_reported_after_connected() {
        let (a, mut ra) = node("a").await;
        let id_b = UserId("b@t".into());

        let first = Identity::generate(id_b.clone()).unwrap();
        let (b1, _rb1) = node_with(&first, "b").await;
        a.connect(b1.local_addr()).await.unwrap();
        assert!(matches!(recv(&mut ra).await, NetEvent::Connected(_)));
        b1.shutdown();
        assert!(matches!(recv(&mut ra).await, NetEvent::Disconnected(_)));

        // Same id, brand-new key.
        let impostor = Identity::generate(id_b.clone()).unwrap();
        let (b2, _rb2) = node_with(&impostor, "b").await;
        a.connect(b2.local_addr()).await.unwrap();
        assert!(matches!(recv(&mut ra).await, NetEvent::Connected(_)));
        assert!(matches!(recv(&mut ra).await, NetEvent::KeyChanged(id) if id == id_b));
        assert!(a.is_connected(&id_b));
    }
}
