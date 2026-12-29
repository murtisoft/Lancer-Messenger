//! Receiving side of one remote video stream: packets in, pictures out. One `Receiver` per remote peer.
//! Packets are reassembled on the caller's task (cheap); complete frames go into a short queue (`Mailbox`)
//! and a worker decodes them on a blocking thread, so a slow decoder never holds up the network task.
//! A lost frame (in the network, or because the queue is full) or a decode error breaks the delta chain:
//! delta frames are then skipped until the next keyframe, and the sender is asked for one
//! (`RxOut::need_key`, re-asked at most once per second).

use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use tokio::{sync::Notify, task::JoinHandle};

use super::{
    codec::{CodecError, Decoder},
    frame::Frame,
    packet::{Reassembler, VideoPacket, CODEC_VP8},
};

/// While waiting for a keyframe, ask again at most this often.
pub const REASK_AFTER: Duration = Duration::from_secs(1);
/// Frames that may wait for the decoder (about a quarter of a second at 30 fps).
const QUEUE_LEN: usize = 8;

/// What a packet or a decoded frame produced.
#[derive(Debug, Default)]
pub struct RxOut {
    /// A new picture `(frame id, picture)` (only from the decode worker).
    pub frame: Option<(u32, Frame)>,
    /// The sender should be asked for a keyframe now.
    pub need_key: bool,
    /// A frame arrived but could not be decoded.
    pub decode_error: bool,
}

/// A complete frame waiting to be decoded.
#[derive(Debug, PartialEq, Eq)]
pub struct Job {
    pub frame_id: u32,
    pub keyframe: bool,
    pub data: Vec<u8>,
}

/// Frames waiting for the decoder, oldest first.
#[derive(Default)]
pub struct Mailbox {
    queue: Mutex<VecDeque<Job>>,
    wake: Notify,
}

impl Mailbox {
    /// Queue `job`. When the queue is full, a keyframe replaces everything waiting and a delta
    /// frame is refused (`false`).
    pub fn put(&self, job: Job) -> bool {
        {
            let mut q = self.queue.lock().unwrap();
            if q.len() >= QUEUE_LEN {
                if !job.keyframe {
                    return false;
                }
                q.clear();
            }
            q.push_back(job);
        }
        self.wake.notify_one();
        true
    }

    pub fn take(&self) -> Option<Job> {
        self.queue.lock().unwrap().pop_front()
    }
}

/// Rate limit for keyframe requests, shared by both halves.
#[derive(Default)]
struct AskGate(Mutex<Option<Instant>>);

impl AskGate {
    /// `urgent` (a loss was just seen) always passes; otherwise at most one per `REASK_AFTER`.
    fn allow(&self, now: Instant, urgent: bool) -> bool {
        let mut last = self.0.lock().unwrap();
        if urgent || last.map_or(true, |t| now.duration_since(t) >= REASK_AFTER) {
            *last = Some(now);
            return true;
        }
        false
    }
}

/// Decode one job (worker side). Pure apart from libvpx.
fn decode_job(decoder: &mut Decoder, job: Job, waiting: &AtomicBool, gate: &AskGate, now: Instant) -> RxOut {
    let mut out = RxOut::default();
    if waiting.load(Ordering::Relaxed) && !job.keyframe {
        out.need_key = gate.allow(now, false); // the decoder has no picture to build on
        return out;
    }
    match decoder.decode(&job.data).map(|p| p.map(|p| p.to_frame())) {
        Ok(Some(Ok(frame))) => {
            if job.keyframe {
                waiting.store(false, Ordering::Relaxed);
            }
            out.frame = Some((job.frame_id, frame));
        }
        Ok(None) => {} // no picture out yet
        Ok(Some(Err(_))) | Err(_) => { // a picture that cannot be shown breaks the chain like a decode error
            out.decode_error = true;
            waiting.store(true, Ordering::Relaxed);
            out.need_key = gate.allow(now, false);
        }
    }
    out
}

pub struct Receiver {
    reassembler: Reassembler,
    mailbox: Arc<Mailbox>,
    /// The chain of queued frames is broken: only a keyframe may be queued next.
    broken: Arc<AtomicBool>,
    gate: Arc<AskGate>,
    worker: JoinHandle<()>,
}

