//! Voice activity detection: decides, once per capture tick, whether the microphone should send.
//! Pure logic (no clock, no device): the caller passes the time since the last tick.
//!
//! The level is judged on the same dB scale as the settings bar (`meter::amplitude_to_ratio`), so the
//! knob position means what the bar shows: the gate opens when the bar reaches the knob.

use super::meter::amplitude_to_ratio;

/// How long the gate stays open after the level fell below the threshold, so the ends of words and
/// short pauses are not cut off.
pub const DEFAULT_HOLD_MS: u32 = 300;

/// An open / closed gate fed with the microphone level.
#[derive(Clone, Debug)]
pub struct VoiceGate {
    hold_ms: u32,
    /// Time spent below the threshold since the level was last at or above it.
    quiet_ms: u32,
    open: bool,
}

impl VoiceGate {
    /// A closed gate that stays open `hold_ms` after the last loud moment.
    pub fn new(hold_ms: u32) -> VoiceGate {
        VoiceGate { hold_ms, quiet_ms: hold_ms, open: false }
    }

    /// Feed one tick: `peak` is the linear peak amplitude (0..=1) of the latest block, `threshold` the
    /// bar position (0..=1) from which we send, `dt_ms` the time since the previous tick. Opens at once
    /// when the level is at or above the threshold, closes after `hold_ms` below it. Returns whether
    /// the gate is open (send) now.
    pub fn update(&mut self, peak: f32, threshold: f32, dt_ms: u32) -> bool {
        let threshold = if threshold.is_finite() { threshold.clamp(0.0, 1.0) } else { 0.0 };
        if amplitude_to_ratio(peak) >= threshold {
            self.quiet_ms = 0;
            self.open = true;
        } else {
            self.quiet_ms = self.quiet_ms.saturating_add(dt_ms);
            if self.quiet_ms >= self.hold_ms {
                self.open = false;
            }
        }
        self.open
    }

    /// Whether the gate is open as of the last `update`.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Close the gate at once (voice activity switched off, a new call).
    pub fn reset(&mut self) {
        self.quiet_ms = self.hold_ms;
        self.open = false;
    }
}

impl Default for VoiceGate {
    fn default() -> Self {
        VoiceGate::new(DEFAULT_HOLD_MS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Linear peak amplitude of `db` decibels below full scale.
    fn amp(db: f32) -> f32 {
        10f32.powf(db / 20.0)
    }

    #[test]
    fn a_loud_block_opens_the_gate_at_once_and_a_quiet_one_keeps_it_closed() {
        let mut g = VoiceGate::default();
        assert!(!g.is_open());
        assert!(!g.update(amp(-50.0), 0.5, 10), "-50 dB is below the knob in the middle (-30 dB)");
        assert!(g.update(amp(-20.0), 0.5, 10));
        assert!(g.is_open());
    }

    #[test]
    fn the_gate_stays_open_for_the_hold_time_then_closes() {
        let mut g = VoiceGate::new(300);
        assert!(g.update(amp(-10.0), 0.5, 10));
        for _ in 0..29 {
            assert!(g.update(amp(-50.0), 0.5, 10), "still inside the hold");
        }
        assert!(!g.update(amp(-50.0), 0.5, 10), "300 ms quiet closes it");
        assert!(g.update(amp(-10.0), 0.5, 10), "and a loud block opens it again at once");
    }

    #[test]
    fn a_loud_block_restarts_the_hold() {
        let mut g = VoiceGate::new(100);
        g.update(amp(-10.0), 0.5, 10);
        for _ in 0..9 {
            g.update(amp(-50.0), 0.5, 10);
        }
        g.update(amp(-10.0), 0.5, 10);
        for _ in 0..9 {
            assert!(g.update(amp(-50.0), 0.5, 10));
        }
        assert!(!g.update(amp(-50.0), 0.5, 10));
    }

    #[test]
    fn the_threshold_edge_opens_and_uses_the_bar_scale() {
        let mut g = VoiceGate::new(0);
        assert!(g.update(amp(-30.0) * 1.001, 0.5, 10), "just above the middle of the bar");
        assert!(!g.update(amp(-30.0) * 0.99, 0.5, 10), "just below it");
        assert!(g.update(1.0, 1.0, 10), "full scale reaches the top of the bar");
    }

    #[test]
    fn threshold_zero_is_always_open_and_odd_input_is_safe() {
        let mut g = VoiceGate::new(0);
        assert!(g.update(0.0, 0.0, 10), "silence is at the bottom of the bar: at or above 0");
        assert!(g.update(0.0, f32::NAN, 10), "a NaN threshold counts as 0");
        assert!(!g.update(f32::NAN, 0.5, 10), "a NaN level is silence");
        assert!(g.update(2.0, 7.0, 10), "a threshold above 1 is clamped to 1 and an amplitude above 1 to full scale");
        assert!(!g.update(0.5, 7.0, u32::MAX), "a huge step does not overflow");
    }

    #[test]
    fn reset_closes_the_gate_at_once() {
        let mut g = VoiceGate::default();
        assert!(g.update(amp(-10.0), 0.5, 10));
        g.reset();
        assert!(!g.is_open());
        assert!(!g.update(amp(-50.0), 0.5, 10), "no hold left after a reset");
    }
}
