//! One video frame (RGB8) with JPEG decoding (camera MJPEG pictures) and size fitting. Pure: no devices, no network.
//! Capture sources produce `Frame`s, the codec encodes them for the wire, the UI shows decoded frames.

use std::io::Cursor;

use image::{codecs::jpeg::JpegDecoder, DynamicImage, ImageDecoder};
#[cfg(test)]
use image::{codecs::jpeg::JpegEncoder, ExtendedColorType};

/// Largest accepted width or height (a remote peer must not make us allocate without limit).
pub const MAX_DIMENSION: u32 = 4096;
/// JPEG quality the tests use.
#[cfg(test)]
pub const DEFAULT_QUALITY: u8 = 70;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum FrameError {
    #[error("frame size {0}x{1} is empty or larger than {MAX_DIMENSION}")]
    BadSize(u32, u32),
    #[error("pixel data is {got} bytes, a {width}x{height} RGB frame needs {want}")]
    BadLength { width: u32, height: u32, want: usize, got: usize },
    #[error("jpeg encode failed: {0}")]
    Encode(String),
    #[error("jpeg decode failed: {0}")]
    Decode(String),
}

/// A decoded picture: `width * height` pixels, 3 bytes each (R, G, B), row by row from the top.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    width: u32,
    height: u32,
    rgb: Vec<u8>,
}

/// Size that fits inside `max_w` x `max_h` with the same aspect ratio. Never enlarges; never 0.
pub fn fit_size(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let (max_w, max_h) = (max_w.max(1), max_h.max(1));
    if w <= max_w && h <= max_h {
        return (w, h);
    }
    let scale = (max_w as f64 / w as f64).min(max_h as f64 / h as f64);
    let side = |v: u32, max: u32| ((v as f64 * scale).round() as u32).clamp(1, max);
    (side(w, max_w), side(h, max_h))
}

impl Frame {
    /// Wrap raw RGB pixels; checks the size limits and that `rgb` has exactly the right length.
    pub fn new(width: u32, height: u32, rgb: Vec<u8>) -> Result<Frame, FrameError> {
        if width == 0 || height == 0 || width > MAX_DIMENSION || height > MAX_DIMENSION {
            return Err(FrameError::BadSize(width, height));
        }
        let want = width as usize * height as usize * 3;
        if rgb.len() != want {
            return Err(FrameError::BadLength { width, height, want, got: rgb.len() });
        }
        Ok(Frame { width, height, rgb })
    }

    /// A frame of one color (tests, placeholders).
    pub fn solid(width: u32, height: u32, color: [u8; 3]) -> Result<Frame, FrameError> {
        let rgb = color.iter().copied().cycle().take(width as usize * height as usize * 3).collect();
        Frame::new(width, height, rgb)
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn rgb(&self) -> &[u8] {
        &self.rgb
    }

    /// The pixel at (`x`, `y`) as `[r, g, b]` (`None` outside the frame).
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 3]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let i = (y as usize * self.width as usize + x as usize) * 3;
        Some([self.rgb[i], self.rgb[i + 1], self.rgb[i + 2]])
    }

    /// Decode JPEG bytes (from a peer: untrusted, so the size is checked before decoding).
    pub fn decode_jpeg(bytes: &[u8]) -> Result<Frame, FrameError> {
        let decoder = JpegDecoder::new(Cursor::new(bytes)).map_err(|e| FrameError::Decode(e.to_string()))?;
        let (w, h) = decoder.dimensions();
        if w == 0 || h == 0 || w > MAX_DIMENSION || h > MAX_DIMENSION {
            return Err(FrameError::BadSize(w, h));
        }
        let img = DynamicImage::from_decoder(decoder).map_err(|e| FrameError::Decode(e.to_string()))?;
        Frame::new(w, h, img.to_rgb8().into_raw())
    }
}

