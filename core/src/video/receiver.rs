//! Receiving side of one remote video stream: packets in, pictures out. One `Receiver` per remote peer.
//! Packets are reassembled on the caller's task (cheap); complete frames go into a one-slot `Mailbox`
//! and a worker decodes them on a blocking thread, so a slow decoder never holds up the network task:
//! while it is busy, the newest frame replaces the one waiting. A frame lost that way (or in the
//! network) breaks the delta chain, so delta frames are skipped until a keyframe decodes, and the
//! sender is asked for one (`RxOut::need_key`, re-asked at most once per second).

use std::{
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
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

/// One slot, newest wins. `take` also says whether a frame was overwritten since the last `take`.
#[derive(Default)]
pub struct Mailbox {
    slot: Mutex<(Option<Job>, bool)>,
    wake: Notify,
}

impl Mailbox {
    pub fn put(&self, job: Job) {
        {
            let mut g = self.slot.lock().unwrap();
            g.1 |= g.0.is_some();
            g.0 = Some(job);
        }
        self.wake.notify_one();
    }

    /// `(job, frames were skipped before it)`.
    pub fn take(&self) -> Option<(Job, bool)> {
        let mut g = self.slot.lock().unwrap();
        let job = g.0.take()?;
        Some((job, std::mem::take(&mut g.1)))
    }
}

/// Event counters of one stream, logged every `LOG_EVERY` while something went wrong (diagnosis of
/// garbled pictures: does the garbling coincide with a detected loss, a skipped frame or a decode error?).
#[derive(Default)]
struct Stats {
    /// Frames that never completed (packet loss seen by the reassembler).
    lost: AtomicU64,
    /// Complete delta frames thrown away before decoding (waiting for a keyframe).
    deltas_unusable: AtomicU64,
    /// Frames replaced in the one-slot mailbox because the decoder was busy.
    mailbox_skips: AtomicU64,
    /// Keyframe requests that went out.
    key_asks: AtomicU64,
    /// Frames the decoder reported as corrupt.
    decode_errors: AtomicU64,
    /// Frames the decoder accepted without error but produced no picture for.
    no_picture: AtomicU64,
    /// Pictures decoded, and how many of them came from keyframes.
    frames: AtomicU64,
    keyframes: AtomicU64,
    /// Per window (reset when logged): frames handed to the decoder, their wall time in microseconds
    /// (decode + conversion + waiting for a blocking thread) in total and the slowest one, and the
    /// largest keyframe and the total size of the other frames in bytes.
    jobs: AtomicU64,
    busy_us: AtomicU64,
    busy_max_us: AtomicU64,
    key_bytes_max: AtomicU64,
    delta_bytes: AtomicU64,
}

/// What `Stats` measured in one window.
#[derive(Default, Debug, PartialEq, Eq)]
struct Timing {
    jobs: u64,
    busy_us: u64,
    busy_max_us: u64,
    key_bytes_max: u64,
    delta_bytes: u64,
}

impl Stats {
    fn bump(c: &AtomicU64) {
        c.fetch_add(1, Ordering::Relaxed);
    }

    /// The per-window figures, reset for the next window.
    fn take_timing(&self) -> Timing {
        let t = |c: &AtomicU64| c.swap(0, Ordering::Relaxed);
        Timing { jobs: t(&self.jobs), busy_us: t(&self.busy_us), busy_max_us: t(&self.busy_max_us), key_bytes_max: t(&self.key_bytes_max), delta_bytes: t(&self.delta_bytes) }
    }

    fn snapshot(&self) -> [u64; 8] {
        [&self.lost, &self.deltas_unusable, &self.mailbox_skips, &self.key_asks, &self.decode_errors, &self.no_picture, &self.frames, &self.keyframes]
            .map(|c| c.load(Ordering::Relaxed))
    }
}

/// Window between two log lines.
const LOG_EVERY: Duration = Duration::from_secs(2);

/// One log line for the window `prev` -> `now`; `None` when nothing but healthy pictures happened.
fn window_line(label: &str, prev: &[u64; 8], now: &[u64; 8], t: &Timing) -> Option<String> {
    let d: Vec<u64> = now.iter().zip(prev).map(|(n, p)| n.saturating_sub(*p)).collect();
    if d[..6].iter().all(|&n| n == 0) {
        return None;
    }
    Some(format!(
        "video rx {label}: last {}s lost {}, deltas skipped {}, mailbox skips {}, keyframe asks {}, decode errors {}, no picture {}; decoded {} ({} keyframes); {} jobs, decode+convert avg {} ms max {} ms, biggest keyframe {} B, other frames avg {} B; totals lost {} skips {} errors {}",
        LOG_EVERY.as_secs(), d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7],
        t.jobs, t.busy_us.checked_div(t.jobs).unwrap_or(0) / 1000, t.busy_max_us / 1000, t.key_bytes_max,
        t.delta_bytes.checked_div(t.jobs.saturating_sub(d[7])).unwrap_or(0), now[0], now[2], now[4]
    ))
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
fn decode_job(decoder: &mut Decoder, job: Job, gap: bool, waiting: &AtomicBool, gate: &AskGate, now: Instant) -> RxOut {
    let mut out = RxOut::default();
    if (gap || waiting.load(Ordering::Relaxed)) && !job.keyframe {
        waiting.store(true, Ordering::Relaxed); // the chain is broken: wait for a keyframe
        out.need_key = gate.allow(now, gap);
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
    waiting: Arc<AtomicBool>,
    gate: Arc<AskGate>,
    stats: Arc<Stats>,
    worker: JoinHandle<()>,
    logger: JoinHandle<()>,
}

impl Receiver {
    /// `on_decoded` is called from the worker for every decoded picture, decode error or keyframe
    /// request it produces. `label` names the stream in the debug log. Needs a tokio runtime.
    pub fn new(label: String, on_decoded: impl Fn(RxOut) + Send + 'static) -> Result<Receiver, CodecError> {
        let decoder = Arc::new(Mutex::new(Decoder::new()?));
        let (mailbox, waiting, gate) = (Arc::new(Mailbox::default()), Arc::new(AtomicBool::new(true)), Arc::new(AskGate::default()));
        let stats = Arc::new(Stats::default());
        let logger = tokio::spawn({
            let stats = stats.clone();
            async move {
                let mut prev = stats.snapshot();
                let mut tick = tokio::time::interval(LOG_EVERY);
                loop {
                    tick.tick().await;
                    let now = stats.snapshot();
                    let timing = stats.take_timing();
                    if let Some(line) = window_line(&label, &prev, &now, &timing) {
                        crate::debuglog::info(line);
                    }
                    prev = now;
                }
            }
        });
        let worker = tokio::spawn({
            let (mailbox, waiting, gate, stats) = (mailbox.clone(), waiting.clone(), gate.clone(), stats.clone());
            async move {
                loop {
                    mailbox.wake.notified().await;
                    while let Some((job, gap)) = mailbox.take() {
                        let (d, w, g) = (decoder.clone(), waiting.clone(), gate.clone());
                        let (key, was_waiting, size, began) = (job.keyframe, waiting.load(Ordering::Relaxed), job.data.len() as u64, Instant::now());
                        if gap {
                            Stats::bump(&stats.mailbox_skips);
                        }
                        let done = tokio::task::spawn_blocking(move || decode_job(&mut d.lock().unwrap(), job, gap, &w, &g, Instant::now())).await;
                        if let Ok(out) = done {
                            let us = began.elapsed().as_micros() as u64;
                            stats.jobs.fetch_add(1, Ordering::Relaxed);
                            stats.busy_us.fetch_add(us, Ordering::Relaxed);
                            stats.busy_max_us.fetch_max(us, Ordering::Relaxed);
                            if key {
                                stats.key_bytes_max.fetch_max(size, Ordering::Relaxed);
                            } else {
                                stats.delta_bytes.fetch_add(size, Ordering::Relaxed);
                            }
                            if out.frame.is_some() {
                                Stats::bump(&stats.frames);
                                if key {
                                    Stats::bump(&stats.keyframes);
                                }
                            } else if out.decode_error {
                                Stats::bump(&stats.decode_errors);
                            } else if !key && (gap || was_waiting) {
                                Stats::bump(&stats.deltas_unusable);
                            } else {
                                Stats::bump(&stats.no_picture);
                            }
                            if out.need_key {
                                Stats::bump(&stats.key_asks);
                            }
                            on_decoded(out);
                        }
                    }
                }
            }
        });
        Ok(Receiver { reassembler: Reassembler::default(), mailbox, waiting, gate, stats, worker, logger })
    }

    /// Frames that never completed (lost packets).
    pub fn dropped_frames(&self) -> u64 {
        self.reassembler.dropped_frames()
    }

    /// Feed one packet. The result only carries `need_key` (pictures come from `on_decoded`).
    pub fn push(&mut self, packet: VideoPacket, now: Instant) -> RxOut {
        let mut out = RxOut::default();
        let done = self.reassembler.push_frame(packet);
        let lost = self.reassembler.take_loss();
        if lost {
            Stats::bump(&self.stats.lost);
            self.waiting.store(true, Ordering::Relaxed);
        }
        let mut want = lost;
        if let Some(a) = done.filter(|a| a.codec == CODEC_VP8) {
            if a.keyframe || !self.waiting.load(Ordering::Relaxed) {
                self.mailbox.put(Job { frame_id: a.frame_id, keyframe: a.keyframe, data: a.data });
            } else {
                Stats::bump(&self.stats.deltas_unusable);
                want = true; // a delta frame we cannot use yet
            }
        }
        out.need_key = want && self.gate.allow(now, lost);
        if out.need_key {
            Stats::bump(&self.stats.key_asks);
        }
        out
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        self.worker.abort();
        self.logger.abort();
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
    fn a_healthy_window_logs_nothing_and_a_bad_one_names_the_events() {
        let (prev, mut now) = ([0u64; 8], [0u64; 8]);
        now[6] = 60; // 60 pictures, nothing wrong
        let t = Timing::default();
        assert_eq!(window_line("x", &prev, &now, &t), None);
        now[0] = 1;
        let line = window_line("x", &prev, &now, &t).unwrap();
        assert!(line.contains("lost 1") && line.contains("decoded 60"));
    }

    #[test]
    fn mailbox_keeps_the_newest_and_reports_the_skip() {
        let m = Mailbox::default();
        m.put(job(1, true));
        m.put(job(2, false));
        assert_eq!(m.take(), Some((job(2, false), true)));
        assert_eq!(m.take(), None);
        m.put(job(3, false));
        assert_eq!(m.take(), Some((job(3, false), false)));
    }

    #[test]
    fn delta_frames_wait_for_a_keyframe_and_asks_are_rate_limited() {
        let mut dec = Decoder::new().unwrap();
        let (waiting, gate, now) = (AtomicBool::new(true), AskGate::default(), Instant::now());
        let out = decode_job(&mut dec, job(1, false), false, &waiting, &gate, now);
        assert!(out.frame.is_none() && out.need_key);
        let out = decode_job(&mut dec, job(2, false), false, &waiting, &gate, now);
        assert!(out.frame.is_none() && !out.need_key, "asked a moment ago");
        let out = decode_job(&mut dec, job(3, false), true, &waiting, &gate, now);
        assert!(out.need_key, "a skipped frame is urgent");

        let pic = I420::from_frame(&Frame::solid(64, 64, [90, 90, 200]).unwrap(), 64, 64);
        let key = Encoder::new(64, 64).unwrap().encode(&pic, true).unwrap().unwrap();
        let out = decode_job(&mut dec, Job { frame_id: 4, keyframe: true, data: key.data }, false, &waiting, &gate, now);
        assert_eq!(out.frame.map(|f| f.0), Some(4));
        assert!(!waiting.load(Ordering::Relaxed), "a keyframe ends the wait");
    }

    #[test]
    fn garbage_data_reports_a_decode_error_and_asks_for_a_keyframe() {
        let mut dec = Decoder::new().unwrap();
        let (waiting, gate, now) = (AtomicBool::new(false), AskGate::default(), Instant::now());
        let garbage = Job { frame_id: 1, keyframe: true, data: b"definitely not a vp8 frame".to_vec() };
        let out = decode_job(&mut dec, garbage, false, &waiting, &gate, now);
        assert!(out.frame.is_none());
        assert!(out.decode_error && out.need_key);
        assert!(waiting.load(Ordering::Relaxed), "the chain is broken until the next keyframe");
    }
}
