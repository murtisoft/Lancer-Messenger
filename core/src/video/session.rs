//! Video over encrypted UDP, next to the voice session (own socket, own keys). Sending: the newest
//! frame of the `outgoing` slot is letterboxed to 1280x720, VP8-encoded and cut into packets
//! (`fanout::Fanout`, encoded once), sealed and sent up to 30 times a second. Receiving: packets are
//! opened, `Reassembler` rebuilds frames, complete ones are decoded into the `incoming` slot.
//! After a lost frame or a decode error the receiver (`receiver::Receiver`) skips delta frames until a keyframe arrives and
//! raises `take_need_keyframe`; the engine relays that to the peer (`Packet::KeyframeRequest`), whose
//! session gets `request_keyframe`. Lost packets cost frames, never a stall.
//!
//! Keys: HKDF from the same call secret as the voice keys but with another salt, one key per
//! direction. Nonce = frame id + chunk index, unique per direction (ids only repeat after 2^32 frames).

use std::{
    net::SocketAddr,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use anyhow::{anyhow, ensure, Result};
use chacha20poly1305::{
    aead::{Aead, KeyInit, Payload},
    ChaCha20Poly1305, Key, Nonce,
};
use hkdf::Hkdf;
use sha2::Sha256;
use tokio::{
    net::UdpSocket,
    task::JoinHandle,
    time::{interval, MissedTickBehavior},
};

use super::{
    fanout::Fanout,
    i420::{VIDEO_H, VIDEO_W},
    packet::{VideoPacket, HEADER_LEN},
    playback::{Playback, Verdict},
    receiver::{Receiver, RxOut},
    slot::FrameSlot,
};
use crate::audio::crypto::SECRET_LEN;

const SALT: &[u8] = b"lancer-video-v1";
const TAG_LEN: usize = 16;
const MAX_DATAGRAM: usize = 1500;
/// 30 frames per second.
const SEND_EVERY: Duration = Duration::from_millis(33);

/// One key per direction, derived from the call secret.
pub struct VideoKeys {
    send: ChaCha20Poly1305,
    recv: ChaCha20Poly1305,
}

impl VideoKeys {
    pub fn derive(secret: &[u8; SECRET_LEN], is_caller: bool) -> VideoKeys {
        let hk = Hkdf::<Sha256>::new(Some(SALT), secret);
        let key = |info: &[u8]| {
            let mut k = [0u8; 32];
            hk.expand(info, &mut k).expect("32 bytes is a valid HKDF output length");
            ChaCha20Poly1305::new(Key::from_slice(&k))
        };
        let (c2e, e2c) = (key(b"caller->callee"), key(b"callee->caller"));
        if is_caller {
            VideoKeys { send: c2e, recv: e2c }
        } else {
            VideoKeys { send: e2c, recv: c2e }
        }
    }

    /// `[header][encrypted chunk + 16-byte tag]`; the header stays readable but is authenticated.
    pub fn seal(&self, p: &VideoPacket) -> Result<Vec<u8>> {
        let mut out = p.encode();
        let header: [u8; HEADER_LEN] = out[..HEADER_LEN].try_into().unwrap();
        let sealed = self
            .send
            .encrypt(&nonce(p.frame_id, p.index), Payload { msg: &p.chunk, aad: &header })
            .map_err(|_| anyhow!("video encryption failed"))?;
        out.truncate(HEADER_LEN);
        out.extend_from_slice(&sealed);
        Ok(out)
    }

    pub fn open(&self, bytes: &[u8]) -> Result<VideoPacket> {
        ensure!(bytes.len() > HEADER_LEN + TAG_LEN, "video packet too short ({} bytes)", bytes.len());
        let (header, body) = bytes.split_at(HEADER_LEN);
        let frame_id = u32::from_be_bytes(header[0..4].try_into().unwrap());
        let index = u16::from_be_bytes(header[4..6].try_into().unwrap());
        let plain = self
            .recv
            .decrypt(&nonce(frame_id, index), Payload { msg: body, aad: header })
            .map_err(|_| anyhow!("video packet failed authentication"))?;
        let mut raw = header.to_vec();
        raw.extend_from_slice(&plain);
        VideoPacket::decode(&raw)
    }
}

fn nonce(frame_id: u32, index: u16) -> Nonce {
    let mut n = [0u8; 12];
    n[6..10].copy_from_slice(&frame_id.to_be_bytes());
    n[10..].copy_from_slice(&index.to_be_bytes());
    *Nonce::from_slice(&n)
}

#[derive(Default)]
pub(super) struct Counters {
    frames_sent: AtomicU64,
    frames_received: AtomicU64,
    frames_dropped: AtomicU64,
    bad_packets: AtomicU64,
    bytes_sent: AtomicU64,
}

/// A snapshot of the counters of a `VideoSession`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VideoStats {
    pub frames_sent: u64,
    pub frames_received: u64,
    /// Frames that never completed (lost packets).
    pub frames_dropped: u64,
    /// Packets that failed authentication or parsing, and frames that failed to decode.
    pub bad_packets: u64,
    pub bytes_sent: u64,
    /// Received pictures shown per second (see `Playback`).
    pub fps_in: f32,
}