impl Receiver {
    /// `on_decoded` is called from the worker for every decoded picture, decode error or keyframe
    /// request it produces. Needs a tokio runtime.
    pub fn new(on_decoded: impl Fn(RxOut) + Send + 'static) -> Result<Receiver, CodecError> {
        let decoder = Arc::new(Mutex::new(Decoder::new()?));
        let (mailbox, broken, gate) = (Arc::new(Mailbox::default()), Arc::new(AtomicBool::new(true)), Arc::new(AskGate::default()));
        let waiting = Arc::new(AtomicBool::new(true)); // the decoder's own view
        let worker = tokio::spawn({
            let (mailbox, broken, gate) = (mailbox.clone(), broken.clone(), gate.clone());
            async move {
                loop {
                    mailbox.wake.notified().await;
                    while let Some(job) = mailbox.take() {
                        let (d, w, g) = (decoder.clone(), waiting.clone(), gate.clone());
                        let done = tokio::task::spawn_blocking(move || decode_job(&mut d.lock().unwrap(), job, &w, &g, Instant::now())).await;
                        if let Ok(out) = done {
                            if out.decode_error {
                                broken.store(true, Ordering::Relaxed);
                            }
                            on_decoded(out);
                        }
                    }
                }
            }
        });
        Ok(Receiver { reassembler: Reassembler::default(), mailbox, broken, gate, worker })
    }

    /// Feed one packet. The result only carries `need_key` (pictures come from `on_decoded`).
    pub fn push(&mut self, packet: VideoPacket, now: Instant) -> RxOut {
        let mut out = RxOut::default();
        let done = self.reassembler.push_frame(packet);
        let lost = self.reassembler.take_loss();
        if lost {
            self.broken.store(true, Ordering::Relaxed);
        }
        let mut want = lost;
        let mut urgent = lost;
        if let Some(a) = done.filter(|a| a.codec == CODEC_VP8) {
            if a.keyframe || !self.broken.load(Ordering::Relaxed) {
                if a.keyframe {
                    self.broken.store(false, Ordering::Relaxed);
                }
                if !self.mailbox.put(Job { frame_id: a.frame_id, keyframe: a.keyframe, data: a.data }) {
                    self.broken.store(true, Ordering::Relaxed);
                    (want, urgent) = (true, true);
                }
            } else {
                want = true; // a delta frame we cannot use yet
            }
        }
        out.need_key = want && self.gate.allow(now, urgent);
        out
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        self.worker.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::{codec::Encoder, frame::Frame, i420::I420};

    fn job(id: u32, keyframe: bool) -> Job {
        Job { frame_id: id, keyframe, data: vec![id as u8] }
    }

    #[test]
    fn a_full_queue_refuses_deltas_and_a_keyframe_replaces_it() {
        let m = Mailbox::default();
        for id in 0..QUEUE_LEN as u32 {
            assert!(m.put(job(id, id == 0)));
        }
        assert!(!m.put(job(20, false)));
        assert_eq!(m.take(), Some(job(0, true)), "oldest first");
        assert!(m.put(job(21, false)));
        assert!(m.put(job(22, true)));
        assert_eq!(m.take(), Some(job(22, true)));
        assert_eq!(m.take(), None);
    }

    #[test]
    fn delta_frames_wait_for_a_keyframe_and_asks_are_rate_limited() {
        let mut dec = Decoder::new().unwrap();
        let (waiting, gate, now) = (AtomicBool::new(true), AskGate::default(), Instant::now());
        let out = decode_job(&mut dec, job(1, false), &waiting, &gate, now);
        assert!(out.frame.is_none() && out.need_key);
        let out = decode_job(&mut dec, job(2, false), &waiting, &gate, now);
        assert!(out.frame.is_none() && !out.need_key, "asked a moment ago");

        let pic = I420::from_frame(&Frame::solid(64, 64, [90, 90, 200]).unwrap(), 64, 64);
        let key = Encoder::new(64, 64).unwrap().encode(&pic, true).unwrap().unwrap();
        let out = decode_job(&mut dec, Job { frame_id: 4, keyframe: true, data: key.data }, &waiting, &gate, now);
        assert_eq!(out.frame.map(|f| f.0), Some(4));
        assert!(!waiting.load(Ordering::Relaxed), "a keyframe ends the wait");
    }

    #[test]
    fn garbage_data_reports_a_decode_error_and_asks_for_a_keyframe() {
        let mut dec = Decoder::new().unwrap();
        let (waiting, gate, now) = (AtomicBool::new(false), AskGate::default(), Instant::now());
        let garbage = Job { frame_id: 1, keyframe: true, data: b"definitely not a vp8 frame".to_vec() };
        let out = decode_job(&mut dec, garbage, &waiting, &gate, now);
        assert!(out.frame.is_none());
        assert!(out.decode_error && out.need_key);
        assert!(waiting.load(Ordering::Relaxed), "the chain is broken until the next keyframe");
    }
}
