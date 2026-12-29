//! Voice for a call (`session` uses it with one link): one microphone, one UDP socket, any number of peers (links) that can
//! come and go while it runs. Per link there is a `TxPipeline` (own Opus encoder, own keys and
//! sequence numbers) and an `RxPipeline`; the microphone is read once and every link gets the same
//! samples. All received voices are mixed (`mixer`) into the speaker. Link keys come from the
//! engine. The caller keeps `Mic` and `Speaker` alive and passes their handles.

use std::{
    collections::HashMap,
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
    mic::MicHandle,
    mixer::mix,
    opus::FRAME_LEN,
    pipeline::{RxPipeline, TxPipeline},
    speaker::SpeakerHandle,
    util::recv_backoff,
    vad::VoiceGate,
};

const CAPTURE_EVERY: Duration = Duration::from_millis(10);
/// `CAPTURE_EVERY` in milliseconds (the time step of the voice gate).
const CAPTURE_MS: u32 = 10;
/// Stored in `vad` while voice activity is off.
const VAD_OFF: f32 = f32::NAN;
/// Larger than any UDP voice datagram we make.
pub(super) const MAX_DATAGRAM: usize = 1500;

struct LinkPipes {
    /// Behind its own lock: encoding must not hold `links`, which the sound card's callback waits for.
    tx: Arc<Mutex<TxPipeline>>,
    rx: RxPipeline,
}

type Links = Arc<Mutex<HashMap<SocketAddr, LinkPipes>>>;

pub struct GroupVoice {
    port: u16,
    muted: Arc<AtomicBool>,
    /// Voice activity threshold as `f32` bits; NaN = off (send always).
    vad: Arc<AtomicU32>,
    deafened: Arc<AtomicBool>,
    mic: MicHandle,
    links: Links,
    speaker: SpeakerHandle,
    tasks: Vec<JoinHandle<()>>,
}

impl GroupVoice {
    /// Start with no links. `socket` is already bound; peers send to its port.
    pub fn start(socket: UdpSocket, mic: MicHandle, speaker: SpeakerHandle) -> Result<GroupVoice> {
        let port = socket.local_addr()?.port();
        let socket = Arc::new(socket);
        let muted = Arc::new(AtomicBool::new(false));
        let vad = Arc::new(AtomicU32::new(VAD_OFF.to_bits()));
        let deafened = Arc::new(AtomicBool::new(false));
        let links: Links = Arc::new(Mutex::new(HashMap::new()));

        let send_task = tokio::spawn({
            let (socket, mic, muted, vad, links) = (socket.clone(), mic.clone(), muted.clone(), vad.clone(), links.clone());
            async move {
                let mut tick = interval(CAPTURE_EVERY);
                tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
                let mut scratch = vec![0f32; FRAME_LEN * 4];
                let mut gate = VoiceGate::default();
                loop {
                    tick.tick().await;
                    let got = mic.read(&mut scratch);
                    let threshold = f32::from_bits(vad.load(Ordering::Relaxed));
                    let quiet = if threshold.is_nan() {
                        gate.reset(); // voice activity off: send everything
                        false
                    } else {
                        !gate.update(mic.level(), threshold, CAPTURE_MS)
                    };
                    let senders: Vec<(SocketAddr, Arc<Mutex<TxPipeline>>)> =
                        links.lock().unwrap().iter().map(|(addr, link)| (*addr, link.tx.clone())).collect();
                    let silent = quiet || muted.load(Ordering::Relaxed);
                    let mut outgoing: Vec<(SocketAddr, Vec<u8>)> = Vec::new();
                    for (addr, tx) in senders {
                        let mut tx = tx.lock().unwrap();
                        if silent {
                            tx.discard_pending(); // read but never sent
                            continue;
                        }
                        match tx.push(&scratch[..got]) {
                            Ok(packets) => outgoing.extend(packets.into_iter().map(|p| (addr, p))),
                            Err(e) => tracing::warn!("voice send failed: {e:#}"),
                        }
                    }
                    for (addr, packet) in outgoing {
                        let _ = socket.send_to(&packet, addr).await;
                    }
                }
            }
        });

        let recv_task = tokio::spawn({
            let (socket, links) = (socket.clone(), links.clone());
            async move {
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
                    // only known links count; anything else is dropped. Decrypt outside the lock (see `RxPipeline::keys`).
                    let Some(keys) = links.lock().unwrap().get(&from).map(|l| l.rx.keys()) else { continue };
                    match keys.open(&buf[..n]) {
                        Ok(packet) => {
                            if let Some(link) = links.lock().unwrap().get_mut(&from) {
                                link.rx.accept(packet);
                            }
                        }
                        Err(e) => tracing::debug!("dropped a voice packet: {e:#}"),
                    }
                }
            }
        });

        // Playout: the sound card pulls a mixed frame whenever it needs one (no timer in between).
        speaker.set_source({
            let (links, deafened) = (links.clone(), deafened.clone());
            move || {
                // Always pop so every jitter buffer keeps moving, even when deafened.
                let mut frames: Vec<Vec<f32>> = links.lock().unwrap().values_mut().filter_map(|l| l.rx.next_frame()).collect();
                if frames.is_empty() {
                    return None;
                }
                // a single voice is played as it is: the limiter is for sums
                let mixed = if frames.len() == 1 { frames.remove(0) } else { mix(&frames.iter().map(Vec::as_slice).collect::<Vec<_>>()) };
                Some(if deafened.load(Ordering::Relaxed) { vec![0.0; mixed.len()] } else { mixed })
            }
        });

        Ok(GroupVoice { port, muted, vad, deafened, mic, links, speaker, tasks: vec![send_task, recv_task] })
    }

    /// The UDP port peers must send to.
    pub fn local_port(&self) -> u16 {
        self.port
    }

    /// Talk to / listen to `peer` (its UDP address) with these keys. Replaces an existing link.
    pub fn add_link(&self, peer: SocketAddr, keys: Arc<VoiceKeys>) -> Result<()> {
        let pipes = LinkPipes { tx: Arc::new(Mutex::new(TxPipeline::new(keys.clone())?)), rx: RxPipeline::new(keys)? };
        self.links.lock().unwrap().insert(peer, pipes);
        Ok(())
    }

    pub fn remove_link(&self, peer: SocketAddr) {
        self.links.lock().unwrap().remove(&peer);
    }

    /// Muted: the microphone is still read but nothing is sent to anyone.
    pub fn set_muted(&self, on: bool) {
        self.muted.store(on, Ordering::Relaxed);
    }

    /// Voice activity: `Some(threshold)` (0..=1, the settings bar scale) sends only while the microphone
    /// level is at or above it (plus a short hold); `None` sends always. Muted still wins.
    pub fn set_vad(&self, threshold: Option<f32>) {
        self.vad.store(threshold.unwrap_or(VAD_OFF).to_bits(), Ordering::Relaxed);
    }

    /// Deafened: everyone's audio is received but not played.
    pub fn set_deafened(&self, on: bool) {
        self.deafened.store(on, Ordering::Relaxed);
    }

    /// Our microphone level (0.0..=1.0), also while muted.
    pub fn level(&self) -> f32 {
        self.mic.level()
    }

    pub fn stop(&mut self) {
        for t in self.tasks.drain(..) {
            t.abort();
        }
        self.speaker.clear_source();
    }
}

impl Drop for GroupVoice {
    fn drop(&mut self) {
        self.stop();
    }
}
