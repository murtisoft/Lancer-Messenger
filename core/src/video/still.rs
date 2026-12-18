//! The `Still image` video source: a black 720p picture with the user's avatar in the middle.
//! `still_frame` draws it (pure); `StillCapture` keeps putting it into a slot a few times a second
//! (like a camera would), so the encoder, the settings preview and the call tile all work as usual.

use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use super::{
    frame::Frame,
    i420::{VIDEO_H, VIDEO_W},
    slot::FrameSlot,
};

/// Side of the avatar square on the 1280x720 picture.
pub const AVATAR_SIDE: u32 = 256;
/// How often the same picture is put into the slot (the VP8 encoder needs a steady feed).
const PERIOD: Duration = Duration::from_millis(250);

/// The avatar as raw straight-alpha RGBA pixels (the app decodes its image into this).
pub struct StillAvatar<'a> {
    pub width: u32,
    pub height: u32,
    pub rgba: &'a [u8],
}

/// Black `VIDEO_W` x `VIDEO_H` frame; with an avatar, it is scaled to `AVATAR_SIDE` (bilinear,
/// alpha blended over black, so rounded corners stay black) and centred. A malformed avatar
/// (zero size or wrong buffer length) is left out. Pure.
pub fn still_frame(avatar: Option<StillAvatar>) -> Frame {
    let (w, h) = (VIDEO_W as usize, VIDEO_H as usize);
    let mut rgb = vec![0u8; w * h * 3];
    if let Some(a) = avatar.filter(|a| a.width > 0 && a.height > 0 && a.rgba.len() == a.width as usize * a.height as usize * 4) {
        let side = AVATAR_SIDE as usize;
        let (x0, y0) = ((w - side) / 2, (h - side) / 2);
        for dy in 0..side {
            for dx in 0..side {
                let px = sample(&a, dx as f32 / side as f32, dy as f32 / side as f32);
                let alpha = px[3] / 255.0;
                let at = ((y0 + dy) * w + x0 + dx) * 3;
                for c in 0..3 {
                    rgb[at + c] = (px[c] * alpha).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
    Frame::new(VIDEO_W, VIDEO_H, rgb).expect("1280x720 RGB is a valid frame")
}

/// Bilinear sample of `a` at (`u`, `v`) in 0..1 (pixel centres); gives R, G, B, A as floats.
fn sample(a: &StillAvatar, u: f32, v: f32) -> [f32; 4] {
    let (aw, ah) = (a.width as usize, a.height as usize);
    let fx = (u * aw as f32 - 0.5).clamp(0.0, (aw - 1) as f32);
    let fy = (v * ah as f32 - 0.5).clamp(0.0, (ah - 1) as f32);
    let (x0, y0) = (fx.floor() as usize, fy.floor() as usize);
    let (x1, y1) = ((x0 + 1).min(aw - 1), (y0 + 1).min(ah - 1));
    let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
    let at = |x: usize, y: usize, c: usize| a.rgba[(y * aw + x) * 4 + c] as f32;
    let mut out = [0.0; 4];
    for (c, o) in out.iter_mut().enumerate() {
        let top = at(x0, y0, c) * (1.0 - tx) + at(x1, y0, c) * tx;
        let bottom = at(x0, y1, c) * (1.0 - tx) + at(x1, y1, c) * tx;
        *o = top * (1.0 - ty) + bottom * ty;
    }
    out
}

/// A running still-image feed; stops on `stop` or drop.
pub struct StillCapture {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl StillCapture {
    /// Put `frame` into `slot` now and then every `PERIOD` until stopped.
    pub fn start(frame: Frame, slot: FrameSlot) -> StillCapture {
        let stop = Arc::new(AtomicBool::new(false));
        slot.put(frame.clone());
        let thread = thread::Builder::new().name("still".into()).spawn({
            let stop = stop.clone();
            move || {
                while !stop.load(Ordering::Relaxed) {
                    thread::sleep(PERIOD);
                    if !stop.load(Ordering::Relaxed) {
                        slot.put(frame.clone());
                    }
                }
            }
        });
        StillCapture { stop, thread: thread.ok() }
    }

    /// False once stopped.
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

impl Drop for StillCapture {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_black(f: &Frame) -> bool {
        f.rgb().iter().all(|&b| b == 0)
    }

    fn solid(w: u32, h: u32, px: [u8; 4]) -> Vec<u8> {
        px.iter().copied().cycle().take((w * h * 4) as usize).collect()
    }

    #[test]
    fn without_an_avatar_the_frame_is_black_720p() {
        let f = still_frame(None);
        assert_eq!((f.width(), f.height()), (VIDEO_W, VIDEO_H));
        assert!(is_black(&f));
    }

    #[test]
    fn the_avatar_sits_in_the_middle_and_nothing_else_changes() {
        let rgba = solid(4, 4, [200, 10, 20, 255]);
        let f = still_frame(Some(StillAvatar { width: 4, height: 4, rgba: &rgba }));
        assert_eq!(f.pixel(VIDEO_W / 2, VIDEO_H / 2), Some([200, 10, 20]));
        let (x0, y0) = ((VIDEO_W - AVATAR_SIDE) / 2, (VIDEO_H - AVATAR_SIDE) / 2);
        assert_eq!(f.pixel(x0, y0), Some([200, 10, 20]), "first avatar pixel");
        assert_eq!(f.pixel(x0 + AVATAR_SIDE - 1, y0 + AVATAR_SIDE - 1), Some([200, 10, 20]), "last avatar pixel");
        assert_eq!(f.pixel(x0 - 1, VIDEO_H / 2), Some([0, 0, 0]));
        assert_eq!(f.pixel(x0 + AVATAR_SIDE, VIDEO_H / 2), Some([0, 0, 0]));
        assert_eq!(f.pixel(VIDEO_W / 2, y0 - 1), Some([0, 0, 0]));
        assert_eq!(f.pixel(0, 0), Some([0, 0, 0]));
    }

    #[test]
    fn transparent_pixels_stay_black_and_half_transparent_ones_blend() {
        let clear = solid(2, 2, [255, 255, 255, 0]);
        assert!(is_black(&still_frame(Some(StillAvatar { width: 2, height: 2, rgba: &clear }))));
        let half = solid(2, 2, [200, 100, 50, 128]);
        let f = still_frame(Some(StillAvatar { width: 2, height: 2, rgba: &half }));
        let [r, g, b] = f.pixel(VIDEO_W / 2, VIDEO_H / 2).unwrap();
        assert!((98..=102).contains(&r) && (49..=51).contains(&g) && (24..=26).contains(&b), "{r} {g} {b}");
    }

    #[test]
    fn a_malformed_avatar_is_left_out() {
        let short = vec![255u8; 10];
        assert!(is_black(&still_frame(Some(StillAvatar { width: 4, height: 4, rgba: &short }))));
        assert!(is_black(&still_frame(Some(StillAvatar { width: 0, height: 4, rgba: &[] }))));
        assert!(is_black(&still_frame(Some(StillAvatar { width: 4, height: 0, rgba: &[] }))));
    }

    #[test]
    fn a_one_pixel_avatar_does_not_panic() {
        let f = still_frame(Some(StillAvatar { width: 1, height: 1, rgba: &[9, 8, 7, 255] }));
        assert_eq!(f.pixel(VIDEO_W / 2, VIDEO_H / 2), Some([9, 8, 7]));
    }

    #[test]
    fn the_capture_fills_the_slot_at_once_and_stops() {
        let slot = FrameSlot::new();
        let mut c = StillCapture::start(still_frame(None), slot.clone());
        assert_eq!(slot.seq(), 1, "the first picture is there before `start` returns");
        assert!(c.is_running());
        c.stop();
        assert!(!c.is_running());
        let seq = slot.seq();
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(slot.seq(), seq, "nothing is put after stop");
    }
}
