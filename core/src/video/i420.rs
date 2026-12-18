//! Planar YUV 4:2:0 pictures (BT.601, limited range) for the video codec. Pure: no devices, no libvpx.
//! `I420::from_frame` letterboxes any RGB `Frame` into a fixed canvas; `to_frame` converts back.

use super::frame::{Frame, FrameError};

/// Canvas every call video is encoded at (16:9; other aspect ratios get black bars).
pub const VIDEO_W: u32 = 1280;
pub const VIDEO_H: u32 = 720;

/// Y plane `width * height`; U and V planes `((width + 1) / 2) * ((height + 1) / 2)`, rows tightly packed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct I420 {
    pub width: u32,
    pub height: u32,
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
}

/// Where a `src_w` x `src_h` picture lands inside a `dst_w` x `dst_h` canvas: `(x, y, w, h)`.
/// Scaled to fit (enlarging allowed), size and offset rounded to even numbers so chroma blocks line up.
pub fn letterbox_rect(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> (u32, u32, u32, u32) {
    let (src_w, src_h) = (src_w.max(1) as u64, src_h.max(1) as u64);
    let (dst_w, dst_h) = (dst_w.max(2) as u64, dst_h.max(2) as u64);
    // Compare src_w/src_h with dst_w/dst_h without floats.
    let (w, h) = if src_w * dst_h >= dst_w * src_h {
        (dst_w, (src_h * dst_w / src_w).max(1))
    } else {
        ((src_w * dst_h / src_h).max(1), dst_h)
    };
    let even = |v: u64, max: u64| (v & !1).clamp(2, max & !1);
    let (w, h) = (even(w, dst_w), even(h, dst_h));
    let (x, y) = (((dst_w - w) / 2) & !1, ((dst_h - h) / 2) & !1);
    (x as u32, y as u32, w as u32, h as u32)
}

fn luma(r: i32, g: i32, b: i32) -> u8 {
    (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16).clamp(0, 255) as u8
}
fn chroma_u(r: i32, g: i32, b: i32) -> u8 {
    (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128).clamp(0, 255) as u8
}
fn chroma_v(r: i32, g: i32, b: i32) -> u8 {
    (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128).clamp(0, 255) as u8
}

impl I420 {
    /// An all-black picture (Y 16, U/V 128).
    pub fn black(width: u32, height: u32) -> I420 {
        let (w, h) = (width as usize, height as usize);
        let c = w.div_ceil(2) * h.div_ceil(2);
        I420 { width, height, y: vec![16; w * h], u: vec![128; c], v: vec![128; c] }
    }

    /// Letterbox `frame` into a `dst_w` x `dst_h` canvas (nearest-neighbour scaling, black bars).
    /// `dst_w` and `dst_h` must be even.
    pub fn from_frame(frame: &Frame, dst_w: u32, dst_h: u32) -> I420 {
        let mut out = I420::black(dst_w, dst_h);
        let (rx, ry, rw, rh) = letterbox_rect(frame.width(), frame.height(), dst_w, dst_h);
        let (sw, sh) = (frame.width() as u64, frame.height() as u64);
        let rgb = frame.rgb();
        let sample = |x: u32, y: u32| -> [i32; 3] {
            let sx = ((x - rx) as u64 * sw / rw as u64).min(sw - 1) as usize;
            let sy = ((y - ry) as u64 * sh / rh as u64).min(sh - 1) as usize;
            let i = (sy * sw as usize + sx) * 3;
            [rgb[i] as i32, rgb[i + 1] as i32, rgb[i + 2] as i32]
        };
        let cw = dst_w.div_ceil(2) as usize;
        for by in (ry..ry + rh).step_by(2) {
            for bx in (rx..rx + rw).step_by(2) {
                let mut sum = [0i32; 3];
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let p = sample(bx + dx, by + dy);
                    out.y[((by + dy) * dst_w + bx + dx) as usize] = luma(p[0], p[1], p[2]);
                    for k in 0..3 {
                        sum[k] += p[k];
                    }
                }
                let (r, g, b) = ((sum[0] + 2) / 4, (sum[1] + 2) / 4, (sum[2] + 2) / 4);
                let ci = (by / 2) as usize * cw + (bx / 2) as usize;
                out.u[ci] = chroma_u(r, g, b);
                out.v[ci] = chroma_v(r, g, b);
            }
        }
        out
    }

    /// Convert to an RGB frame (same size). Fails if the size is empty or over the frame limit,
    /// or if a plane has the wrong length.
    pub fn to_frame(&self) -> Result<Frame, FrameError> {
        let (w, h) = (self.width as usize, self.height as usize);
        let cw = w.div_ceil(2);
        let want_c = cw * h.div_ceil(2);
        if self.y.len() != w * h || self.u.len() != want_c || self.v.len() != want_c {
            return Err(FrameError::BadLength { width: self.width, height: self.height, want: w * h + 2 * want_c, got: self.y.len() + self.u.len() + self.v.len() });
        }
        let mut rgb = Vec::with_capacity(w * h * 3);
        for y in 0..h {
            for x in 0..w {
                let c = self.y[y * w + x] as i32 - 16;
                let ci = (y / 2) * cw + x / 2;
                let (d, e) = (self.u[ci] as i32 - 128, self.v[ci] as i32 - 128);
                rgb.push(((298 * c + 409 * e + 128) >> 8).clamp(0, 255) as u8);
                rgb.push(((298 * c - 100 * d - 208 * e + 128) >> 8).clamp(0, 255) as u8);
                rgb.push(((298 * c + 516 * d + 128) >> 8).clamp(0, 255) as u8);
            }
        }
        Frame::new(self.width, self.height, rgb)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letterbox_fits_and_stays_even() {
        assert_eq!(letterbox_rect(1280, 720, 1280, 720), (0, 0, 1280, 720));
        assert_eq!(letterbox_rect(640, 480, 1280, 720), (160, 0, 960, 720));
        assert_eq!(letterbox_rect(360, 720, 1280, 720), (460, 0, 360, 720));
        assert_eq!(letterbox_rect(1920, 800, 1280, 720), (0, 94, 1280, 532));
        for (w, h) in [(1, 1), (333, 777), (1281, 721), (5000, 100)] {
            let (x, y, rw, rh) = letterbox_rect(w, h, 1280, 720);
            assert!([x, y, rw, rh].iter().all(|v| v % 2 == 0), "{w}x{h}");
            assert!(x + rw <= 1280 && y + rh <= 720 && rw >= 2 && rh >= 2);
        }
    }

    #[test]
    fn colour_survives_a_round_trip_and_bars_are_black() {
        let red = [200u8, 30, 30];
        let frame = Frame::solid(320, 240, red).unwrap();
        let back = I420::from_frame(&frame, VIDEO_W, VIDEO_H).to_frame().unwrap();
        assert_eq!((back.width(), back.height()), (VIDEO_W, VIDEO_H));
        let c = back.pixel(640, 360).unwrap();
        assert!((0..3).all(|k| (c[k] as i32 - red[k] as i32).abs() <= 10), "{c:?}");
        let bar = back.pixel(10, 10).unwrap();
        assert!(bar.iter().all(|v| *v < 20), "{bar:?}");
    }

    #[test]
    fn wrong_plane_length_is_an_error() {
        let mut pic = I420::black(4, 4);
        pic.u.pop();
        assert!(pic.to_frame().is_err());
    }
}
