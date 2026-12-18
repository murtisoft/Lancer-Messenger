//! Camera capture with `nokhwa`: a thread opens the camera and keeps the newest picture in a
//! `FrameSlot`. The camera is opened inside the thread because it is not `Send` on every platform.
//! MJPEG pictures are decoded with `Frame::decode_jpeg` (nokhwa's own decoder is not built in).

#![cfg_attr(target_os = "android", allow(unused))] // no capture on Android: only the stubs below are used

use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use anyhow::{anyhow, Context, Result};
#[cfg(not(target_os = "android"))]
use nokhwa::{
    pixel_format::RgbFormat,
    utils::{ApiBackend, CameraFormat, CameraIndex, FrameFormat, RequestedFormat, RequestedFormatType},
    Buffer, Camera,
};

use super::{frame::Frame, slot::FrameSlot};

/// This many failed reads in a row end the capture (camera unplugged or taken by another app).
const MAX_CONSECUTIVE_ERRORS: u32 = 30;
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);

/// A camera the system knows about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CameraEntry {
    pub index: u32,
    pub name: String,
}

/// All cameras the system reports (empty when there are none).
#[cfg(not(target_os = "android"))]
pub fn list_cameras() -> Result<Vec<CameraEntry>> {
    let found = nokhwa::query(ApiBackend::Auto).map_err(|e| anyhow!("camera query failed: {e}"))?;
    Ok(found
        .iter()
        .filter_map(|c| match c.index() {
            CameraIndex::Index(i) => Some(CameraEntry { index: *i, name: c.human_name() }),
            CameraIndex::String(_) => None,
        })
        .collect())
}

/// No cameras are listed on Android (yet).
#[cfg(target_os = "android")]
pub fn list_cameras() -> Result<Vec<CameraEntry>> {
    Ok(Vec::new())
}

/// One nokhwa buffer as a `Frame`.
#[cfg(not(target_os = "android"))]
fn to_frame(buf: &Buffer) -> Result<Frame> {
    if buf.source_frame_format() == FrameFormat::MJPEG {
        return Ok(Frame::decode_jpeg(buf.buffer())?);
    }
    let img = buf.decode_image::<RgbFormat>().map_err(|e| anyhow!("{e}"))?;
    Ok(Frame::new(img.width(), img.height(), img.into_raw())?)
}

/// A running capture; stops (and releases the camera) on `stop` or drop.
pub struct CameraCapture {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl CameraCapture {
    /// Open camera `index` and start filling `slot`. Returns once the camera is open (or failed).
    #[cfg(not(target_os = "android"))]
    pub fn start(index: u32, slot: FrameSlot) -> Result<CameraCapture> {
        let stop = Arc::new(AtomicBool::new(false));
        let (opened_tx, opened_rx) = mpsc::channel::<Result<(), String>>();
        let thread = thread::Builder::new().name("camera".into()).spawn({
            let stop = stop.clone();
            move || capture_loop(index, slot, stop, opened_tx)
        })?;
        match opened_rx.recv_timeout(OPEN_TIMEOUT) {
            Ok(Ok(())) => Ok(CameraCapture { stop, thread: Some(thread) }),
            Ok(Err(e)) => Err(anyhow!(e)).context("cannot open the camera"),
            Err(_) => {
                stop.store(true, Ordering::Relaxed);
                Err(anyhow!("the camera did not open in {} s", OPEN_TIMEOUT.as_secs()))
            }
        }
    }

    #[cfg(target_os = "android")]
    pub fn start(_index: u32, _slot: FrameSlot) -> Result<CameraCapture> {
        Err(anyhow!("the camera is not available on Android"))
    }

    /// False once the capture ended by itself (camera lost) or was stopped.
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

impl Drop for CameraCapture {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Open camera `index` and its stream. The closest MJPEG mode to the 1280x720 canvas at 30 fps comes first
/// (the highest frame rate alone can pick a tiny picture); the other modes are only for cameras that refuse it.
#[cfg(not(target_os = "android"))]
fn open_camera(index: u32) -> Result<Camera, nokhwa::NokhwaError> {
    let closest = |f: FrameFormat| RequestedFormatType::Closest(CameraFormat::new_from(1280, 720, f, 30));
    let attempt = |kind: RequestedFormatType| {
        let format = RequestedFormat::new::<RgbFormat>(kind);
        Camera::new(CameraIndex::Index(index), format).and_then(|mut c| c.open_stream().map(|_| c))
    };
    attempt(closest(FrameFormat::MJPEG)).or_else(|first| {
        [closest(FrameFormat::YUYV), closest(FrameFormat::NV12), RequestedFormatType::None]
            .into_iter()
            .find_map(|kind| attempt(kind).ok())
            .ok_or(first)
    })
}

#[cfg(not(target_os = "android"))]
fn capture_loop(index: u32, slot: FrameSlot, stop: Arc<AtomicBool>, opened: mpsc::Sender<Result<(), String>>) {
    let mut camera = match open_camera(index) {
        Ok(c) => c,
        Err(e) => {
            let _ = opened.send(Err(e.to_string()));
            return;
        }
    };
    let _ = opened.send(Ok(()));
    let mut errors = 0;
    while !stop.load(Ordering::Relaxed) {
        match camera.frame().map_err(|e| anyhow!("{e}")).and_then(|b| to_frame(&b)) {
            Ok(frame) => {
                errors = 0;
                slot.put(frame);
            }
            Err(e) => {
                errors += 1;
                tracing::debug!("camera frame failed ({errors}): {e:#}");
                if errors >= MAX_CONSECUTIVE_ERRORS {
                    crate::debuglog::warn(format!("camera lost: {e:#}"));
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
        }
    }
    let _ = camera.stop_stream();
    slot.clear();
}
