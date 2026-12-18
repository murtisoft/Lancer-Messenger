//! The level meter behind the settings page's Test button: opens the chosen microphone on its own
//! handle and only measures it. Nothing reads the samples and nothing is played, so there is no
//! loopback. Dropping the `MicTest` closes the device (page closed, or Test pressed again).

use std::time::{Duration, Instant};

use anyhow::Result;

use super::{
    devices::wanted_device,
    mic::{Mic, MicHandle},
};

/// Quietest level shown, in dB below full scale (silence maps to 0).
const FLOOR_DB: f32 = -60.0;
/// How long the display needs to fall to half after the sound stops.
const HALF_LIFE_MS: f32 = 150.0;

/// Linear amplitude (0..=1, the peak of a block) to a 0..=1 bar position on a dB scale: -60 dB or
/// quieter is 0, full scale is 1. Out-of-range input is clamped, NaN counts as silence. Pure.
pub fn amplitude_to_ratio(amplitude: f32) -> f32 {
    if !amplitude.is_finite() || amplitude <= 0.0 {
        return 0.0;
    }
    let db = 20.0 * amplitude.min(1.0).log10();
    ((db - FLOOR_DB) / -FLOOR_DB).clamp(0.0, 1.0)
}

/// Smooths a bar position: it jumps up at once and falls with a half-life of 150 ms. Pure.
#[derive(Clone, Debug, Default)]
pub struct Meter {
    shown: f32,
}

impl Meter {
    /// `ratio` is the new reading (0..=1); `dt` the time since the last update. Returns what to show.
    pub fn update(&mut self, ratio: f32, dt: Duration) -> f32 {
        let ratio = ratio.clamp(0.0, 1.0);
        let fall = 0.5f32.powf(dt.as_secs_f32() * 1000.0 / HALF_LIFE_MS);
        self.shown = ratio.max(self.shown * fall);
        self.shown
    }
}

/// A running microphone test. Keep it on the thread that made it (the stream is not `Send`).
pub struct MicTest {
    mic: Mic,
    meter: Meter,
    last: Instant,
}

impl MicTest {
    /// Open the device behind the list entry `entry` (`DEFAULT_ENTRY` = the system default).
    pub fn start(entry: &str) -> Result<MicTest> {
        let mic = Mic::open_on(MicHandle::new(), wanted_device(entry).as_deref())?;
        Ok(MicTest { mic, meter: Meter::default(), last: Instant::now() })
    }

    /// Name of the device that is really open.
    pub fn device_name(&self) -> &str {
        &self.mic.device_name
    }

    /// The device failed (unplugged): the test should be stopped.
    pub fn has_failed(&self) -> bool {
        self.mic.has_failed()
    }

    /// Current smoothed level, 0..=1; call it ~30 times a second.
    pub fn level(&mut self) -> f32 {
        let now = Instant::now();
        let dt = now.saturating_duration_since(self.last);
        self.last = now;
        self.meter.update(amplitude_to_ratio(self.mic.handle().level()), dt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn amplitude_maps_to_a_db_bar() {
        assert_eq!(amplitude_to_ratio(0.0), 0.0);
        assert_eq!(amplitude_to_ratio(1.0), 1.0);
        assert!((amplitude_to_ratio(0.001) - 0.0).abs() < 1e-4, "-60 dB is the bottom of the bar");
        assert!((amplitude_to_ratio(10f32.powf(-30.0 / 20.0)) - 0.5).abs() < 1e-4, "-30 dB is the middle");
        assert!((amplitude_to_ratio(0.1) - 2.0 / 3.0).abs() < 1e-4, "-20 dB");
    }

    #[test]
    fn odd_amplitudes_are_clamped() {
        assert_eq!(amplitude_to_ratio(-0.5), 0.0);
        assert_eq!(amplitude_to_ratio(f32::NAN), 0.0);
        assert_eq!(amplitude_to_ratio(f32::INFINITY), 0.0);
        assert_eq!(amplitude_to_ratio(7.0), 1.0);
        assert_eq!(amplitude_to_ratio(1e-9), 0.0);
    }

    #[test]
    fn the_meter_jumps_up_at_once() {
        let mut m = Meter::default();
        assert_eq!(m.update(0.8, ms(33)), 0.8);
        assert_eq!(m.update(0.9, ms(33)), 0.9);
    }

    #[test]
    fn the_meter_halves_every_150_ms() {
        let mut m = Meter::default();
        m.update(1.0, ms(0));
        assert!((m.update(0.0, ms(150)) - 0.5).abs() < 1e-4);
        assert!((m.update(0.0, ms(150)) - 0.25).abs() < 1e-4);
    }

    #[test]
    fn the_meter_never_shows_less_than_the_reading_and_clamps_it() {
        let mut m = Meter::default();
        m.update(1.0, ms(0));
        assert_eq!(m.update(0.9, ms(150)), 0.9, "a falling bar stops at the new reading");
        assert_eq!(m.update(5.0, ms(10)), 1.0);
        assert_eq!(m.update(-3.0, ms(0)), 1.0, "no time passed: nothing falls");
    }
}