pub struct VideoSession {
    sending: Arc<AtomicBool>,
    /// The peer asked for a keyframe (or our camera just came back): the next frame is one.
    key_wanted: Arc<AtomicBool>,
    /// We lost a frame and want the peer to send a keyframe.
    need_key: Arc<AtomicBool>,
    counters: Arc<Counters>,
    playback: Arc<Mutex<Playback>>,
    started: Instant,
    tasks: Vec<JoinHandle<()>>,
}

impl VideoSession {
    /// Send the frames put into `outgoing`, show what the peer sends in `incoming`. Runs until
    /// `stop` or drop (needs a tokio runtime).
    pub fn start(socket: UdpSocket, peer: SocketAddr, keys: Arc<VideoKeys>, outgoing: FrameSlot, incoming: FrameSlot) -> VideoSession {
        let socket = Arc::new(socket);
        let sending = Arc::new(AtomicBool::new(true));
        let key_wanted = Arc::new(AtomicBool::new(true)); // the first picture is a keyframe anyway
        let need_key = Arc::new(AtomicBool::new(false));
        let counters = Arc::new(Counters::default());
        let playback = Arc::new(Mutex::new(Playback::default()));
        let started = Instant::now();

        let send_task = tokio::spawn({
            let (socket, keys, sending, counters, key_wanted) = (socket.clone(), keys.clone(), sending.clone(), counters.clone(), key_wanted.clone());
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
                    if !sending.load(Ordering::Relaxed) {
                        continue; // camera off: frames are read but never sent
                    }
                    let force = key_wanted.swap(false, Ordering::Relaxed);
                    let fo = fanout.clone();
                    let encoded = tokio::task::spawn_blocking(move || fo.lock().unwrap().encode(&frame, force)).await;
                    let out = match encoded {
                        Ok(Ok(Some(o))) => o,
                        Ok(Ok(None)) => {
                            key_wanted.fetch_or(force, Ordering::Relaxed); // dropped by rate control: keep the wish
                            continue;
                        }
                        Ok(Err(e)) => {
                            tracing::warn!("video frame not sent: {e:#}");
                            continue;
                        }
                        Err(_) => continue,
                    };
                    for bytes in out.seal(&keys) {
                        counters.bytes_sent.fetch_add(bytes.len() as u64, Ordering::Relaxed);
                        let _ = socket.send_to(&bytes, peer).await;
                    }
                    counters.frames_sent.fetch_add(1, Ordering::Relaxed);
                }
            }
        });

        let recv_task = tokio::spawn(receive_loop(socket.clone(), peer, keys.clone(), incoming, playback.clone(), need_key.clone(), counters.clone(), started));

        VideoSession { sending, key_wanted, need_key, counters, playback, started, tasks: vec![send_task, recv_task] }
    }

    /// Pause or resume sending (camera off / on); receiving goes on.
    pub fn set_sending(&self, on: bool) {
        if on && !self.sending.load(Ordering::Relaxed) {
            self.key_wanted.store(true, Ordering::Relaxed); // the peer lost track while we were off
        }
        self.sending.store(on, Ordering::Relaxed);
    }

    /// The peer asked for a keyframe: the next picture we send is one.
    pub fn request_keyframe(&self) {
        self.key_wanted.store(true, Ordering::Relaxed);
    }

    /// True once if we lost a frame and the peer should be asked for a keyframe (see `Engine::request_keyframe`).
    pub fn take_need_keyframe(&self) -> bool {
        self.need_key.swap(false, Ordering::Relaxed)
    }

    pub fn stats(&self) -> VideoStats {
        let c = &self.counters;
        VideoStats {
            frames_sent: c.frames_sent.load(Ordering::Relaxed),
            frames_received: c.frames_received.load(Ordering::Relaxed),
            frames_dropped: c.frames_dropped.load(Ordering::Relaxed),
            bad_packets: c.bad_packets.load(Ordering::Relaxed),
            bytes_sent: c.bytes_sent.load(Ordering::Relaxed),
            fps_in: self.playback.lock().unwrap().fps(self.started.elapsed().as_millis() as u64),
        }
    }

    pub fn stop(&mut self) {
        for t in self.tasks.drain(..) {
            t.abort();
        }
    }
}

