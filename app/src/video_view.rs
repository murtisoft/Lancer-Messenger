//! Live video in the UI: turns `Frame`s into Slint images and polls a `FrameSlot` on a timer.

use std::time::Duration;

use lancer_core::video::{
    frame::{fit_size, Frame},
    slot::FrameSlot,
};
use slint::{Image, Rgb8Pixel, SharedPixelBuffer, Timer, TimerMode};

/// Poll interval of the view: about 15 pictures per second.
pub const VIEW_INTERVAL: Duration = Duration::from_millis(66);

/// A frame as a Slint image (one copy of the pixels).
pub fn frame_image(frame: &Frame) -> Image {
    Image::from_rgb8(SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(frame.rgb(), frame.width(), frame.height()))
}

/// A frame shrunk to fit `max_w` x `max_h` (never enlarged) by taking every n-th pixel: only the
/// pixels that end up in the image are read, so a 1080p screen costs about as much as the small
/// picture. For small previews; it is not smooth.
pub fn frame_image_fit(frame: &Frame, max_w: u32, max_h: u32) -> Image {
    let (w, h) = (frame.width() as usize, frame.height() as usize);
    let (tw, th) = fit_size(frame.width(), frame.height(), max_w, max_h);
    if (tw as usize, th as usize) == (w, h) {
        return frame_image(frame);
    }
    let mut buf = SharedPixelBuffer::<Rgb8Pixel>::new(tw, th);
    let (src, out) = (frame.rgb(), buf.make_mut_bytes());
    for y in 0..th as usize {
        let row = (y * h / th as usize) * w;
        for x in 0..tw as usize {
            let at = (row + x * w / tw as usize) * 3;
            out[(y * tw as usize + x) * 3..][..3].copy_from_slice(&src[at..at + 3]);
        }
    }
    Image::from_rgb8(buf)
}

/// Every `VIEW_INTERVAL`, call `show(Some(image))` with the newest frame of `slot` if there is a
/// new one, and `show(None)` once when the slot is emptied (capture stopped). Frames that arrive
/// faster than the interval are skipped. Keep the returned timer alive: dropping it stops the view.
pub fn pump(slot: FrameSlot, show: impl Fn(Option<Image>) + 'static) -> Timer {
    pump_small(slot, VIEW_INTERVAL, None, show)
}

/// Like `pump` with its own interval and, with `fit`, pictures shrunk to at most that size (small
/// previews: far less copying and texture upload than a full frame).
pub fn pump_small(slot: FrameSlot, interval: Duration, fit: Option<(u32, u32)>, show: impl Fn(Option<Image>) + 'static) -> Timer {
    let timer = Timer::default();
    let (mut seen, mut showing) = (0u64, false);
    timer.start(TimerMode::Repeated, interval, move || match slot.take_newer(seen) {
        Some((seq, frame)) => {
            (seen, showing) = (seq, true);
            show(Some(match fit {
                Some((w, h)) => frame_image_fit(&frame, w, h),
                None => frame_image(&frame),
            }));
        }
        None if showing && slot.latest().is_none() => {
            showing = false;
            show(None);
        }
        None => {}
    });
    timer
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 4x2 frame whose pixel (x, y) is `[x, y, 0]`.
    fn gradient() -> Frame {
        let rgb = (0..2u8).flat_map(|y| (0..4u8).flat_map(move |x| [x, y, 0])).collect();
        Frame::new(4, 2, rgb).unwrap()
    }

    #[test]
    fn fit_takes_every_nth_pixel() {
        let img = frame_image_fit(&gradient(), 2, 1).to_rgb8().unwrap();
        assert_eq!((img.width(), img.height()), (2, 1));
        let px: Vec<(u8, u8)> = img.as_slice().iter().map(|p| (p.r, p.g)).collect();
        assert_eq!(px, [(0, 0), (2, 0)]);
    }

    #[test]
    fn fit_never_enlarges() {
        let img = frame_image_fit(&gradient(), 640, 360).to_rgb8().unwrap();
        assert_eq!((img.width(), img.height()), (4, 2));
        assert_eq!(img.as_slice()[7].r, 3); // last pixel of the second row: x = 3
    }
}
