//! Jitter buffer: packets arrive late, early, twice or not at all; the speaker wants one frame
//! every 20 ms. `push` stores arrivals, `pop` is called once per 20 ms and says what to play.
//! Pure and clock-free, so the caller decides when to call `pop`.
//!
//! Sequence numbers are `u32` and assumed not to wrap during a call (2^32 packets = years).

use std::collections::BTreeMap;

/// Packets to collect before playback starts (3 x 20 ms = 60 ms of reorder tolerance) at the start of a call.
pub const START_TARGET: usize = 3;
/// The target goes up by one (to at most this many frames, 160 ms) after packets arrived too late ...
pub const MAX_TARGET: usize = 8;
/// ... and down by one (to at most this few) after `CALM_POPS` slots without trouble.
pub const MIN_TARGET: usize = 2;
const CALM_POPS: u32 = 1500; // 30 s
/// At least this many slots between two increases, so a burst of late packets raises it once.
const GROW_COOLDOWN: u32 = 50; // 1 s
/// More than target + this waiting means we fell behind: the oldest are dropped to keep latency low.
const EXTRA_DEPTH: usize = 7;
/// A jump this far ahead is a restart or a long outage, not a reorder: resync instead of
/// concealing every missing frame.
const MAX_GAP: u32 = 50;
/// After this many empty slots in a row (0.5 s) the stream counts as stopped and playback re-buffers.
const MAX_EMPTY_RUN: u32 = 25;

