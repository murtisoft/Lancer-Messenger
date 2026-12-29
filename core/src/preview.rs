//! Small previews of pictures, sent along with a file request: the picture scaled so that its longer
//! side is at most `MAX_SIDE` pixels (width or height, aspect ratio kept, never enlarged), encoded as
//! lossy WebP at `QUALITY`. The WebP bytes travel as they are in the file request (the wire protocol
//! is binary).
//!
//! Only formats this build can decode get a preview: pictures (PNG, JPEG, WebP, BMP, GIF; a GIF shows its first frame) and videos (the first picture, no ffmpeg): H.264
//! in MP4/MOV or MKV/WebM (openh264) and VP8/VP9 in MKV/WebM (libvpx). Any other file gets
//! none.

use std::{io::Cursor, path::Path};

use image::{imageops::FilterType, DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};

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
        "png" | "jpg" | "jpeg" | "webp" | "bmp" | "gif" => Some(MediaKind::Image),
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

/// The preview (WebP bytes) of the picture in `bytes`, turned as its EXIF orientation says; `None` when it cannot be decoded or the result
/// is bigger than `MAX_BYTES`.
pub fn image_preview(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_INPUT_SIDE);
    limits.max_image_height = Some(MAX_INPUT_SIDE);
    limits.max_alloc = Some(MAX_INPUT_ALLOC);
    reader.limits(limits.clone());
    let mut decoder = reader.into_decoder().ok()?;
    // unlike `decode`, `into_decoder` does not count the pixel buffer against `max_alloc`
    limits.reserve(decoder.total_bytes()).ok()?;
    decoder.set_limits(limits).ok()?;
    let orientation = decoder.orientation().ok()?;
    let mut img = DynamicImage::from_decoder(decoder).ok()?;
    img.apply_orientation(orientation);
    encode_small(&img)
}

/// Scale to `fit` and encode as lossy WebP; `None` when the result is bigger than `MAX_BYTES`.
fn encode_small(img: &DynamicImage) -> Option<Vec<u8>> {
    let (w, h) = fit(img.width(), img.height());
    let small = img.resize_exact(w, h, FilterType::Lanczos3).to_rgba8();
    let webp = webp::Encoder::from_rgba(small.as_raw(), w, h).encode(QUALITY);
    (webp.len() <= MAX_BYTES).then(|| webp.to_vec())
}

/// The preview of the first picture of the video file at `path`: MKV/WebM (VP8, VP9 or H.264) or MP4/MOV
/// (H.264), chosen by the file's extension. `None` for anything else.
pub fn video_preview(path: &Path) -> Option<Vec<u8>> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "mkv" | "webm" => mkv_preview(path),
        _ => mp4_preview(path),
    }
}

/// The preview of the first picture of the video file at `path`: H.264 in an MP4/MOV container, read
/// from the file without loading it whole. `None` for anything else (other codecs, other containers,
/// damaged files).
fn mp4_preview(path: &Path) -> Option<Vec<u8>> {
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

/// The first picture of an MKV/WebM file: a VP8 track is decoded with the call codec, an H.264 track
/// with openh264 (parameter sets from its `avcC` CodecPrivate). `None` for other codecs or damage.
fn mkv_preview(path: &Path) -> Option<Vec<u8>> {
    use matroska_demuxer::{Frame, MatroskaFile, TrackType};

    let file = std::fs::File::open(path).ok()?;
    let mut mkv = MatroskaFile::open(std::io::BufReader::new(file)).ok()?;
    let (track, codec, private) = {
        let t = mkv.tracks().iter().find(|t| t.track_type() == TrackType::Video)?;
        (t.track_number().get(), t.codec_id().to_string(), t.codec_private().map(<[u8]>::to_vec))
    };
    let mut frame = Frame::default();
    let mut budget = MAX_SAMPLES * 10; // frames of every track read at most (audio is mixed in)
    match codec.as_str() {
        "V_VP8" | "V_VP9" => {
            use crate::video::codec::Decoder;
            let mut decoder = if codec == "V_VP9" { Decoder::new_vp9() } else { Decoder::new() }.ok()?;
            for _ in 0..MAX_SAMPLES {
                next_track_frame(&mut mkv, &mut frame, track, &mut budget)?;
                match decoder.decode(&frame.data) {
                    Ok(Some(pic)) => {
                        let rgb = pic.to_frame().ok()?;
                        let img = image::RgbImage::from_raw(rgb.width(), rgb.height(), rgb.rgb().to_vec())?;
                        return encode_small(&DynamicImage::ImageRgb8(img));
                    }
                    Ok(None) => continue,
                    Err(_) => return None,
                }
            }
            None
        }
        "V_MPEG4/ISO/AVC" => {
            let sets = avcc_parameter_sets(&private?)?;
            let mut decoder = openh264::decoder::Decoder::new().ok()?;
            decoder.decode(&sets).ok()?; // no picture yet
            for _ in 0..MAX_SAMPLES {
                next_track_frame(&mut mkv, &mut frame, track, &mut budget)?;
                let mut annexb = Vec::with_capacity(frame.data.len() + 16);
                if !avcc_to_annexb(&frame.data, &mut annexb) {
                    return None;
                }
                match decoder.decode(&annexb) {
                    Ok(Some(yuv)) => return encode_small(&yuv_image(&yuv)?),
                    Ok(None) => continue,
                    Err(_) => return None,
                }
            }
            None
        }
        _ => None,
    }
}

/// Reads frames into `frame` until one of `track` comes; `None` at the end of the file or when the
/// `budget` of frames read is used up.
fn next_track_frame<R: std::io::Read + std::io::Seek>(
    mkv: &mut matroska_demuxer::MatroskaFile<R>,
    frame: &mut matroska_demuxer::Frame,
    track: u64,
    budget: &mut u32,
) -> Option<()> {
    while *budget > 0 {
        *budget -= 1;
        if !mkv.next_frame(frame).ok()? {
            return None;
        }
        if frame.track == track {
            return Some(());
        }
    }
    None
}

/// The parameter sets (SPS, PPS) of an `avcC` record behind start codes. `None` when the record is
/// damaged or its sample length size is not 4 (what `avcc_to_annexb` reads).
fn avcc_parameter_sets(avcc: &[u8]) -> Option<Vec<u8>> {
    if avcc.len() < 7 || avcc[0] != 1 || avcc[4] & 3 != 3 {
        return None;
    }
    let mut out = Vec::new();
    let mut at = 5;
    let mut counts = [(avcc[at] & 0x1f) as usize, 0];
    at += 1;
    for round in 0..2 {
        if round == 1 {
            counts[1] = *avcc.get(at)? as usize;
            at += 1;
        }
        for _ in 0..counts[round] {
            let len = u16::from_be_bytes([*avcc.get(at)?, *avcc.get(at + 1)?]) as usize;
            at += 2;
            out.extend_from_slice(&START_CODE);
            out.extend_from_slice(avcc.get(at..at + len)?);
            at += len;
        }
    }
    Some(out)
}

/// An openh264 picture as an RGB image.
fn yuv_image(yuv: &openh264::decoder::DecodedYUV<'_>) -> Option<DynamicImage> {
    use openh264::formats::YUVSource;
    let (w, h) = yuv.dimensions();
    let mut rgb = vec![0u8; w * h * 3];
    yuv.write_rgb8(&mut rgb);
    Some(DynamicImage::ImageRgb8(image::RgbImage::from_raw(w as u32, h as u32, rgb)?))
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
