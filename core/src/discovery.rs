//! Custom UDP broadcast peer discovery.
//!
//! Every peer periodically broadcasts an `Announce` (id + TCP port). On start a peer
//! broadcasts a `Probe`; others answer with a unicast `Announce`. `Bye` removes a peer
//! immediately; silent peers expire after `peer_timeout`. Stealth = listen only.
//!
//! One peer can be heard on several networks at once (Wi-Fi + cable, several adapters): every
//! address it announces from is kept, each expires on its own, and the peer is only lost when the
//! last one is gone.

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    time::{Duration, Instant},
};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use tokio::{
    net::UdpSocket,
    sync::{mpsc, oneshot, watch},
    task::JoinHandle,
    time,
};
use uuid::Uuid;

use crate::{identity::UserId, DISCOVERY_PORT};

const MAGIC: &[u8; 4] = b"LNCR";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Beacon {
    /// Random per run; lets us ignore our own broadcasts.
    instance: Uuid,
    id: UserId,
    tcp_port: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum DiscoveryMsg {
    Announce(Beacon),
    Probe { instance: Uuid },
    Bye { instance: Uuid, id: UserId },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerInfo {
    pub id: UserId,
    /// Every address the peer announced from, one per network it can be reached on (first heard first).
    pub addrs: Vec<IpAddr>,
    pub tcp_port: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiscoveryEvent {
    PeerFound(PeerInfo),
    PeerLost(UserId),
}

#[derive(Clone, Debug)]
pub struct DiscoveryConfig {
    pub id: UserId,
    /// Our TCP listening port, advertised to peers.
    pub tcp_port: u16,
    /// UDP port to listen on.
    pub port: u16,
    /// Where to send announcements/probes. Empty = automatic: every interface's broadcast address,
    /// looked up again on each announcement so a Wi-Fi switch or new interface is picked up.
    pub targets: Vec<SocketAddr>,
    pub announce_interval: Duration,
    pub peer_timeout: Duration,
}

impl DiscoveryConfig {
    pub fn new(id: UserId, tcp_port: u16) -> Self {
        DiscoveryConfig {
            id,
            tcp_port,
            port: DISCOVERY_PORT,
            targets: Vec::new(),
            announce_interval: Duration::from_secs(5),
            peer_timeout: Duration::from_secs(16),
        }
    }
}

/// Limited broadcast plus each IPv4 interface's directed broadcast address.
pub fn broadcast_targets(port: u16) -> Vec<SocketAddr> {
    let mut v = vec![SocketAddr::new(Ipv4Addr::BROADCAST.into(), port)];
    if let Ok(ifaces) = if_addrs::get_if_addrs() {
        for i in ifaces.iter().filter(|i| !i.is_loopback()) {
            if let if_addrs::IfAddr::V4(a) = &i.addr {
                if let Some(b) = a.broadcast {
                    let t = SocketAddr::new(b.into(), port);
                    if !v.contains(&t) {
                        v.push(t);
                    }
                }
            }
        }
    }
    v
}

/// The configured targets, or the current broadcast addresses when none are configured.
fn targets_for(cfg: &DiscoveryConfig) -> Vec<SocketAddr> {
    if cfg.targets.is_empty() {
        broadcast_targets(cfg.port)
    } else {
        cfg.targets.clone()
    }
}

// ---------- peer table ----------

struct Entry {
    tcp_port: u16,
    /// One per network the peer announces from, with when it was last heard there.
    addrs: Vec<(IpAddr, Instant)>,
}

#[derive(Default)]
struct PeerTable(HashMap<UserId, Entry>);

impl PeerTable {
    /// Record an announce heard from `ip`. True if the peer is new or its port or set of addresses changed.
    fn touch(&mut self, id: &UserId, ip: IpAddr, tcp_port: u16, now: Instant) -> bool {
        let Some(e) = self.0.get_mut(id) else {
            self.0.insert(id.clone(), Entry { tcp_port, addrs: vec![(ip, now)] });
            return true;
        };
        let mut changed = e.tcp_port != tcp_port;
        e.tcp_port = tcp_port;
        match e.addrs.iter_mut().find(|(a, _)| *a == ip) {
            Some(slot) => slot.1 = now,
            None => {
                e.addrs.push((ip, now));
                changed = true;
            }
        }
        changed
    }

    fn info(&self, id: &UserId) -> Option<PeerInfo> {
        self.0.get(id).map(|e| PeerInfo { id: id.clone(), addrs: e.addrs.iter().map(|(a, _)| *a).collect(), tcp_port: e.tcp_port })
    }

    fn remove(&mut self, id: &UserId) -> bool {
        self.0.remove(id).is_some()
    }

    /// Forget addresses not heard for `timeout`. A peer left with none is lost; one that only lost some
    /// gets an updated `PeerFound` (the engine replaces its address list).
    fn expire(&mut self, now: Instant, timeout: Duration) -> Vec<DiscoveryEvent> {
        let mut out = Vec::new();
        let ids: Vec<UserId> = self.0.keys().cloned().collect();
        for id in ids {
            let Some(e) = self.0.get_mut(&id) else { continue };
            let before = e.addrs.len();
            e.addrs.retain(|(_, seen)| now.duration_since(*seen) <= timeout);
            if e.addrs.is_empty() {
                self.0.remove(&id);
                out.push(DiscoveryEvent::PeerLost(id));
            } else if e.addrs.len() != before {
                out.extend(self.info(&id).map(DiscoveryEvent::PeerFound));
            }
        }
        out
    }
}

// ---------- service ----------

pub struct Discovery {
    stealth: watch::Sender<bool>,
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl Discovery {
    pub async fn start(cfg: DiscoveryConfig) -> Result<(Discovery, mpsc::Receiver<DiscoveryEvent>)> {
        let socket = bind_socket(cfg.port)?;
        let (ev_tx, ev_rx) = mpsc::channel(64);
        let (stealth_tx, stealth_rx) = watch::channel(false);
        let (stop_tx, stop_rx) = oneshot::channel();
        let task = tokio::spawn(run(socket, cfg, ev_tx, stealth_rx, stop_rx));
        Ok((Discovery { stealth: stealth_tx, stop: stop_tx, task }, ev_rx))
    }

    /// Stealth: stop announcing (peers see us leave) but keep listening.
    pub fn set_stealth(&self, on: bool) {
        let _ = self.stealth.send(on);
    }

    /// Say goodbye and stop. Dropping the handle also stops the service.
    pub async fn shutdown(self) {
        let _ = self.stop.send(());
        let _ = self.task.await;
    }
}

fn bind_socket(port: u16) -> Result<UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_reuse_address(true)?;
    #[cfg(all(unix, not(any(target_os = "solaris", target_os = "illumos"))))]
    s.set_reuse_port(true)?;
    s.set_broadcast(true)?;
    s.set_nonblocking(true)?;
    s.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)).into())?;
    Ok(UdpSocket::from_std(s.into())?)
}