/// What the speaker should play for this 20 ms slot.
#[derive(Debug, PartialEq, Eq)]
pub enum Playout {
    /// Decode and play this payload.
    Frame(Vec<u8>),
    /// A packet is missing: conceal (decoder PLC).
    Lost,
    /// Nothing to play (still buffering, or the stream stopped): output silence.
    Idle,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PushOutcome {
    Queued,
    /// Its slot already played (or it is older than the buffer): dropped.
    Late,
    Duplicate,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct JitterStats {
    pub late: u32,
    pub duplicate: u32,
    pub lost: u32,
}

pub struct JitterBuffer {
    queue: BTreeMap<u32, Vec<u8>>,
    /// Sequence number due next; `None` before the first playout. Kept while rebuffering: nothing older
    /// than what already played is accepted again.
    next: Option<u32>,
    /// False while (re)buffering.
    playing: bool,
    empty_run: u32,
    /// Frames to collect before playing (adapts to the network, see `START_TARGET`).
    target: usize,
    /// Slots played since the last late or lost packet.
    calm: u32,
    /// Slots left before the target may grow again.
    cooldown: u32,
    pub stats: JitterStats,
}

impl Default for JitterBuffer {
    fn default() -> Self {
        JitterBuffer { queue: BTreeMap::new(), next: None, playing: false, empty_run: 0, target: START_TARGET, calm: 0, cooldown: 0, stats: JitterStats::default() }
    }
}

impl JitterBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    /// How many frames are collected before (re)starting playback right now.
    pub fn target(&self) -> usize {
        self.target
    }

    /// Packets came too late: wait for one more frame next time (collecting again, so playback pauses briefly once).
    fn grow(&mut self) {
        self.calm = 0;
        if self.target < MAX_TARGET && self.cooldown == 0 {
            self.target += 1;
            self.cooldown = GROW_COOLDOWN;
            self.playing = false;
        }
    }

    pub fn push(&mut self, seq: u32, payload: Vec<u8>) -> PushOutcome {
        if self.next.is_some_and(|n| seq < n) {
            self.stats.late += 1;
            self.grow();
            return PushOutcome::Late;
        }
        if self.queue.contains_key(&seq) {
            self.stats.duplicate += 1;
            return PushOutcome::Duplicate;
        }
        self.queue.insert(seq, payload);
        while self.queue.len() > self.target + EXTRA_DEPTH {
            let oldest = *self.queue.keys().next().unwrap();
            self.queue.remove(&oldest);
            if self.playing {
                self.next = self.queue.keys().next().copied();
            }
        }
        PushOutcome::Queued
    }

    /// Called every 20 ms.
    pub fn pop(&mut self) -> Playout {
        self.cooldown = self.cooldown.saturating_sub(1);
        let Some(next) = self.next.filter(|_| self.playing) else {
            if self.queue.len() >= self.target {
                self.next = self.queue.keys().next().copied();
                self.playing = true;
                self.empty_run = 0;
                return self.pop();
            }
            return Playout::Idle;
        };
        if let Some(&first) = self.queue.keys().next() {
            self.empty_run = 0;
            if first.saturating_sub(next) > MAX_GAP {
                self.next = Some(first);
                return self.pop();
            }
        }
        // with nothing queued the slot is concealed but not given up: a sender that was muted or gated
        // goes on with this very number
        if !self.queue.is_empty() {
            self.next = Some(next + 1);
        }
        if let Some(payload) = self.queue.remove(&next) {
            self.calm += 1;
            if self.calm >= CALM_POPS && self.target > MIN_TARGET {
                self.target -= 1; // the network has been quiet for a while: less delay
                self.calm = 0;
            }
            return Playout::Frame(payload);
        }
        self.calm = 0;
        if self.queue.is_empty() {
            self.empty_run += 1;
            if self.empty_run > MAX_EMPTY_RUN {
                self.playing = false; // stream stopped: wait for fresh packets
                return Playout::Idle;
            }
        }
        self.stats.lost += 1;
        Playout::Lost
    }

    /// Packets waiting to be played.
    pub fn buffered(&self) -> usize {
        self.queue.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(n: u8) -> Vec<u8> {
        vec![n]
    }

    fn frame(n: u8) -> Playout {
        Playout::Frame(p(n))
    }

    fn filled(seqs: &[u32]) -> JitterBuffer {
        let mut j = JitterBuffer::new();
        for &s in seqs {
            j.push(s, p(s as u8));
        }
        j
    }

    #[test]
    fn voice_jitter_waits_for_prefill_then_plays_in_order() {
        let mut j = JitterBuffer::new();
        j.push(0, p(0));
        j.push(1, p(1));
        assert_eq!(j.pop(), Playout::Idle);
        j.push(2, p(2));
        assert_eq!((j.pop(), j.pop(), j.pop()), (frame(0), frame(1), frame(2)));
    }

    #[test]
    fn voice_jitter_reorders_within_the_buffer() {
        let mut j = filled(&[0, 2, 1]);
        assert_eq!((j.pop(), j.pop(), j.pop()), (frame(0), frame(1), frame(2)));
    }

    #[test]
    fn voice_jitter_drops_late_and_duplicate_packets() {
        let mut j = filled(&[0, 1, 2]);
        assert_eq!(j.push(1, p(1)), PushOutcome::Duplicate);
        assert_eq!(j.pop(), frame(0));
        assert_eq!(j.push(0, p(0)), PushOutcome::Late);
        assert_eq!(j.stats.late, 1);
        assert_eq!(j.stats.duplicate, 1);
        // a late packet makes the buffer collect one more frame before it plays on (`grow`); the queue is kept
        assert_eq!(j.pop(), Playout::Idle);
        j.push(3, p(3));
        j.push(4, p(4));
        assert_eq!((j.pop(), j.pop()), (frame(1), frame(2)));
    }

    #[test]
    fn voice_jitter_reports_a_lost_packet_once() {
        let mut j = filled(&[0, 1, 3, 4]);
        assert_eq!((j.pop(), j.pop(), j.pop(), j.pop(), j.pop()), (frame(0), frame(1), Playout::Lost, frame(3), frame(4)));
        assert_eq!(j.stats.lost, 1);
    }

    #[test]
    fn voice_jitter_keeps_latency_bounded() {
        let mut j = JitterBuffer::new();
        for s in 0..25 {
            j.push(s, p(s as u8));
        }
        assert!(j.buffered() <= START_TARGET + EXTRA_DEPTH);
        assert_eq!(j.pop(), frame(15)); // the oldest were dropped, not played late
    }

    #[test]
    fn voice_jitter_waits_longer_after_late_packets_but_not_twice_in_a_second() {
        let mut j = filled(&[0, 1, 2]);
        assert_eq!((j.pop(), j.pop(), j.pop()), (frame(0), frame(1), frame(2)));
        assert_eq!(j.push(1, p(1)), PushOutcome::Late);
        assert_eq!(j.target(), START_TARGET + 1);
        for s in 10..14 {
            j.push(s, p(s as u8));
        }
        assert_eq!(j.pop(), frame(10), "it plays again once the new target is collected");
        assert_eq!(j.push(2, p(2)), PushOutcome::Late);
        assert_eq!(j.target(), START_TARGET + 1, "the cooldown holds the second one back");
    }

    #[test]
    fn voice_jitter_gives_the_delay_back_after_a_quiet_stretch() {
        let mut j = filled(&[0, 1, 2]);
        for s in 3..(3 + CALM_POPS + 10) {
            assert!(matches!(j.pop(), Playout::Frame(_)));
            j.push(s, p(s as u8));
        }
        assert_eq!(j.target(), MIN_TARGET);
    }

    #[test]
    fn voice_jitter_resyncs_after_a_long_gap_and_rebuffers_after_silence() {
        let mut j = filled(&[0, 1, 2]);
        for _ in 0..3 {
            j.pop();
        }
        for s in [200, 201, 202] {
            j.push(s, p(s as u8));
        }
        assert_eq!(j.pop(), frame(200)); // no 197 concealed frames
        j.pop();
        j.pop();
        let mut idle = false;
        for _ in 0..40 {
            idle = j.pop() == Playout::Idle;
        }
        assert!(idle, "a stopped stream ends in silence");
        j.push(300, p(1));
        assert_eq!(j.pop(), Playout::Idle, "needs the prefill again");
    }

    #[test]
    fn voice_jitter_delay_does_not_creep_over_pauses_and_network_stalls() {
        const STALL: u32 = 5; // the network holds everything for 100 ms once a second
        let mut j = JitterBuffer::new();
        let (mut held, mut sent, mut played, mut deepest) = (Vec::new(), 0u32, 0u32, 0);
        for tick in 0..170 * 20 {
            // talk spurts with a short pause (200 ms) inside and a long one (1 s) after each
            let t = tick % 170;
            if t < 120 && !(60..70).contains(&t) {
                held.push(sent);
                sent += 1;
            }
            if tick % 50 >= STALL {
                for seq in held.drain(..) {
                    j.push(seq, p(0));
                }
            }
            if matches!(j.pop(), Playout::Frame(_)) {
                played += 1;
            }
            deepest = deepest.max(j.buffered());
        }
        assert_eq!((j.stats.late, played), (0, sent), "nothing is clipped");
        assert!(deepest <= STALL as usize, "the delay stays at one stall, {deepest} frames waiting");
    }
}
