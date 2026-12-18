//! Small previews of pictures, sent along with a file request: the picture scaled so that its longer
//! side is at most `MAX_SIDE` pixels (width or height, aspect ratio kept, never enlarged), encoded as
//! lossy WebP at `QUALITY`. The WebP bytes travel as they are in the file request (the wire protocol
//! is binary).
//!
//! Only formats this build can decode get a preview: pictures (PNG, JPEG, WebP) and videos with H.264
//! in an MP4/MOV container (the first picture, decoded with openh264; no ffmpeg). Any other file gets
//! none.

use std::{io::Cursor, path::Path};

use image::{imageops::FilterType, DynamicImage, ImageFormat, ImageReader, Limits};

/// The longest side of a preview, in pixels.
pub const MAX_SIDE: u32 = 100;
/// WebP quality, 0 to 100.
pub const QUALITY: f32 = 50.0;
/// A preview bigger than this is not sent, and not accepted from a peer.
pub const MAX_BYTES: usize = 8 * 1024;
/// Pictures bigger than this (either side) are not previewed.
const MAX_INPUT_SIDE: u32 = 20_000;
const MAX_INPUT_ALLOC: u64 = 512 * 1024 * 1024;
/// How many video samples are tried for a first picture (the decoder may need a few).
const MAX_SAMPLES: u32 = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Image,
    Video,
}

/// Image or video by the file name's extension, `None` for anything else.
pub fn media_kind(file_name: &str) -> Option<MediaKind> {
    let ext = file_name.rsplit_once('.')?.1.to_ascii_lowercase();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "webp" => Some(MediaKind::Image),
        "mp4" | "m4v" | "mov" | "mkv" | "webm" | "avi" | "wmv" => Some(MediaKind::Video),
        _ => None,
    }
}

/// The size of the preview of a `w` x `h` picture: the longer side `MAX_SIDE` (or less for a small
/// picture), the other one in proportion, at least 1.
pub fn fit(w: u32, h: u32) -> (u32, u32) {
    let longer = w.max(h);
    if longer <= MAX_SIDE {
        return (w.max(1), h.max(1));
    }
    let scale = |side: u32| ((side as u64 * MAX_SIDE as u64 + longer as u64 / 2) / longer as u64).max(1) as u32;
    (scale(w), scale(h))
}

/// The preview (WebP bytes) of the picture in `bytes`; `None` when it cannot be decoded or the result
/// is bigger than `MAX_BYTES`.
pub fn image_preview(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_INPUT_SIDE);
    limits.max_image_height = Some(MAX_INPUT_SIDE);
    limits.max_alloc = Some(MAX_INPUT_ALLOC);
    reader.limits(limits);
    let img = reader.decode().ok()?;
    encode_small(&img)
}

/// Scale to `fit` and encode as lossy WebP; `None` when the result is bigger than `MAX_BYTES`.
fn encode_small(img: &DynamicImage) -> Option<Vec<u8>> {
    let (w, h) = fit(img.width(), img.height());
    let small = img.resize_exact(w, h, FilterType::Lanczos3).to_rgba8();
    let webp = webp::Encoder::from_rgba(small.as_raw(), w, h).encode(QUALITY);
    (webp.len() <= MAX_BYTES).then(|| webp.to_vec())
}

/// The preview of the first picture of the video file at `path`: H.264 in an MP4/MOV container, read
/// from the file without loading it whole. `None` for anything else (other codecs, other containers,
/// damaged files).
pub fn video_preview(path: &Path) -> Option<Vec<u8>> {
    use mp4::{MediaType, Mp4Reader, TrackType};
    use openh264::{decoder::Decoder, formats::YUVSource};

    let file = std::fs::File::open(path).ok()?;
    let size = file.metadata().ok()?.len();
    let mut mp4 = Mp4Reader::read_header(std::io::BufReader::new(file), size).ok()?;
    // the video track, and its parameter sets (SPS, PPS) in the form the decoder wants
    let (track_id, samples, parameter_sets) = {
        let (id, track) = mp4
            .tracks()
            .iter()
            .find(|(_, t)| t.track_type().ok() == Some(TrackType::Video) && t.media_type().ok() == Some(MediaType::H264))?;
        let mut sets = Vec::new();
        for set in [track.sequence_parameter_set().ok()?, track.picture_parameter_set().ok()?] {
            sets.extend_from_slice(&START_CODE);
            sets.extend_from_slice(set);
        }
        (*id, track.sample_count(), sets)
    };
    let mut decoder = Decoder::new().ok()?;
    decoder.decode(&parameter_sets).ok()?; // no picture yet
    for sample_id in 1..=samples.min(MAX_SAMPLES) {
        let sample = mp4.read_sample(track_id, sample_id).ok()??;
        let mut annexb = Vec::with_capacity(sample.bytes.len() + 16);
        if !avcc_to_annexb(&sample.bytes, &mut annexb) {
            return None;
        }
        match decoder.decode(&annexb) {
            Ok(Some(yuv)) => {
                let (w, h) = yuv.dimensions();
                let mut rgb = vec![0u8; w * h * 3];
                yuv.write_rgb8(&mut rgb);
                let frame = image::RgbImage::from_raw(w as u32, h as u32, rgb)?;
                return encode_small(&DynamicImage::ImageRgb8(frame));
            }
            Ok(None) => continue, // the decoder wants more data first
            Err(_) => return None,
        }
    }
    None
}

