//! Pure audio helpers: ring buffer, stereo conversion, the continuous resampler and the talking-while-muted detector.
//! Everything works on plain slices, so it is easy to test and has no device access.

/// Sample rate used on the wire and in the codec.
pub const SAMPLE_RATE: u32 = 48_000;

/// Fixed-capacity FIFO of samples. When full, the OLDEST samples are dropped so that a slow
/// reader keeps low latency instead of falling further behind.
#[derive(Debug, Clone)]
pub struct RingBuffer<T: Copy + Default> {
    buf: Vec<T>,
    /// Index of the oldest sample.
    head: usize,
    len: usize,
}

impl<T: Copy + Default> RingBuffer<T> {
    pub fn new(capacity: usize) -> Self {
        RingBuffer { buf: vec![T::default(); capacity.max(1)], head: 0, len: 0 }
    }

    pub fn capacity(&self) -> usize {
        self.buf.len()
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
    }

    /// Append `data`; returns how many OLD samples were dropped to make room. If `data` alone is
    /// larger than the capacity only its newest `capacity` samples are kept.
    pub fn push_slice(&mut self, data: &[T]) -> usize {
        let cap = self.capacity();
        let data = if data.len() > cap { &data[data.len() - cap..] } else { data };
        let overflow = (self.len + data.len()).saturating_sub(cap);
        self.head = (self.head + overflow) % cap;
        self.len -= overflow.min(self.len);
        let mut at = (self.head + self.len) % cap;
        for &s in data {
            self.buf[at] = s;
            at = (at + 1) % cap;
        }
        self.len += data.len();
        overflow
    }

    /// Move up to `out.len()` oldest samples into `out`; returns how many were written.
    pub fn pop_slice(&mut self, out: &mut [T]) -> usize {
        let n = out.len().min(self.len);
        let cap = self.capacity();
        for (i, o) in out.iter_mut().take(n).enumerate() {
            *o = self.buf[(self.head + i) % cap];
        }
        self.head = (self.head + n) % cap;
        self.len -= n;
        n
    }
}

/// Interleaved device audio (any channel count) to interleaved stereo at the same rate: mono is copied
/// to both sides, stereo is kept, with more channels the first two (front left / right) are used. A trailing
/// partial frame is ignored. `out` is cleared first and reused by the caller: no allocation in a device callback.
pub fn to_stereo_into(samples: &[f32], channels: usize, out: &mut Vec<f32>) {
    let ch = channels.max(1);
    out.clear();
    for f in samples.chunks_exact(ch) {
        let (l, r) = if ch == 1 { (f[0], f[0]) } else { (f[0], f[1]) };
        out.push(l);
        out.push(r);
    }
}

/// Linear resampler for a CONTINUOUS stream of interleaved stereo (device callbacks): it
/// remembers where it was between blocks, so block edges do not click and no samples are added or lost.
pub struct StereoResampler {
    /// Input frames per output frame.
    step: f64,
    /// Next output position in input frames, relative to the start of the next block (-1 = the previous block's last frame).
    pos: f64,
    prev: [f32; 2],
    same_rate: bool,
}

impl StereoResampler {
    pub fn new(from_hz: u32, to_hz: u32) -> StereoResampler {
        let (from, to) = (from_hz.max(1), to_hz.max(1));
        StereoResampler { step: from as f64 / to as f64, pos: 0.0, prev: [0.0; 2], same_rate: from == to }
    }

    /// How many input frames to hand to `process` to get at least `out_frames` of output.
    pub fn input_for(&self, out_frames: usize) -> usize {
        if self.same_rate {
            out_frames
        } else {
            ((out_frames as f64 * self.step).ceil() as usize + 2).max(2)
        }
    }

    /// Append the resampled `input` (interleaved stereo) to `out`.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        let n = input.len() / 2;
        if self.same_rate {
            out.extend_from_slice(&input[..n * 2]);
            return;
        }
        if n == 0 {
            return;
        }
        let prev = self.prev;
        let frame = |i: isize| if i < 0 { prev } else { [input[2 * i as usize], input[2 * i as usize + 1]] };
        let limit = (n - 1) as f64;
        while self.pos < limit {
            let i = self.pos.floor() as isize; // -1 at the lowest: between the last frame of the block before and this one
            let (a, b, t) = (frame(i), frame(i + 1), (self.pos - i as f64) as f32);
            out.push(a[0] + (b[0] - a[0]) * t);
            out.push(a[1] + (b[1] - a[1]) * t);
            self.pos += self.step;
        }
        self.pos -= n as f64;
        self.prev = [input[2 * (n - 1)], input[2 * (n - 1) + 1]];
    }
}