fn encode(msg: &DiscoveryMsg) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    out.extend(postcard::to_stdvec(msg).unwrap_or_default());
    out
}

fn decode(buf: &[u8]) -> Option<DiscoveryMsg> {
    buf.strip_prefix(MAGIC.as_slice()).and_then(|b| postcard::from_bytes(b).ok())
}

async fn send_all(socket: &UdpSocket, targets: &[SocketAddr], bytes: &[u8]) {
    for t in targets {
        if let Err(e) = socket.send_to(bytes, t).await {
            tracing::debug!("discovery send to {t} failed: {e}");
        }
    }
}

async fn run(
    socket: UdpSocket,
    cfg: DiscoveryConfig,
    events: mpsc::Sender<DiscoveryEvent>,
    mut stealth_rx: watch::Receiver<bool>,
    mut stop: oneshot::Receiver<()>,
) {
    let instance = Uuid::new_v4();
    let announce = encode(&DiscoveryMsg::Announce(Beacon {
        instance,
        id: cfg.id.clone(),
        tcp_port: cfg.tcp_port,
    }));
    let bye = encode(&DiscoveryMsg::Bye { instance, id: cfg.id.clone() });

    let mut table = PeerTable::default();
    let mut stealth = *stealth_rx.borrow();
    let mut announce_tick = time::interval(cfg.announce_interval);
    let mut sweep_tick = time::interval(cfg.peer_timeout / 3);
    let mut buf = [0u8; 2048];
    let mut out: Vec<DiscoveryEvent> = Vec::new();
    let mut targets = targets_for(&cfg);

    send_all(&socket, &targets, &encode(&DiscoveryMsg::Probe { instance })).await;

    loop {
        tokio::select! {
            _ = &mut stop => break,
            _ = announce_tick.tick() => {
                targets = targets_for(&cfg);
                if !stealth { send_all(&socket, &targets, &announce).await; }
            }
            _ = sweep_tick.tick() => {
                out.extend(table.expire(Instant::now(), cfg.peer_timeout));
            }
            r = stealth_rx.changed() => {
                if r.is_err() { break; }
                let on = *stealth_rx.borrow();
                if on != stealth {
                    stealth = on;
                    send_all(&socket, &targets, if on { &bye } else { &announce }).await;
                }
            }
            r = socket.recv_from(&mut buf) => {
                let Ok((n, src)) = r else { continue };
                match decode(&buf[..n]) {
                    Some(DiscoveryMsg::Announce(b)) if b.instance != instance => {
                        if table.touch(&b.id, src.ip(), b.tcp_port, Instant::now()) {
                            out.extend(table.info(&b.id).map(DiscoveryEvent::PeerFound));
                        }
                    }
                    Some(DiscoveryMsg::Probe { instance: i }) if i != instance && !stealth => {
                        let _ = socket.send_to(&announce, src).await;
                    }
                    Some(DiscoveryMsg::Bye { instance: i, id }) if i != instance => {
                        if table.remove(&id) {
                            out.push(DiscoveryEvent::PeerLost(id));
                        }
                    }
                    _ => {}
                }
            }
        }
        for ev in out.drain(..) {
            if events.send(ev).await.is_err() {
                return;
            }
        }
    }
    if !stealth {
        send_all(&socket, &targets, &bye).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uid(s: &str) -> UserId {
        UserId(s.into())
    }

    #[test]
    fn table_touch_and_expire() {
        let mut t = PeerTable::default();
        let t0 = Instant::now();
        let ip = IpAddr::from(Ipv4Addr::LOCALHOST);
        assert!(t.touch(&uid("a"), ip, 1, t0));
        assert!(!t.touch(&uid("a"), ip, 1, t0), "same info is not a change");
        assert!(t.touch(&uid("a"), ip, 2, t0), "port change is a change");
        assert!(t.expire(t0, Duration::from_secs(5)).is_empty());
        let gone = t.expire(t0 + Duration::from_secs(6), Duration::from_secs(5));
        assert_eq!(gone, vec![DiscoveryEvent::PeerLost(uid("a"))]);
        assert!(!t.remove(&uid("a")));
    }

    #[test]
    fn foreign_packets_ignored() {
        assert!(decode(b"garbage").is_none());
        assert!(decode(b"LNCR\xff\xff").is_none());
    }

    fn free_port() -> u16 {
        std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
    }

    fn cfg(id: &str, tcp: u16, port: u16, peer_port: u16) -> DiscoveryConfig {
        DiscoveryConfig {
            id: uid(id),
            tcp_port: tcp,
            port,
            targets: vec![SocketAddr::from((Ipv4Addr::LOCALHOST, peer_port))],
            announce_interval: Duration::from_millis(100),
            peer_timeout: Duration::from_secs(2),
        }
    }

    async fn next(rx: &mut mpsc::Receiver<DiscoveryEvent>) -> DiscoveryEvent {
        time::timeout(Duration::from_secs(3), rx.recv()).await.expect("timed out").expect("closed")
    }

    #[tokio::test]
    async fn two_instances_see_each_other() {
        let (pa, pb) = (free_port(), free_port());
        let (a, mut rx_a) = Discovery::start(cfg("a@x", 1111, pa, pb)).await.unwrap();
        let (b, mut rx_b) = Discovery::start(cfg("b@x", 2222, pb, pa)).await.unwrap();

        match next(&mut rx_a).await {
            DiscoveryEvent::PeerFound(p) => {
                assert_eq!(p.id, uid("b@x"));
                assert_eq!(p.tcp_port, 2222);
            }
            e => panic!("unexpected {e:?}"),
        }
        match next(&mut rx_b).await {
            DiscoveryEvent::PeerFound(p) => assert_eq!(p.id, uid("a@x")),
            e => panic!("unexpected {e:?}"),
        }

        // Stealth: B disappears for A, but B still sees A.
        b.set_stealth(true);
        assert_eq!(next(&mut rx_a).await, DiscoveryEvent::PeerLost(uid("b@x")));
        b.set_stealth(false);
        assert!(matches!(next(&mut rx_a).await, DiscoveryEvent::PeerFound(p) if p.id == uid("b@x")));

        // Clean shutdown says goodbye.
        b.shutdown().await;
        assert_eq!(next(&mut rx_a).await, DiscoveryEvent::PeerLost(uid("b@x")));
        a.shutdown().await;
    }
}
