//! Group video: our one outgoing stream, encoded once (`Fanout`) and sent over every link, and one
//! receiver per link (one link per remote participant, each with its own socket and `VideoKeys`).
//! The engine adds a link when the key exchange with a peer is done and removes it when the peer
//! leaves; pictures of each peer land in that peer's `FrameSlot`.

use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use tokio::{
    net::UdpSocket,
    task::JoinHandle,
    time::{interval, MissedTickBehavior},
};

use super::{
    fanout::Fanout,
    i420::{VIDEO_H, VIDEO_W},
    session::{receive_loop, Counters, VideoKeys, VideoStats},
    slot::FrameSlot,
};
use crate::identity::UserId;

/// 30 frames per second.
const SEND_EVERY: Duration = Duration::from_millis(33);
/// A large picture (keyframe) goes out in bursts of this many packets per link (under 40 KB, so it
/// fits a 64 KB socket buffer), with a pause between bursts.
const BURST: usize = 32;
const BURST_GAP: Duration = Duration::from_millis(5);
/// Requested receive buffer (the OS may cap it).
const RECV_BUFFER: usize = 1 << 20;

struct Link {
    socket: Arc<UdpSocket>,
    addr: SocketAddr,
    keys: Arc<VideoKeys>,
    /// We lost a frame of this peer and want a keyframe from them.
    need_key: Arc<AtomicBool>,
    counters: Arc<Counters>,
    recv: JoinHandle<()>,
}

pub struct GroupVideo {
    links: Arc<Mutex<HashMap<UserId, Link>>>,
    sending: Arc<AtomicBool>,
    /// Someone asked for a keyframe (or joined, or our camera came back): the next picture is one for all.
    key_wanted: Arc<AtomicBool>,
    send: JoinHandle<()>,
}

impl GroupVideo {
    /// Send the pictures put into `outgoing` to every link. Needs a tokio runtime; runs until drop.
    pub fn start(outgoing: FrameSlot) -> GroupVideo {
        let links: Arc<Mutex<HashMap<UserId, Link>>> = Arc::default();
        let sending = Arc::new(AtomicBool::new(true));
        let key_wanted = Arc::new(AtomicBool::new(true));
        let send = tokio::spawn({
            let (links, sending, key_wanted) = (links.clone(), sending.clone(), key_wanted.clone());
            async move {
                let fanout = match Fanout::new(VIDEO_W, VIDEO_H) {
                    Ok(f) => Arc::new(Mutex::new(f)),
                    Err(e) => {
                        tracing::warn!("video encoder unavailable: {e:#}");
                        return;
                    }
                };
                let mut tick = interval(SEND_EVERY);
                tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
                let mut seen = 0u64;
                loop {
                    tick.tick().await;
                    if links.lock().unwrap().is_empty() {
                        continue; // nobody yet: leave the picture for the first link
                    }
                    let Some((seq, frame)) = outgoing.take_newer(seen) else { continue };
                    seen = seq;
                    let targets: Vec<_> = links.lock().unwrap().values().map(|l| (l.socket.clone(), l.addr, l.keys.clone(), l.counters.clone())).collect();
                    if targets.is_empty() || !sending.load(Ordering::Relaxed) {
                        continue; // nobody to send to, or camera off
                    }
                    let force = key_wanted.swap(false, Ordering::Relaxed);
                    let fo = fanout.clone();
                    let out = match tokio::task::spawn_blocking(move || fo.lock().unwrap().encode(&frame, force)).await {
                        Ok(Ok(Some(o))) => o,
                        Ok(Ok(None)) => {
                            key_wanted.fetch_or(force, Ordering::Relaxed);
                            continue;
                        }
                        Ok(Err(e)) => {
                            tracing::warn!("video frame not sent: {e:#}");
                            continue;
                        }
                        Err(_) => continue,
                    };
                    let sealed: Vec<_> = targets.into_iter().map(|(socket, addr, keys, counters)| (socket, addr, out.seal(&keys), counters)).collect();
                    for start in (0..out.packets.len()).step_by(BURST) {
                        if start > 0 {
                            tokio::time::sleep(BURST_GAP).await;
                        }
                        for (socket, addr, datagrams, _) in &sealed {
                            for bytes in datagrams.iter().skip(start).take(BURST) {
                                let _ = socket.send_to(bytes, *addr).await;
                            }
                        }
                    }
                    for (.., counters) in &sealed {
                        counters.sent();
                    }
                }
            }
        });
        GroupVideo { links, sending, key_wanted, send }
    }

    /// Start talking video with `peer`: their pictures go into `incoming`. Replaces an older link to the same peer.
    pub fn add_link(&self, peer: UserId, socket: UdpSocket, addr: SocketAddr, keys: Arc<VideoKeys>, incoming: FrameSlot) {
        if let Err(e) = socket2::SockRef::from(&socket).set_recv_buffer_size(RECV_BUFFER) {
            tracing::debug!("video receive buffer not enlarged: {e}");
        }
        let socket = Arc::new(socket);
        let need_key = Arc::new(AtomicBool::new(false));
        let counters = Arc::new(Counters::default());
        let recv = tokio::spawn(receive_loop(
            socket.clone(),
            addr,
            keys.clone(),
            incoming,
            need_key.clone(),
            counters.clone(),
        ));
        self.key_wanted.store(true, Ordering::Relaxed); // the newcomer needs a keyframe to start
        if let Some(old) = self.links.lock().unwrap().insert(peer, Link { socket, addr, keys, need_key, counters, recv }) {
            old.recv.abort();
        }
    }

    pub fn remove_link(&self, peer: &UserId) {
        if let Some(old) = self.links.lock().unwrap().remove(peer) {
            old.recv.abort();
        }
    }

    /// Counters of the link to `peer`.
    pub fn stats(&self, peer: &UserId) -> Option<VideoStats> {
        let links = self.links.lock().unwrap();
        links.get(peer).map(|l| l.counters.snapshot())
    }

    /// Camera on / off; coming back on makes the next picture a keyframe.
    pub fn set_sending(&self, on: bool) {
        if on && !self.sending.load(Ordering::Relaxed) {
            self.key_wanted.store(true, Ordering::Relaxed);
        }
        self.sending.store(on, Ordering::Relaxed);
    }

    /// A peer asked for a keyframe.
    pub fn request_keyframe(&self) {
        self.key_wanted.store(true, Ordering::Relaxed);
    }

    /// Peers whose video lost a frame since the last call: ask each for a keyframe.
    pub fn take_need_keyframe(&self) -> Vec<UserId> {
        self.links.lock().unwrap().iter().filter(|(_, l)| l.need_key.swap(false, Ordering::Relaxed)).map(|(p, _)| p.clone()).collect()
    }
}

impl Drop for GroupVideo {
    fn drop(&mut self) {
        self.send.abort();
        for l in self.links.lock().unwrap().values() {
            l.recv.abort();
        }
    }
}
