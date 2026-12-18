//! Playback policy for incoming video. Pure: the caller passes the time in milliseconds, so there
//! is no clock in here. Rules: only a frame newer than the last shown one is shown (a late older
//! one is skipped), and the shown frames per second are measured over the last two seconds.
//! The viewer never waits for a missing frame.

use std::collections::VecDeque;

use super::packet::is_newer;

/// Frames older than this are forgotten by the fps meter.
pub const FPS_WINDOW_MS: u64 = 2000;

/// Frames per second over a sliding window.
#[derive(Debug, Default)]
pub struct FpsMeter {
    stamps: VecDeque<u64>,
}

impl FpsMeter {
    /// A frame was shown at `now_ms`.
    pub fn record(&mut self, now_ms: u64) {
        self.stamps.push_back(now_ms);
        while self.stamps.front().is_some_and(|t| now_ms.saturating_sub(*t) > FPS_WINDOW_MS) {
            self.stamps.pop_front();
        }
    }

    /// Frames per second at `now_ms`: 0 with fewer than two frames in the last `FPS_WINDOW_MS`.
    pub fn fps(&self, now_ms: u64) -> f32 {
        let mut live = self.stamps.iter().filter(|t| now_ms.saturating_sub(**t) <= FPS_WINDOW_MS);
        let (Some(first), n) = (live.next(), 1 + live.clone().count()) else { return 0.0 };
        let last = live.last().unwrap_or(first);
        let span = last.saturating_sub(*first);
        if n < 2 || span == 0 {
            return 0.0;
        }
        (n - 1) as f32 * 1000.0 / span as f32
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Show,
    /// Not newer than what is on screen already.
    Skip,
}

#[derive(Debug, Default)]
pub struct Playback {
    last_id: Option<u32>,
    meter: FpsMeter,
}

impl Playback {
    /// A complete frame `frame_id` arrived at `now_ms`: show it unless a newer one was shown.
    pub fn offer(&mut self, frame_id: u32, now_ms: u64) -> Verdict {
        if self.last_id.is_some_and(|last| !is_newer(frame_id, last)) {
            return Verdict::Skip;
        }
        self.last_id = Some(frame_id);
        self.meter.record(now_ms);
        Verdict::Show
    }

    /// Shown frames per second.
    pub fn fps(&self, now_ms: u64) -> f32 {
        self.meter.fps(now_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meter_measures_a_steady_rate() {
        let mut m = FpsMeter::default();
        assert_eq!(m.fps(0), 0.0);
        for i in 0..=30 {
            m.record(i * 33);
        }
        let fps = m.fps(990);
        assert!((29.0..=31.0).contains(&fps), "{fps}");
    }

    #[test]
    fn meter_needs_two_frames_and_forgets_old_ones() {
        let mut m = FpsMeter::default();
        m.record(0);
        assert_eq!(m.fps(0), 0.0, "one frame is no rate");
        m.record(100);
        assert!((m.fps(100) - 10.0).abs() < 0.01);
        assert_eq!(m.fps(100 + FPS_WINDOW_MS + 1), 0.0, "all frames are out of the window");
    }

    #[test]
    fn meter_follows_a_rate_change() {
        let mut m = FpsMeter::default();
        for i in 0..100 {
            m.record(i * 100); // 10 fps for 10 s
        }
        assert!((m.fps(9900) - 10.0).abs() < 0.1);
        for i in 0..40 {
            m.record(10_000 + i * 50); // then 20 fps
        }
        assert!((m.fps(11_950) - 20.0).abs() < 0.5);
    }

    #[test]
    fn newer_frames_are_shown_and_older_or_repeated_ones_skipped() {
        let mut p = Playback::default();
        assert_eq!(p.offer(10, 0), Verdict::Show, "the first frame is always shown");
        assert_eq!(p.offer(11, 40), Verdict::Show);
        assert_eq!(p.offer(11, 41), Verdict::Skip, "same frame again");
        assert_eq!(p.offer(9, 42), Verdict::Skip, "late older frame");
        assert_eq!(p.offer(12, 80), Verdict::Show);
    }

    #[test]
    fn ids_wrapping_past_u32_max_keep_playing() {
        let mut p = Playback::default();
        for (id, t) in [(u32::MAX - 1, 0), (u32::MAX, 40), (0, 80), (1, 120)] {
            assert_eq!(p.offer(id, t), Verdict::Show);
        }
        assert_eq!(p.offer(u32::MAX, 160), Verdict::Skip);
    }

    #[test]
    fn playback_reports_fps() {
        let mut p = Playback::default();
        for i in 0..20u32 {
            p.offer(i, i as u64 * 66);
        }
        assert!((p.fps(19 * 66) - 15.15).abs() < 0.5);
    }
}