/// How long a UDP receive loop waits after `recv_from` failed, `None` = try again at once. A reset
/// (Windows reports the ICMP "port unreachable" of an earlier send that way) says nothing about the next
/// datagram; any other error may repeat for ever, so the loop sleeps instead of spinning.
pub fn recv_backoff(e: &std::io::Error) -> Option<std::time::Duration> {
    (e.kind() != std::io::ErrorKind::ConnectionReset).then_some(std::time::Duration::from_millis(50))
}

/// "You are talking while muted" detector. Feed it the microphone level at a steady rate with
/// `update`; it returns `true` once when the level stayed at or above the threshold for `hold_ms`
/// in a row, then stays quiet for `rearm_ms` before it can fire again.
#[derive(Debug, Clone)]
pub struct TalkWhileMuted {
    threshold: f32,
    hold_ms: u32,
    rearm_ms: u32,
    loud_ms: u32,
    cooldown_ms: u32,
}

impl Default for TalkWhileMuted {
    /// Level 0.05 for 300 ms, re-arms after 5 s.
    fn default() -> Self {
        TalkWhileMuted::new(0.05, 300, 5_000)
    }
}

impl TalkWhileMuted {
    pub fn new(threshold: f32, hold_ms: u32, rearm_ms: u32) -> Self {
        TalkWhileMuted { threshold, hold_ms, rearm_ms, loud_ms: 0, cooldown_ms: 0 }
    }

    /// One reading: `level` (0.0..=1.0) that lasted `dt_ms`. True = show the hint now.
    pub fn update(&mut self, level: f32, dt_ms: u32) -> bool {
        if self.cooldown_ms > 0 {
            self.cooldown_ms = self.cooldown_ms.saturating_sub(dt_ms);
            self.loud_ms = 0;
            return false;
        }
        if level < self.threshold {
            self.loud_ms = 0;
            return false;
        }
        self.loud_ms = self.loud_ms.saturating_add(dt_ms);
        if self.loud_ms < self.hold_ms {
            return false;
        }
        self.loud_ms = 0;
        self.cooldown_ms = self.rearm_ms;
        true
    }

    /// The microphone is live: the next mute starts with a quiet period of `rearm_ms`, so someone still
    /// talking while they press mute is not warned at once.
    pub fn hush(&mut self) {
        self.loud_ms = 0;
        self.cooldown_ms = self.rearm_ms;
    }

