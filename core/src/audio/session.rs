//! One running voice call: microphone -> `TxPipeline` -> UDP -> peer, and peer -> UDP ->
//! `RxPipeline` -> speaker. Two small tokio tasks (send, receive) and the speaker pulling the voice itself; the call ends with `stop()` or when the
//! session is dropped. The caller keeps the `Mic` and `Speaker` alive (their streams are not `Send`)
//! and passes in their handles.

use std::{
    net::SocketAddr,
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use anyhow::Result;
use tokio::{
    net::UdpSocket,
    task::JoinHandle,
    time::{interval, MissedTickBehavior},
};

use super::{
    crypto::VoiceKeys,
    jitter::JitterStats,
    mic::MicHandle,
    opus::FRAME_LEN,
    pipeline::{RxPipeline, TxPipeline},
    speaker::SpeakerHandle,
    util::recv_backoff,
    vad::VoiceGate,
};

/// How often the microphone buffer is emptied (two or three 20 ms frames at most).
const CAPTURE_EVERY: Duration = Duration::from_millis(10);
/// `CAPTURE_EVERY` in milliseconds (the time step of the voice gate).
const CAPTURE_MS: u32 = 10;
/// Stored in `vad` while voice activity is off.
const VAD_OFF: f32 = f32::NAN;
/// Larger than any UDP voice datagram we make.
const MAX_DATAGRAM: usize = 1500;

pub struct VoiceSession {
    muted: Arc<AtomicBool>,
    /// Voice activity threshold as `f32` bits; NaN = off (send always).
    vad: Arc<AtomicU32>,
    deafened: Arc<AtomicBool>,
    mic: MicHandle,
    rx: Arc<Mutex<RxPipeline>>,
    speaker: SpeakerHandle,
    tasks: Vec<JoinHandle<()>>,
}

impl VoiceSession {
    /// Start talking to `peer` over `socket` (already bound; the peer must send from `peer`).
    pub fn start(
        socket: UdpSocket,
        peer: SocketAddr,
        keys: Arc<VoiceKeys>,
        mic: MicHandle,
        speaker: SpeakerHandle,
    ) -> Result<VoiceSession> {
        let socket = Arc::new(socket);
        let muted = Arc::new(AtomicBool::new(false));
        let vad = Arc::new(AtomicU32::new(VAD_OFF.to_bits()));
        let deafened = Arc::new(AtomicBool::new(false));
        let rx = Arc::new(Mutex::new(RxPipeline::new(keys.clone())?));
        let mut tx = TxPipeline::new(keys)?;

        let send_task = tokio::spawn({
            let (socket, mic, muted, vad) = (socket.clone(), mic.clone(), muted.clone(), vad.clone());
            async move {
                let mut tick = interval(CAPTURE_EVERY);
                tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
                let mut scratch = vec![0f32; FRAME_LEN * 4];
                let mut gate = VoiceGate::default();
                loop {
                    tick.tick().await;
                    let got = mic.read(&mut scratch);
                    if muted.load(Ordering::Relaxed) {
                        tx.discard_pending(); // read but never sent
                        continue;
                    }
                    let threshold = f32::from_bits(vad.load(Ordering::Relaxed));
                    if threshold.is_nan() {
                        gate.reset(); // voice activity off: send everything
                    } else if !gate.update(mic.level(), threshold, CAPTURE_MS) {
                        tx.discard_pending(); // too quiet: read but not sent
                        continue;
                    }
                    match tx.push(&scratch[..got]) {
                        Ok(packets) => {
                            for p in packets {
                                let _ = socket.send_to(&p, peer).await;
                            }
                        }
                        Err(e) => tracing::warn!("voice send failed: {e:#}"),
                    }
                }
            }
        });

        let recv_task = tokio::spawn({
            let (socket, rx) = (socket.clone(), rx.clone());
            async move {
                let keys = rx.lock().unwrap().keys();
                let mut buf = vec![0u8; MAX_DATAGRAM];
                loop {
                    let (n, from) = match socket.recv_from(&mut buf).await {
                        Ok(got) => got,
                        Err(e) => {
                            if let Some(wait) = recv_backoff(&e) {
                                tokio::time::sleep(wait).await; // a failure that keeps coming must not spin the CPU
                            }
                            continue;
                        }
                    };
                    if from != peer {
                        continue; // not our call partner
                    }
                    match keys.open(&buf[..n]) {
                        Ok(packet) => {
                            rx.lock().unwrap().accept(packet); // the lock is held for one queue insert only
                        }
                        Err(e) => tracing::debug!("dropped a voice packet: {e:#}"),
                    }
                }
            }
        });

        // Playout: the sound card pulls a frame whenever it needs one (no timer in between).
        speaker.set_source({
            let (rx, deafened) = (rx.clone(), deafened.clone());
            move || {
                // Always pop so the jitter buffer keeps moving, even when deafened.
                let frame = rx.lock().unwrap().next_frame();
                match frame {
                    Some(f) if deafened.load(Ordering::Relaxed) => Some(vec![0.0; f.len()]),
                    other => other,
                }
            }
        });

        Ok(VoiceSession { muted, vad, deafened, mic, rx, speaker, tasks: vec![send_task, recv_task] })
    }

    /// Muted: the microphone is still read but nothing is sent.
    pub fn set_muted(&self, on: bool) {
        self.muted.store(on, Ordering::Relaxed);
    }

    /// Voice activity: `Some(threshold)` (0..=1, the settings bar scale) sends only while the microphone
    /// level is at or above it (plus a short hold); `None` sends always. Muted still wins.
    pub fn set_vad(&self, threshold: Option<f32>) {
        self.vad.store(threshold.unwrap_or(VAD_OFF).to_bits(), Ordering::Relaxed);
    }

    /// Deafened: the peer's audio is received but not played.
    pub fn set_deafened(&self, on: bool) {
        self.deafened.store(on, Ordering::Relaxed);
    }

    /// Our microphone level (0.0..=1.0), also while muted (for the "you are talking" hint).
    pub fn level(&self) -> f32 {
        self.mic.level()
    }

    /// Late / duplicate / lost packet counts of the incoming audio.
    pub fn stats(&self) -> JitterStats {
        self.rx.lock().unwrap().stats()
    }

    pub fn stop(&mut self) {
        for t in self.tasks.drain(..) {
            t.abort();
        }
        self.speaker.clear_source();
    }
}

impl Drop for VoiceSession {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::crypto::SECRET_LEN;

    const QUIET: f32 = 0.0005; // below the -60 dB floor of the bar: ratio 0
    const LOUD: f32 = 0.5; // -6 dB: ratio 0.9

    /// A session sending to a plain socket we can count datagrams on.
    async fn start() -> (VoiceSession, MicHandle, UdpSocket) {
        let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let (mic, speaker) = (MicHandle::new(), SpeakerHandle::new());
        let keys = Arc::new(VoiceKeys::derive(&[7u8; SECRET_LEN], true));
        let session = VoiceSession::start(socket, peer.local_addr().unwrap(), keys, mic.clone(), speaker).unwrap();
        (session, mic, peer)
    }

    /// Datagrams that arrive until nothing came for 100 ms.
    async fn arrived(peer: &UdpSocket) -> usize {
        let mut buf = vec![0u8; MAX_DATAGRAM];
        let mut n = 0;
        while let Ok(Ok(_)) = tokio::time::timeout(Duration::from_millis(100), peer.recv_from(&mut buf)).await {
            n += 1;
        }
        n
    }

    fn block(amplitude: f32) -> Vec<f32> {
        vec![amplitude; FRAME_LEN]
    }

    #[tokio::test]
    async fn in_voice_activity_mode_a_quiet_microphone_sends_nothing() {
        let (session, mic, peer) = start().await;
        session.set_vad(Some(0.5));
        for _ in 0..3 {
            mic.feed(&block(QUIET));
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(arrived(&peer).await, 0, "quiet: nothing is sent");
        mic.feed(&block(LOUD));
        assert!(arrived(&peer).await >= 1, "loud: the voice goes out");
        mic.feed(&block(QUIET));
        tokio::time::sleep(Duration::from_millis(450)).await; // the hold runs out
        arrived(&peer).await; // the frame sent during the hold
        mic.feed(&block(QUIET));
        assert_eq!(arrived(&peer).await, 0, "closed again after the hold");
        session.set_vad(None);
        mic.feed(&block(QUIET));
        assert!(arrived(&peer).await >= 1, "voice activity off: everything is sent");
    }

    #[tokio::test]
    async fn muted_still_wins_over_voice_activity() {
        let (session, mic, peer) = start().await;
        session.set_vad(Some(0.5));
        session.set_muted(true);
        mic.feed(&block(LOUD));
        assert_eq!(arrived(&peer).await, 0);
    }
}