const START_CODE: [u8; 4] = [0, 0, 0, 1];

/// An MP4 sample holds NAL units each with a 4-byte length in front; the decoder wants each behind a
/// start code (`00 00 00 01`). Appends the converted sample to `out`; `false` when the lengths do not
/// add up (a damaged sample, or a different length size).
pub fn avcc_to_annexb(sample: &[u8], out: &mut Vec<u8>) -> bool {
    let mut at = 0;
    while at + 4 <= sample.len() {
        let len = u32::from_be_bytes([sample[at], sample[at + 1], sample[at + 2], sample[at + 3]]) as usize;
        at += 4;
        if len == 0 || at + len > sample.len() {
            return false;
        }
        out.extend_from_slice(&START_CODE);
        out.extend_from_slice(&sample[at..at + len]);
        at += len;
    }
    at == sample.len()
}

/// Is `bytes` something we accept as a peer's preview: small, a WebP, decodable, at most `MAX_SIDE` in
/// either direction. (The peer is not trusted.)
pub fn is_valid(bytes: &[u8]) -> bool {
    if bytes.is_empty() || bytes.len() > MAX_BYTES {
        return false;
    }
    let Ok(mut reader) = ImageReader::new(Cursor::new(bytes)).with_guessed_format() else { return false };
    if reader.format() != Some(ImageFormat::WebP) {
        return false;
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(4 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let img = image::ImageBuffer::from_fn(w, h, |x, y| image::Rgb([(x * 255 / w) as u8, (y * 255 / h) as u8, 90]));
        let mut out = Vec::new();
        DynamicImage::ImageRgb8(img).write_to(&mut Cursor::new(&mut out), ImageFormat::Png).unwrap();
        out
    }

    fn size_of(webp: &[u8]) -> (u32, u32) {
        let img = image::load_from_memory_with_format(webp, ImageFormat::WebP).unwrap();
        (img.width(), img.height())
    }

    #[test]
    fn fit_keeps_the_aspect_and_the_longer_side_at_most_max() {
        assert_eq!(fit(400, 200), (100, 50));
        assert_eq!(fit(200, 400), (50, 100));
        assert_eq!(fit(300, 100), (100, 33));
        assert_eq!(fit(10_000, 10), (100, 1), "never below one pixel");
    }

    #[test]
    fn fit_does_not_enlarge_small_pictures() {
        assert_eq!(fit(60, 30), (60, 30));
        assert_eq!(fit(100, 100), (100, 100));
        assert_eq!(fit(0, 0), (1, 1));
    }

    #[test]
    fn a_big_picture_gets_a_small_valid_preview_with_the_same_aspect() {
        let webp = image_preview(&png(400, 200)).expect("preview");
        assert!(webp.len() <= MAX_BYTES, "{} bytes", webp.len());
        assert_eq!(size_of(&webp), (100, 50));
        assert!(is_valid(&webp));
    }

    #[test]
    fn a_tall_and_a_small_picture() {
        assert_eq!(size_of(&image_preview(&png(90, 360)).unwrap()), (25, 100));
        assert_eq!(size_of(&image_preview(&png(40, 30)).unwrap()), (40, 30));
    }

    #[test]
    fn no_preview_from_something_that_is_not_a_picture() {
        assert_eq!(image_preview(b"not a picture"), None);
        assert_eq!(image_preview(&[]), None);
    }

    #[test]
    fn a_peers_preview_is_checked() {
        assert!(!is_valid(&[]));
        assert!(!is_valid(b"garbage"));
        assert!(!is_valid(&png(50, 50)), "a PNG is not a WebP");
        let good = image_preview(&png(400, 200)).unwrap();
        let mut too_big = good.clone();
        too_big.resize(MAX_BYTES + 1, 0);
        assert!(!is_valid(&too_big));
        assert!(!is_valid(&good[..good.len() / 2]), "cut off");
        let huge = webp::Encoder::from_rgba(&vec![0u8; 200 * 200 * 4], 200, 200).encode(QUALITY);
        assert!(!is_valid(&huge), "wider than MAX_SIDE");
    }
}
