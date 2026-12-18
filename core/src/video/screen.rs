//! Screen and window capture with `xcap`: a thread grabs the chosen monitor or window about
//! `DEFAULT_FPS` times a second and keeps the newest picture in a `FrameSlot`, exactly like the
//! camera does, so everything after the slot (encoding, sending, preview) is the same for both.

#![cfg_attr(target_os = "android", allow(unused))] // no capture on Android: only the stubs below are used

use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::{anyhow, ensure, Context, Result};
#[cfg(not(target_os = "android"))]
use xcap::{Monitor, Window};

use super::{
    frame::{Frame, MAX_DIMENSION},
    slot::FrameSlot,
};

pub const DEFAULT_FPS: u32 = 10;
/// This many failed grabs in a row end the capture (window closed, display gone).
const MAX_CONSECUTIVE_ERRORS: u32 = 10;
const OPEN_TIMEOUT: Duration = Duration::from_secs(5);

/// What to capture. The numbers are the system's ids of the monitor / window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ScreenSource {
    Monitor(u32),
    Window(u32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScreenEntry {
    pub source: ScreenSource,
    pub name: String,
}

/// The number in a device name like `\\.\DISPLAY2` (what Windows calls display 2); `None` without one.
pub fn display_number(name: &str) -> Option<u32> {
    let up = name.to_uppercase();
    let at = up.rfind("DISPLAY")? + "DISPLAY".len();
    up[at..].chars().take_while(char::is_ascii_digit).collect::<String>().parse().ok()
}

/// Monitors only (no window scan, which is slow and noisy), in the order people count them: by the
/// system's display number when the name has one, else primary first, then left to right, top to bottom.
#[cfg(not(target_os = "android"))]
pub fn list_monitors() -> Result<Vec<ScreenEntry>> {
    let mut found = Vec::new();
    for m in Monitor::all().map_err(|e| anyhow!("monitor query failed: {e}"))? {
        let Ok(id) = m.id() else { continue };
        let name = m.name().unwrap_or_else(|_| format!("Screen {id}"));
        let key = (display_number(&name).unwrap_or(u32::MAX), !m.is_primary().unwrap_or(false), m.x().unwrap_or(0), m.y().unwrap_or(0), id);
        found.push((key, ScreenEntry { source: ScreenSource::Monitor(id), name }));
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(found.into_iter().map(|(_, e)| e).collect())
}

/// No screens are listed on Android (yet).
#[cfg(target_os = "android")]
pub fn list_monitors() -> Result<Vec<ScreenEntry>> {
    Ok(Vec::new())
}

#[cfg(target_os = "android")]
pub fn list_screens() -> Result<Vec<ScreenEntry>> {
    Ok(Vec::new())
}

/// All monitors, then all visible (not minimized, titled) windows, in the system's order.
#[cfg(not(target_os = "android"))]
pub fn list_screens() -> Result<Vec<ScreenEntry>> {
    let mut out = list_monitors()?;
    if let Ok(windows) = Window::all() {
        for w in windows {
            let (Ok(id), Ok(title)) = (w.id(), w.title()) else { continue };
            if title.trim().is_empty() || w.is_minimized().unwrap_or(false) {
                continue;
            }
            let app = w.app_name().unwrap_or_default();
            let name = if app.is_empty() { title } else { format!("{app} - {title}") };
            out.push(ScreenEntry { source: ScreenSource::Window(id), name });
        }
    }
    Ok(out)
}

/// RGBA pixels (as `xcap` delivers them) to a `Frame`: drops the alpha channel, and keeps only every
/// n-th pixel when the picture is bigger than `MAX_DIMENSION` (5K and 8K displays).
pub fn rgba_to_frame(width: u32, height: u32, rgba: &[u8]) -> Result<Frame> {
    let (w, h) = (width as usize, height as usize);
    ensure!(w > 0 && h > 0 && rgba.len() == w * h * 4, "bad RGBA buffer: {} bytes for {width}x{height}", rgba.len());
    let step = width.max(height).div_ceil(MAX_DIMENSION).max(1) as usize;
    let (out_w, out_h) = (w.div_ceil(step), h.div_ceil(step));
    let mut rgb = Vec::with_capacity(out_w * out_h * 3);
    for y in (0..h).step_by(step) {
        for x in (0..w).step_by(step) {
            let i = (y * w + x) * 4;
            rgb.extend_from_slice(&rgba[i..i + 3]);
        }
    }
    Ok(Frame::new(out_w as u32, out_h as u32, rgb)?)
}

#[cfg(not(target_os = "android"))]
enum Target {
    Monitor(Monitor),
    Window(Window),
}

#[cfg(not(target_os = "android"))]
impl Target {
    fn find(source: ScreenSource) -> Result<Target> {
        match source {
            ScreenSource::Monitor(id) => {
                let all = Monitor::all().map_err(|e| anyhow!("{e}"))?;
                all.into_iter().find(|m| m.id().ok() == Some(id)).map(Target::Monitor).context("that screen is gone")
            }
            ScreenSource::Window(id) => {
                let all = Window::all().map_err(|e| anyhow!("{e}"))?;
                all.into_iter().find(|w| w.id().ok() == Some(id)).map(Target::Window).context("that window is gone")
            }
        }
    }

    fn grab(&self) -> Result<Frame> {
        let img = match self {
            Target::Monitor(m) => m.capture_image(),
            Target::Window(w) => w.capture_image(),
        }
        .map_err(|e| anyhow!("{e}"))?;
        rgba_to_frame(img.width(), img.height(), img.as_raw())
    }
}

/// A running screen capture; stops on `stop` or drop.
pub struct ScreenCapture {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl ScreenCapture {
    /// Start grabbing `source` into `slot` at `fps` (1..=30). Returns once the first picture is in.
    #[cfg(not(target_os = "android"))]
    pub fn start(source: ScreenSource, slot: FrameSlot, fps: u32) -> Result<ScreenCapture> {
        let stop = Arc::new(AtomicBool::new(false));
        let (opened_tx, opened_rx) = mpsc::channel::<Result<(), String>>();
        let period = Duration::from_secs_f64(1.0 / fps.clamp(1, 30) as f64);
        let thread = thread::Builder::new().name("screen".into()).spawn({
            let stop = stop.clone();
            move || capture_loop(source, slot, period, stop, opened_tx)
        })?;
        match opened_rx.recv_timeout(OPEN_TIMEOUT) {
            Ok(Ok(())) => Ok(ScreenCapture { stop, thread: Some(thread) }),
            Ok(Err(e)) => Err(anyhow!(e)).context("cannot capture the screen"),
            Err(_) => {
                stop.store(true, Ordering::Relaxed);
                Err(anyhow!("the first picture took longer than {} s", OPEN_TIMEOUT.as_secs()))
            }
        }
    }

    #[cfg(target_os = "android")]
    pub fn start(_source: ScreenSource, _slot: FrameSlot, _fps: u32) -> Result<ScreenCapture> {
        Err(anyhow!("screen capture is not available on Android"))
    }

    /// False once the capture ended by itself (window closed) or was stopped.
    pub fn is_running(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for ScreenCapture {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(not(target_os = "android"))]
fn capture_loop(source: ScreenSource, slot: FrameSlot, period: Duration, stop: Arc<AtomicBool>, opened: mpsc::Sender<Result<(), String>>) {
    let target = match Target::find(source).and_then(|t| t.grab().map(|first| (t, first))) {
        Ok((target, first)) => {
            slot.put(first);
            let _ = opened.send(Ok(()));
            target
        }
        Err(e) => {
            let _ = opened.send(Err(format!("{e:#}")));
            return;
        }
    };
    let mut errors = 0;
    while !stop.load(Ordering::Relaxed) {
        let started = Instant::now();
        match target.grab() {
            Ok(frame) => {
                errors = 0;
                slot.put(frame);
            }
            Err(e) => {
                errors += 1;
                tracing::debug!("screen grab failed ({errors}): {e:#}");
                if errors >= MAX_CONSECUTIVE_ERRORS {
                    crate::debuglog::warn(format!("screen capture lost: {e:#}"));
                    break;
                }
            }
        }
        thread::sleep(period.saturating_sub(started.elapsed()).max(Duration::from_millis(5)));
    }
    slot.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alpha_is_dropped() {
        let f = rgba_to_frame(2, 1, &[1, 2, 3, 255, 4, 5, 6, 0]).unwrap();
        assert_eq!((f.width(), f.height()), (2, 1));
        assert_eq!(f.rgb(), &[1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn bad_buffers_are_refused() {
        assert!(rgba_to_frame(2, 2, &[0; 15]).is_err(), "one byte short");
        assert!(rgba_to_frame(2, 2, &[0; 17]).is_err(), "one byte too many");
        assert!(rgba_to_frame(0, 5, &[]).is_err());
        assert!(rgba_to_frame(5, 0, &[]).is_err());
    }

    #[test]
    fn pictures_up_to_the_limit_are_kept_whole() {
        let f = rgba_to_frame(MAX_DIMENSION, 1, &vec![9; MAX_DIMENSION as usize * 4]).unwrap();
        assert_eq!((f.width(), f.height()), (MAX_DIMENSION, 1));
        let g = rgba_to_frame(5, 3, &vec![7; 5 * 3 * 4]).unwrap();
        assert_eq!((g.width(), g.height(), g.rgb().len()), (5, 3, 45));
    }

    #[test]
    fn big_pictures_are_thinned_to_fit() {
        // 8192 x 2, red = x % 256: every second pixel is kept
        let (w, h) = (8192u32, 2u32);
        let mut rgba = Vec::new();
        for _y in 0..h {
            for x in 0..w {
                rgba.extend([(x % 256) as u8, 0, 0, 255]);
            }
        }
        let f = rgba_to_frame(w, h, &rgba).unwrap();
        assert_eq!((f.width(), f.height()), (4096, 1));
        assert_eq!(f.pixel(0, 0), Some([0, 0, 0]));
        assert_eq!(f.pixel(1, 0), Some([2, 0, 0]));
        assert_eq!(f.pixel(200, 0), Some([(400 % 256) as u8, 0, 0]));
    }

    #[test]
    fn one_pixel_over_the_limit_is_thinned_with_rounding_up() {
        let f = rgba_to_frame(MAX_DIMENSION + 1, 1, &vec![1; (MAX_DIMENSION as usize + 1) * 4]).unwrap();
        assert_eq!((f.width(), f.height()), (2049, 1));
    }

    #[test]
    fn tall_pictures_are_thinned_too() {
        let f = rgba_to_frame(1, MAX_DIMENSION * 2, &vec![3; MAX_DIMENSION as usize * 2 * 4]).unwrap();
        assert_eq!((f.width(), f.height()), (1, MAX_DIMENSION));
    }
}

#[cfg(test)]
mod display_number_tests {
    use super::display_number;

    #[test]
    fn the_number_after_display_is_found() {
        assert_eq!(display_number(r"\\.\DISPLAY2"), Some(2));
        assert_eq!(display_number(r"\\.\DISPLAY12"), Some(12));
        assert_eq!(display_number("display3"), Some(3));
        assert_eq!(display_number(r"\\.\DISPLAY1\Monitor0"), Some(1));
    }

    #[test]
    fn names_without_a_number_give_none() {
        for name in ["Generic PnP Monitor", "DISPLAY", "Screen 3", "", "DISPLAYX"] {
            assert_eq!(display_number(name), None, "{name:?}");
        }
    }
}
