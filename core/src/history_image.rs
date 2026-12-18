//! Pictures inside the chat history pages: lossy WebP at 1% quality, as a `data:` URI so the page stays
//! one standalone file. Only the pixels are re-encoded, so colour profiles (ICC), EXIF and other metadata
//! of the original are not carried over. Previews of files go through the same conversion.

use std::io::Cursor;

use base64::{engine::general_purpose::STANDARD, Engine};
use image::{imageops::FilterType, ImageReader, Limits};

/// WebP quality in percent.
pub const QUALITY: f32 = 1.0;
/// Longer side of a picture in the history, in pixels, in any direction (bigger ones are scaled down in
/// proportion, never up).
pub const MAX_SIDE: u32 = 100;

const MAX_INPUT_SIDE: u32 = 20_000;
const MAX_INPUT_ALLOC: u64 = 512 * 1024 * 1024;
const PREFIX: &str = "data:image/webp;base64,";

/// The size of a `w` x `h` picture scaled so that the longer side is at most `max`, in proportion, at
/// least 1 pixel each.
fn fit_to(w: u32, h: u32, max: u32) -> (u32, u32) {
    let longer = w.max(h);
    if longer <= max {
        return (w.max(1), h.max(1));
    }
    let scale = |side: u32| ((side as u64 * max as u64 + longer as u64 / 2) / longer as u64).max(1) as u32;
    (scale(w), scale(h))
}

/// The picture in `bytes` (PNG, JPEG or WebP, any colour profile) as WebP at `QUALITY`, at most
/// `MAX_SIDE` on the longer side. `None` when it cannot be decoded. A preview goes through here too.
pub fn from_picture(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_INPUT_SIDE);
    limits.max_image_height = Some(MAX_INPUT_SIDE);
    limits.max_alloc = Some(MAX_INPUT_ALLOC);
    reader.limits(limits);
    let img = reader.decode().ok()?;
    let (w, h) = fit_to(img.width(), img.height(), MAX_SIDE);
    let rgba = if (w, h) == (img.width(), img.height()) { img.to_rgba8() } else { img.resize_exact(w, h, FilterType::Lanczos3).to_rgba8() };
    Some(webp::Encoder::from_rgba(rgba.as_raw(), w, h).encode(QUALITY).to_vec())
}

/// `data:image/webp;base64,...` for an `<img src>` in a history page.
pub fn data_uri(webp: &[u8]) -> String {
    format!("{PREFIX}{}", STANDARD.encode(webp))
}

/// The WebP bytes of a `data_uri`; `None` for anything else.
pub fn from_data_uri(uri: &str) -> Option<Vec<u8>> {
    STANDARD.decode(uri.trim().strip_prefix(PREFIX)?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{DynamicImage, ImageFormat};

    fn gradient(w: u32, h: u32) -> DynamicImage {
        DynamicImage::ImageRgb8(image::ImageBuffer::from_fn(w, h, |x, y| image::Rgb([(x * 255 / w) as u8, (y * 255 / h) as u8, 90])))
    }

    fn encoded(img: &DynamicImage, format: ImageFormat) -> Vec<u8> {
        let mut out = Vec::new();
        img.write_to(&mut Cursor::new(&mut out), format).unwrap();
        out
    }

    fn size_of(webp: &[u8]) -> (u32, u32) {
        let img = image::load_from_memory_with_format(webp, ImageFormat::WebP).unwrap();
        (img.width(), img.height())
    }

    #[test]
    fn pictures_keep_their_size_up_to_the_limit() {
        let png = encoded(&gradient(100, 60), ImageFormat::Png);
        assert_eq!(size_of(&from_picture(&png).unwrap()), (100, 60));
        let jpeg = encoded(&gradient(64, 48), ImageFormat::Jpeg);
        assert_eq!(size_of(&from_picture(&jpeg).unwrap()), (64, 48));
    }

    #[test]
    fn big_pictures_are_scaled_down_in_proportion() {
        let png = encoded(&gradient(3200, 800), ImageFormat::Png);
        assert_eq!(size_of(&from_picture(&png).unwrap()), (100, 25));
        assert_eq!(fit_to(1000, 3000, MAX_SIDE), (33, 100));
        assert_eq!(fit_to(100_000, 10, MAX_SIDE), (100, 1), "never below one pixel");
        assert_eq!(fit_to(0, 0, MAX_SIDE), (1, 1));
    }

    #[test]
    fn quality_one_is_much_smaller_than_normal_quality() {
        let img = gradient(300, 200);
        let rgba = img.to_rgba8();
        let normal = webp::Encoder::from_rgba(rgba.as_raw(), 300, 200).encode(50.0).len();
        let ours = from_picture(&encoded(&img, ImageFormat::Png)).unwrap().len();
        assert!(ours < normal, "{ours} >= {normal}");
    }

    #[test]
    fn a_preview_goes_through_the_same_conversion() {
        let preview = crate::preview::image_preview(&encoded(&gradient(400, 200), ImageFormat::Png)).unwrap();
        let again = from_picture(&preview).unwrap();
        assert_eq!(size_of(&again), (100, 50));
        assert!(again.len() <= preview.len());
    }

    #[test]
    fn no_picture_from_something_else() {
        assert_eq!(from_picture(b"not a picture"), None);
        assert_eq!(from_picture(&[]), None);
    }

    #[test]
    fn data_uris_round_trip() {
        let webp = from_picture(&encoded(&gradient(20, 20), ImageFormat::Png)).unwrap();
        let uri = data_uri(&webp);
        assert!(uri.starts_with("data:image/webp;base64,"));
        assert_eq!(from_data_uri(&uri), Some(webp));
        assert_eq!(from_data_uri("data:image/png;base64,AAAA"), None);
        assert_eq!(from_data_uri("data:image/webp;base64,***"), None);
        assert_eq!(from_data_uri(""), None);
    }
}