/// Receive side of one link: open datagrams from `peer`, feed a `Receiver`, show pictures in `incoming`.
/// Runs until its task is aborted.
#[allow(clippy::too_many_arguments)]
pub(super) async fn receive_loop(
    socket: Arc<UdpSocket>,
    peer: SocketAddr,
    keys: Arc<VideoKeys>,
    incoming: FrameSlot,
    playback: Arc<Mutex<Playback>>,
    need_key: Arc<AtomicBool>,
    counters: Arc<Counters>,
    started: Instant,
) {
    let on_decoded = {
        let (counters, playback, need_key) = (counters.clone(), playback.clone(), need_key.clone());
        move |out: RxOut| {
            if out.decode_error {
                counters.bad_packets.fetch_add(1, Ordering::Relaxed);
            }
            if out.need_key {
                need_key.store(true, Ordering::Relaxed);
            }
            if let Some((id, frame)) = out.frame {
                let now = started.elapsed().as_millis() as u64;
                if playback.lock().unwrap().offer(id, now) == Verdict::Show {
                    incoming.put(frame);
                    counters.frames_received.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    };
    let mut rx = match Receiver::new(peer.to_string(), on_decoded) {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("video decoder unavailable: {e}");
            return;
        }
    };
    let mut buf = vec![0u8; MAX_DATAGRAM];
    loop {
        let (n, from) = match socket.recv_from(&mut buf).await {
            Ok(got) => got,
            Err(e) => {
                if let Some(wait) = crate::audio::util::recv_backoff(&e) {
                    tokio::time::sleep(wait).await; // a failure that keeps coming must not spin the CPU
                }
                continue;
            }
        };
        if from != peer {
            continue; // not our call partner
        }
        let packet = match keys.open(&buf[..n]) {
            Ok(p) => p,
            Err(e) => {
                counters.bad_packets.fetch_add(1, Ordering::Relaxed);
                tracing::debug!("dropped a video packet: {e:#}");
                continue;
            }
        };
        let out = rx.push(packet, Instant::now());
        counters.frames_dropped.store(rx.dropped_frames(), Ordering::Relaxed);
        if out.need_key {
            need_key.store(true, Ordering::Relaxed);
        }
    }
}

impl Drop for VideoSession {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::crypto::new_secret;
    use crate::video::frame::Frame;

    fn packet(frame_id: u32, index: u16) -> VideoPacket {
        VideoPacket { frame_id, index, count: index + 1, codec: crate::video::packet::CODEC_JPEG, keyframe: false, chunk: vec![1, 2, 3, 4, 5] }
    }

    fn pair() -> (VideoKeys, VideoKeys) {
        let s = new_secret();
        (VideoKeys::derive(&s, true), VideoKeys::derive(&s, false))
    }

    #[test]
    fn sealed_packets_open_on_the_other_side_in_both_directions() {
        let (caller, callee) = pair();
        let p = packet(0x0102_0304, 2);
        let sealed = caller.seal(&p).unwrap();
        assert_eq!(sealed.len(), HEADER_LEN + p.chunk.len() + TAG_LEN);
        assert_eq!(&sealed[..HEADER_LEN], &p.encode()[..HEADER_LEN], "the header stays readable");
        assert_ne!(&sealed[HEADER_LEN..HEADER_LEN + 5], &p.chunk[..], "the chunk is encrypted");
        assert_eq!(callee.open(&sealed).unwrap(), p);
        assert_eq!(caller.open(&callee.seal(&p).unwrap()).unwrap(), p);
    }

    #[test]
    fn a_sender_cannot_open_its_own_packets_and_a_wrong_secret_fails() {
        let (caller, callee) = pair();
        let sealed = caller.seal(&packet(1, 0)).unwrap();
        assert!(caller.open(&sealed).is_err(), "one key per direction");
        let stranger = VideoKeys::derive(&new_secret(), false);
        assert!(stranger.open(&sealed).is_err());
        assert!(callee.open(&sealed).is_ok());
    }

    #[test]
    fn tampering_with_header_or_body_is_detected() {
        let (caller, callee) = pair();
        let sealed = caller.seal(&packet(1, 0)).unwrap();
        for at in [0, 5, HEADER_LEN, sealed.len() - 1] {
            let mut bad = sealed.clone();
            bad[at] ^= 1;
            assert!(callee.open(&bad).is_err(), "byte {at}");
        }
        assert!(callee.open(&sealed[..HEADER_LEN + TAG_LEN]).is_err(), "too short");
    }

    #[tokio::test]
    async fn two_sessions_exchange_frames_over_loopback_and_pause() {
        let (sa, sb) = (UdpSocket::bind("127.0.0.1:0").await.unwrap(), UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let (addr_a, addr_b) = (sa.local_addr().unwrap(), sb.local_addr().unwrap());
        let secret = new_secret();
        let (out_a, in_a, out_b, in_b) = (FrameSlot::new(), FrameSlot::new(), FrameSlot::new(), FrameSlot::new());
        let a = VideoSession::start(sa, addr_b, Arc::new(VideoKeys::derive(&secret, true)), out_a.clone(), in_a);
        let b = VideoSession::start(sb, addr_a, Arc::new(VideoKeys::derive(&secret, false)), out_b, in_b.clone());

        out_a.put(Frame::solid(320, 240, [200, 30, 30]).unwrap());
        let mut got = None;
        for _ in 0..150 {
            if let Some((_, f)) = in_b.latest() {
                got = Some(f);
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let f = got.expect("no frame arrived within 3 s");
        assert_eq!((f.width(), f.height()), (VIDEO_W, VIDEO_H));
        assert!(f.pixel(640, 360).unwrap()[0] > 150, "still red after VP8");
        tokio::time::sleep(Duration::from_millis(100)).await; // let the sender finish its counters
        let (sent, received) = (a.stats().frames_sent, b.stats().frames_received);
        assert!(sent >= 1 && received >= 1 && b.stats().bad_packets == 0);

        // camera off: new frames are read but not sent
        a.set_sending(false);
        out_a.put(Frame::solid(320, 240, [0, 0, 255]).unwrap());
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(a.stats().frames_sent, sent);
        assert_eq!(b.stats().frames_received, received);
    }
}