#[cfg(test)]
impl Frame {
    /// Compress to a baseline JPEG; `quality` is 1..=100 (clamped).
    pub fn encode_jpeg(&self, quality: u8) -> Result<Vec<u8>, FrameError> {
        let mut out = Vec::new();
        JpegEncoder::new_with_quality(&mut out, quality.clamp(1, 100))
            .encode(&self.rgb, self.width, self.height, ExtendedColorType::Rgb8)
            .map_err(|e| FrameError::Encode(e.to_string()))?;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Smooth test picture: red grows to the right, green downwards, blue constant.
    fn gradient(w: u32, h: u32) -> Frame {
        let mut rgb = Vec::new();
        for y in 0..h {
            for x in 0..w {
                rgb.extend([(x * 255 / (w - 1)) as u8, (y * 255 / (h - 1)) as u8, 128]);
            }
        }
        Frame::new(w, h, rgb).unwrap()
    }

    /// Deterministic noise (hard to compress, so quality changes the size a lot).
    fn noise(w: u32, h: u32) -> Frame {
        let mut state = 0x1234_5678u32;
        let rgb = (0..w * h * 3)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                (state >> 24) as u8
            })
            .collect();
        Frame::new(w, h, rgb).unwrap()
    }

    fn mean_abs_error(a: &Frame, b: &Frame) -> f64 {
        let total: u64 = a.rgb().iter().zip(b.rgb()).map(|(x, y)| x.abs_diff(*y) as u64).sum();
        total as f64 / a.rgb().len() as f64
    }

    #[test]
    fn new_checks_size_and_length() {
        assert_eq!(Frame::new(0, 4, vec![]), Err(FrameError::BadSize(0, 4)));
        assert_eq!(Frame::new(4, 0, vec![]), Err(FrameError::BadSize(4, 0)));
        assert_eq!(Frame::new(MAX_DIMENSION + 1, 1, vec![]), Err(FrameError::BadSize(MAX_DIMENSION + 1, 1)));
        assert_eq!(Frame::new(2, 2, vec![0; 11]), Err(FrameError::BadLength { width: 2, height: 2, want: 12, got: 11 }));
        assert!(Frame::new(2, 2, vec![0; 12]).is_ok());
    }

    #[test]
    fn solid_and_pixel() {
        let f = Frame::solid(3, 2, [1, 2, 3]).unwrap();
        assert_eq!((f.width(), f.height(), f.rgb().len()), (3, 2, 18));
        assert_eq!(f.pixel(2, 1), Some([1, 2, 3]));
        assert_eq!(f.pixel(3, 0), None);
        assert_eq!(f.pixel(0, 2), None);
    }

    #[test]
    fn fit_size_never_enlarges_and_keeps_the_aspect_ratio() {
        assert_eq!(fit_size(320, 240, 640, 480), (320, 240), "already fits");
        assert_eq!(fit_size(640, 480, 640, 480), (640, 480));
        assert_eq!(fit_size(1920, 1080, 640, 480), (640, 360), "width is the limit");
        assert_eq!(fit_size(1080, 1920, 640, 480), (270, 480), "height is the limit");
        assert_eq!(fit_size(1280, 720, 320, 240), (320, 180));
    }

    #[test]
    fn fit_size_never_returns_zero_or_more_than_the_box() {
        assert_eq!(fit_size(10_000, 1, 100, 100), (100, 1));
        assert_eq!(fit_size(1, 10_000, 100, 100), (1, 100));
        assert_eq!(fit_size(50, 50, 0, 0), (1, 1), "a zero box counts as 1x1");
        for (w, h) in [(4096, 4096), (4000, 3), (7, 4000), (641, 481)] {
            let (fw, fh) = fit_size(w, h, 640, 480);
            assert!((1..=640).contains(&fw) && (1..=480).contains(&fh), "{w}x{h} -> {fw}x{fh}");
        }
    }

    #[test]
    fn jpeg_round_trip_keeps_size_and_looks_the_same() {
        let src = gradient(64, 48);
        let back = Frame::decode_jpeg(&src.encode_jpeg(90).unwrap()).unwrap();
        assert_eq!((back.width(), back.height()), (64, 48));
        let err = mean_abs_error(&src, &back);
        assert!(err < 6.0, "mean error {err}");
    }

    #[test]
    fn jpeg_round_trip_of_a_solid_color_is_close() {
        let src = Frame::solid(32, 32, [200, 50, 50]).unwrap();
        let back = Frame::decode_jpeg(&src.encode_jpeg(DEFAULT_QUALITY).unwrap()).unwrap();
        assert!(mean_abs_error(&src, &back) < 6.0);
    }

    #[test]
    fn jpeg_odd_sizes_round_trip() {
        for (w, h) in [(1, 1), (7, 5), (33, 17)] {
            let back = Frame::decode_jpeg(&gradient_or_solid(w, h).encode_jpeg(80).unwrap()).unwrap();
            assert_eq!((back.width(), back.height()), (w, h));
        }
    }

    fn gradient_or_solid(w: u32, h: u32) -> Frame {
        if w < 2 || h < 2 { Frame::solid(w, h, [9, 9, 9]).unwrap() } else { gradient(w, h) }
    }

    #[test]
    fn lower_quality_makes_smaller_jpegs() {
        let f = noise(96, 64);
        let (low, high) = (f.encode_jpeg(20).unwrap().len(), f.encode_jpeg(90).unwrap().len());
        assert!(low < high, "q20 {low} bytes, q90 {high} bytes");
        assert!(high < f.rgb().len(), "even q90 is smaller than raw");
    }

    #[test]
    fn jpeg_quality_is_clamped() {
        let f = gradient(16, 16);
        assert!(f.encode_jpeg(0).is_ok());
        assert!(f.encode_jpeg(255).is_ok());
    }

    #[test]
    fn decode_rejects_garbage_and_empty_input() {
        assert!(matches!(Frame::decode_jpeg(&[]), Err(FrameError::Decode(_))));
        assert!(matches!(Frame::decode_jpeg(b"definitely not a jpeg"), Err(FrameError::Decode(_))));
        let mut cut = gradient(32, 32).encode_jpeg(80).unwrap();
        cut.truncate(20);
        assert!(Frame::decode_jpeg(&cut).is_err(), "truncated header/data");
    }

    #[test]
    fn decode_rejects_oversized_pictures_before_decoding() {
        let (w, h) = (MAX_DIMENSION + 4, 8);
        let mut bytes = Vec::new();
        JpegEncoder::new_with_quality(&mut bytes, 50).encode(&vec![0u8; (w * h * 3) as usize], w, h, ExtendedColorType::Rgb8).unwrap();
        assert_eq!(Frame::decode_jpeg(&bytes), Err(FrameError::BadSize(w, h)));
    }
}