    /// Forget everything: the hint may fire again at once.
    pub fn reset(&mut self) {
        self.loud_ms = 0;
        self.cooldown_ms = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drain(r: &mut RingBuffer<i32>) -> Vec<i32> {
        let mut out = vec![0; r.len()];
        let n = r.pop_slice(&mut out);
        out.truncate(n);
        out
    }

    #[test]
    fn ring_keeps_order_and_wraps_around() {
        let mut r = RingBuffer::<i32>::new(4);
        assert_eq!(r.push_slice(&[1, 2, 3]), 0);
        let mut two = [0; 2];
        assert_eq!(r.pop_slice(&mut two), 2);
        assert_eq!(two, [1, 2]);
        assert_eq!(r.push_slice(&[4, 5, 6]), 0); // wraps past the end of the storage
        assert_eq!(r.len(), 4);
        assert_eq!(drain(&mut r), vec![3, 4, 5, 6]);
        assert!(r.is_empty());
    }

    #[test]
    fn ring_drops_oldest_on_overflow() {
        let mut r = RingBuffer::<i32>::new(4);
        r.push_slice(&[1, 2, 3]);
        assert_eq!(r.push_slice(&[4, 5, 6]), 2);
        assert_eq!(drain(&mut r), vec![3, 4, 5, 6]);
        // one push larger than the capacity keeps only its newest samples
        assert_eq!(r.push_slice(&[1, 2, 3, 4, 5, 6, 7]), 0);
        assert_eq!(drain(&mut r), vec![4, 5, 6, 7]);
    }

    #[test]
    fn ring_pop_from_empty_and_clear() {
        let mut r = RingBuffer::<i32>::new(3);
        let mut out = [9; 2];
        assert_eq!(r.pop_slice(&mut out), 0);
        assert_eq!(out, [9, 9]);
        r.push_slice(&[1, 2]);
        r.clear();
        assert!(r.is_empty());
    }

    #[test]
    fn talk_while_muted_fires_after_hold_then_waits_to_rearm() {
        let mut d = TalkWhileMuted::default();
        assert!(!d.update(0.5, 100));
        assert!(!d.update(0.5, 100));
        assert!(d.update(0.5, 100), "300 ms of talking");
        for _ in 0..50 {
            assert!(!d.update(0.5, 100), "quiet for 5 s after firing");
        }
        assert!(!d.update(0.5, 100));
        assert!(!d.update(0.5, 100));
        assert!(d.update(0.5, 100), "re-armed");
    }

    #[test]
    fn talk_while_muted_ignores_noise_and_short_bursts() {
        let mut d = TalkWhileMuted::default();
        for _ in 0..200 {
            assert!(!d.update(0.01, 100), "background noise");
        }
        for _ in 0..20 {
            assert!(!d.update(0.5, 100));
            assert!(!d.update(0.5, 100));
            assert!(!d.update(0.0, 100), "a dip restarts the count");
        }
    }

    #[test]
    fn talk_while_muted_reset_rearms_at_once() {
        let mut d = TalkWhileMuted::new(0.1, 200, 60_000);
        assert!(!d.update(0.3, 100));
        assert!(d.update(0.3, 100));
        assert!(!d.update(0.3, 100));
        d.reset();
        assert!(!d.update(0.3, 100));
        assert!(d.update(0.3, 100));
    }

    #[test]
    fn recv_backoff_retries_a_reset_at_once_and_waits_after_other_errors() {
        use std::{io::{Error, ErrorKind}, time::Duration};
        assert_eq!(recv_backoff(&Error::from(ErrorKind::ConnectionReset)), None);
        for kind in [ErrorKind::Other, ErrorKind::BrokenPipe, ErrorKind::PermissionDenied] {
            assert_eq!(recv_backoff(&Error::from(kind)), Some(Duration::from_millis(50)));
        }
    }
}

#[cfg(test)]
mod resampler_tests {
    use super::*;

    fn sine(frames: usize, hz: f32, rate: f32) -> Vec<f32> {
        (0..frames).flat_map(|i| { let v = 0.5 * (std::f32::consts::TAU * hz * i as f32 / rate).sin(); [v, -v] }).collect()
    }

    #[test]
    fn blocks_give_the_same_samples_as_one_long_run() {
        let input = sine(4410, 440.0, 44_100.0);
        let mut whole = Vec::new();
        StereoResampler::new(44_100, 48_000).process(&input, &mut whole);
        let mut chunked = Vec::new();
        let mut r = StereoResampler::new(44_100, 48_000);
        for block in input.chunks(2 * 441) {
            r.process(block, &mut chunked);
        }
        let n = whole.len().min(chunked.len());
        assert!(n > 8000);
        assert!(whole[..n].iter().zip(&chunked[..n]).all(|(a, b)| (a - b).abs() < 1e-4), "block edges must not show");
    }

    #[test]
    fn one_second_in_is_one_second_out_and_the_sides_stay_apart() {
        let mut r = StereoResampler::new(44_100, 48_000);
        let mut out = Vec::new();
        for _ in 0..100 {
            r.process(&sine(441, 300.0, 44_100.0), &mut out);
        }
        let frames = out.len() / 2;
        assert!((47_990..=48_010).contains(&frames), "{frames}");
        assert!(out.chunks_exact(2).all(|f| (f[0] + f[1]).abs() < 1e-5), "left and right stay mirrored");
    }

    #[test]
    fn the_same_rate_passes_through_and_input_for_covers_the_need() {
        let mut r = StereoResampler::new(48_000, 48_000);
        let mut out = Vec::new();
        r.process(&[0.1, 0.2, 0.3, 0.4], &mut out);
        assert_eq!(out, vec![0.1, 0.2, 0.3, 0.4]);
        let r = StereoResampler::new(48_000, 44_100);
        assert!(r.input_for(441) >= 480);
    }

    #[test]
    fn to_stereo_into_reuses_the_buffer() {
        let mut buf = vec![9.0; 10];
        to_stereo_into(&[0.5, 0.25], 1, &mut buf);
        assert_eq!(buf, vec![0.5, 0.5, 0.25, 0.25]);
    }
}
