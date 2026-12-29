//! Camera capture with `nokhwa`: a thread opens the camera and keeps the newest picture in a
//! `FrameSlot`. The camera is opened inside the thread because it is not `Send` on every platform.
//! MJPEG pictures are decoded with `Frame::decode_jpeg` (nokhwa's own decoder is not built in).

#![cfg_attr(target_os = "android", allow(unused))] // no capture on Android: only the stubs below are used

use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex, PoisonError,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{anyhow, Result};
#[cfg(not(target_os = "android"))]
use nokhwa::{
    pixel_format::RgbFormat,
    utils::{ApiBackend, CameraFormat, CameraIndex, FrameFormat, RequestedFormat, RequestedFormatType},
    Buffer, Camera,
};

use super::{frame::Frame, slot::FrameSlot, Opening, Worker};

/// This many failed reads in a row end the capture (camera unplugged or taken by another app).
const MAX_CONSECUTIVE_ERRORS: u32 = 30;
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);

/// One lock per camera index, held by the capture thread for as long as it has the device.
static DEVICES: Mutex<BTreeMap<u32, Arc<Mutex<()>>>> = Mutex::new(BTreeMap::new());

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

/// Marks a `Worker` as a camera capture.
pub enum CameraKind {}

/// A running capture; stops (and releases the camera) on `stop` or drop.
pub type CameraCapture = Worker<CameraKind>;

impl CameraCapture {
    /// Open camera `index` on its own thread, which then fills `slot`. Returns at once.
    #[cfg(not(target_os = "android"))]
    pub fn open(index: u32, slot: FrameSlot) -> Result<Opening<CameraCapture>> {
        let stop = Arc::new(AtomicBool::new(false));
        let (opened_tx, opened) = mpsc::channel::<Result<(), String>>();
        let thread = thread::Builder::new().name("camera".into()).spawn({
            let stop = stop.clone();
            move || capture_loop(index, slot, stop, opened_tx)
        })?;
        Ok(Opening {
            stop,
            thread: Some(thread),
            opened,
            since: Instant::now(),
            timeout: OPEN_TIMEOUT,
            failed: "cannot open the camera",
            late: "the camera did not open in time",
            build: Worker::new,
        })
    }

    #[cfg(target_os = "android")]
    pub fn open(_index: u32, _slot: FrameSlot) -> Result<Opening<CameraCapture>> {
        Err(anyhow!("the camera is not available on Android"))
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
    // Wait for an earlier capture of this camera (dropped while opening, or the settings preview)
    // to release it. `_held` is declared before `camera`, so it is released after the camera.
    let device = DEVICES.lock().unwrap_or_else(PoisonError::into_inner).entry(index).or_default().clone();
    let _held = device.lock().unwrap_or_else(PoisonError::into_inner);
    if stop.load(Ordering::Relaxed) {
        return; // nobody wants this one any more
    }
    let mut camera = match open_camera(index) {
        Ok(c) => c,
        Err(e) => {
            let _ = opened.send(Err(e.to_string()));
            return;
        }
    };
    let _ = opened.send(Ok(()));
    let mut errors = 0;
    // A thread abandoned by a dropped or timed out opening must leave the slot alone: it may be in use again.
    while !stop.load(Ordering::Relaxed) {
        match camera.frame().map_err(|e| anyhow!("{e}")).and_then(|b| to_frame(&b)) {
            Ok(frame) => {
                errors = 0;
                if !stop.load(Ordering::Relaxed) {
                    slot.put(frame);
                }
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
    if !stop.load(Ordering::Relaxed) {
        slot.clear(); // ended by itself; after a stop the slot belongs to the owner
    }
}
