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
    time::{Duration, Instant},
};

use tokio::{
    net::UdpSocket,
    task::JoinHandle,
    time::{interval, MissedTickBehavior},
};

use super::{
    fanout::Fanout,
    i420::{VIDEO_H, VIDEO_W},
    playback::Playback,
    session::{receive_loop, Counters, VideoKeys},
    slot::FrameSlot,
};
use crate::identity::UserId;

/// 30 frames per second.
const SEND_EVERY: Duration = Duration::from_millis(33);

struct Link {
    socket: Arc<UdpSocket>,
    addr: SocketAddr,
    keys: Arc<VideoKeys>,
    /// We lost a frame of this peer and want a keyframe from them.
    need_key: Arc<AtomicBool>,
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
                    let Some((seq, frame)) = outgoing.take_newer(seen) else { continue };
                    seen = seq;
                    let targets: Vec<_> = links.lock().unwrap().values().map(|l| (l.socket.clone(), l.addr, l.keys.clone())).collect();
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
                    if out.keyframe {
                        // diagnosis (19.6): big keyframes go out back to back; the receivers' logs show what survived
                        let bytes: usize = out.packets.iter().map(|p| p.chunk.len()).sum();
                        crate::debuglog::info(format!("video tx keyframe {}: {} packets, {bytes} bytes, {} links", out.frame_id, out.packets.len(), targets.len()));
                    }
                    for (socket, addr, keys) in targets {
                        for bytes in out.seal(&keys) {
                            let _ = socket.send_to(&bytes, addr).await;
                        }
                    }
                }
            }
        });
        GroupVideo { links, sending, key_wanted, send }
    }

    /// Start talking video with `peer`: their pictures go into `incoming`. Replaces an older link to the same peer.
    pub fn add_link(&self, peer: UserId, socket: UdpSocket, addr: SocketAddr, keys: Arc<VideoKeys>, incoming: FrameSlot) {
        let socket = Arc::new(socket);
        let need_key = Arc::new(AtomicBool::new(false));
        let recv = tokio::spawn(receive_loop(
            socket.clone(),
            addr,
            keys.clone(),
            incoming,
            Arc::new(Mutex::new(Playback::default())),
            need_key.clone(),
            Arc::new(Counters::default()),
            Instant::now(),
        ));
        self.key_wanted.store(true, Ordering::Relaxed); // the newcomer needs a keyframe to start
        if let Some(old) = self.links.lock().unwrap().insert(peer, Link { socket, addr, keys, need_key, recv }) {
            old.recv.abort();
        }
    }

    pub fn remove_link(&self, peer: &UserId) {
        if let Some(old) = self.links.lock().unwrap().remove(peer) {
            old.recv.abort();
        }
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
