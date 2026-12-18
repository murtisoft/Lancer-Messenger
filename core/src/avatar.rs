//! Avatar pictures: 64x64 lossless WebP with a rounded-square alpha mask baked into the pixels (so
//! they look right even where the renderer cannot clip to rounded corners), no ICC profile or metadata.
//! `process` makes one from any picture the user picks (PNG, JPEG, WebP): centre-cropped to a square,
//! scaled, masked. `accept_received` checks what a peer sent: decoded with size limits, a 64x64 WebP
//! is used as it is, anything else is converted like `process` (None for what cannot be decoded).

use std::io::Cursor;

use anyhow::{anyhow, Result};
use image::{codecs::webp::WebPEncoder, imageops::FilterType, DynamicImage, ExtendedColorType, ImageFormat, ImageReader, Limits, RgbaImage};

/// Side of a stored avatar in pixels.
pub const SIZE: u32 = 64;
/// Corner radius as a fraction of the side.
const RADIUS: f32 = 0.2;
/// Largest picture that is decoded at all (a bigger header is refused before any pixels are made):
/// generous for a photo the user picks, tight for what a peer sends.
const MAX_SIDE: u32 = 8192;
const MAX_ALLOC: u64 = 256 * 1024 * 1024;
const MAX_RECEIVED_SIDE: u32 = 1024;
const MAX_RECEIVED_ALLOC: u64 = 32 * 1024 * 1024;
/// A received 64x64 WebP bigger than this is converted anyway (it may carry metadata).
const MAX_AS_IS: usize = 32 * 1024;

/// Coverage (0.0..=1.0) of pixel (x, y) by the rounded square; antialiased along the corner arcs.
pub fn coverage(x: u32, y: u32, size: u32) -> f32 {
    let s = size as f32;
    let r = s * RADIUS;
    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
    // Distance into the corner square, measured from the arc's centre.
    let cx = if px < r { r } else if px > s - r { s - r } else { return 1.0 };
    let cy = if py < r { r } else if py > s - r { s - r } else { return 1.0 };
    let d = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt();
    (r - d + 0.5).clamp(0.0, 1.0)
}

fn round_corners(mut img: RgbaImage) -> RgbaImage {
    let size = img.width();
    for (x, y, p) in img.enumerate_pixels_mut() {
        p.0[3] = (p.0[3] as f32 * coverage(x, y, size)).round() as u8;
    }
    img
}

/// Decode with size limits; also says which format the bytes were.
fn decode_limited(bytes: &[u8], max_side: u32, max_alloc: u64) -> Result<(DynamicImage, ImageFormat)> {
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let format = reader.format().ok_or_else(|| anyhow!("unknown image format"))?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(max_side);
    limits.max_image_height = Some(max_side);
    limits.max_alloc = Some(max_alloc);
    reader.limits(limits);
    Ok((reader.decode()?, format))
}

/// Centre-crop to a square, scale to `SIZE`, round the corners, encode as lossless WebP.
fn convert(img: &DynamicImage) -> Result<Vec<u8>> {
    let (w, h) = (img.width(), img.height());
    let side = w.min(h);
    let square = img.crop_imm((w - side) / 2, (h - side) / 2, side, side).resize_exact(SIZE, SIZE, FilterType::Lanczos3).to_rgba8();
    let rounded = round_corners(square);
    let mut out = Vec::new();
    WebPEncoder::new_lossless(&mut out).encode(rounded.as_raw(), SIZE, SIZE, ExtendedColorType::Rgba8)?;
    Ok(out)
}

/// The avatar we store and send, made from the bytes of a picture file the user chose.
pub fn process(bytes: &[u8]) -> Result<Vec<u8>> {
    convert(&decode_limited(bytes, MAX_SIDE, MAX_ALLOC)?.0)
}

/// What to keep of an avatar a peer sent: a 64x64 WebP (not bigger than 32 KiB) as it is, any other
/// picture converted; `None` when it cannot be decoded within the (tighter) limits for received pictures.
pub fn accept_received(bytes: &[u8]) -> Option<Vec<u8>> {
    let (img, format) = decode_limited(bytes, MAX_RECEIVED_SIDE, MAX_RECEIVED_ALLOC).ok()?;
    if format == ImageFormat::WebP && (img.width(), img.height()) == (SIZE, SIZE) && bytes.len() <= MAX_AS_IS {
        return Some(bytes.to_vec());
    }
    convert(&img).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    fn png(w: u32, h: u32, left: Rgba<u8>, right: Rgba<u8>) -> Vec<u8> {
        let img = RgbaImage::from_fn(w, h, |x, _| if x < w / 2 { left } else { right });
        let mut out = Vec::new();
        img.write_to(&mut Cursor::new(&mut out), ImageFormat::Png).unwrap();
        out
    }

    fn decoded(bytes: &[u8]) -> RgbaImage {
        image::load_from_memory(bytes).unwrap().to_rgba8()
    }

    #[test]
    fn output_is_a_64_square_webp_with_transparent_corners() {
        let red = Rgba([255, 0, 0, 255]);
        let out = process(&png(300, 100, red, red)).unwrap();
        assert_eq!(image::guess_format(&out).unwrap(), ImageFormat::WebP);
        let img = decoded(&out);
        assert_eq!((img.width(), img.height()), (SIZE, SIZE));
        for (x, y) in [(0, 0), (SIZE - 1, 0), (0, SIZE - 1), (SIZE - 1, SIZE - 1)] {
            assert_eq!(img.get_pixel(x, y).0[3], 0, "corner {x},{y}");
        }
        assert_eq!(img.get_pixel(32, 0).0[3], 255, "the middle of an edge is not rounded");
        assert_eq!(img.get_pixel(32, 32).0, [255, 0, 0, 255]);
    }

    #[test]
    fn radius_is_a_fifth_of_the_side() {
        // Arc radius 12.8 px, centred at (12.8, 12.8): the 45-degree point of the arc is about (3.75, 3.75).
        assert_eq!(coverage(1, 1, SIZE), 0.0, "outside the arc");
        assert_eq!(coverage(6, 6, SIZE), 1.0, "inside the arc");
        let on_arc = coverage(3, 3, SIZE);
        assert!(on_arc > 0.0 && on_arc < 1.0, "antialiased edge, got {on_arc}");
        assert_eq!(coverage(32, 2, SIZE), 1.0, "a straight edge is untouched");
    }

    #[test]
    fn crop_is_centred() {
        // 200x100: left half blue, right half red; the centred 100x100 crop is half and half.
        let img = decoded(&process(&png(200, 100, Rgba([0, 0, 255, 255]), Rgba([255, 0, 0, 255]))).unwrap());
        assert_eq!(img.get_pixel(10, 32).0, [0, 0, 255, 255]);
        assert_eq!(img.get_pixel(54, 32).0, [255, 0, 0, 255]);
    }

    #[test]
    fn the_file_has_no_icc_profile_or_metadata() {
        let out = process(&png(100, 100, Rgba([1, 2, 3, 255]), Rgba([1, 2, 3, 255]))).unwrap();
        let mut names = Vec::new();
        let mut i = 12;
        while i + 8 <= out.len() {
            names.push(String::from_utf8_lossy(&out[i..i + 4]).into_owned());
            let n = u32::from_le_bytes([out[i + 4], out[i + 5], out[i + 6], out[i + 7]]) as usize;
            i += 8 + n + (n & 1);
        }
        for bad in ["ICCP", "EXIF", "XMP "] {
            assert!(!names.iter().any(|n| n == bad), "{bad} in {names:?}");
        }
        assert!(names.iter().any(|n| n.starts_with("VP8")), "{names:?}");
    }

    #[test]
    fn garbage_is_an_error() {
        assert!(process(&[0, 1, 2, 3]).is_err());
        assert!(process(&[]).is_err());
    }

    #[test]
    fn a_received_64_webp_is_used_as_it_is() {
        let ours = process(&png(90, 90, Rgba([9, 9, 9, 255]), Rgba([9, 9, 9, 255]))).unwrap();
        assert_eq!(accept_received(&ours).as_deref(), Some(&ours[..]));
    }

    #[test]
    fn any_other_received_picture_is_converted() {
        let big = png(128, 128, Rgba([0, 0, 255, 255]), Rgba([0, 0, 255, 255]));
        let out = accept_received(&big).expect("converted");
        assert_eq!(image::guess_format(&out).unwrap(), ImageFormat::WebP);
        assert_eq!(decoded(&out).dimensions(), (SIZE, SIZE));
        let small_png = png(SIZE, SIZE, Rgba([5, 5, 5, 255]), Rgba([5, 5, 5, 255]));
        let out = accept_received(&small_png).expect("a 64x64 PNG is not WebP: converted");
        assert_eq!(image::guess_format(&out).unwrap(), ImageFormat::WebP);
    }

    #[test]
    fn received_garbage_and_oversized_pictures_are_refused() {
        assert_eq!(accept_received(&[1, 2, 3]), None);
        assert_eq!(accept_received(&[]), None);
        let wide = RgbaImage::from_pixel(MAX_RECEIVED_SIDE + 1, 1, Rgba([0, 0, 0, 255]));
        let mut out = Vec::new();
        wide.write_to(&mut Cursor::new(&mut out), ImageFormat::Png).unwrap();
        assert_eq!(accept_received(&out), None, "wider than the limit for received pictures");
        assert!(process(&out).is_ok(), "the user's own pick may be bigger");
    }

    fn encode(img: &RgbaImage, format: ImageFormat) -> Vec<u8> {
        let mut out = Vec::new();
        DynamicImage::ImageRgba8(img.clone()).write_to(&mut Cursor::new(&mut out), format).unwrap();
        out
    }

    #[test]
    fn a_tall_picture_is_cropped_around_its_middle() {
        // 100x300: top half red, bottom half blue; the centred 100x100 crop is red above, blue below.
        let img = RgbaImage::from_fn(100, 300, |_, y| if y < 150 { Rgba([255, 0, 0, 255]) } else { Rgba([0, 0, 255, 255]) });
        let out = decoded(&process(&encode(&img, ImageFormat::Png)).unwrap());
        assert_eq!(out.get_pixel(32, 10).0, [255, 0, 0, 255]);
        assert_eq!(out.get_pixel(32, 54).0, [0, 0, 255, 255]);
    }

    #[test]
    fn the_inner_square_is_opaque_and_the_corners_are_not() {
        let out = decoded(&process(&png(80, 80, Rgba([10, 20, 30, 255]), Rgba([10, 20, 30, 255]))).unwrap());
        for y in 8..SIZE - 8 {
            for x in 8..SIZE - 8 {
                assert_eq!(out.get_pixel(x, y).0[3], 255, "{x},{y}");
            }
        }
        for (x, y) in [(1, 1), (2, 2), (SIZE - 2, 1), (1, SIZE - 2), (SIZE - 3, SIZE - 3)] {
            assert!(out.get_pixel(x, y).0[3] < 255, "{x},{y}");
        }
    }

    #[test]
    fn jpeg_input_works_and_keeps_its_colour() {
        let img = RgbaImage::from_pixel(90, 70, Rgba([200, 40, 40, 255]));
        let rgb = DynamicImage::ImageRgba8(img).to_rgb8();
        let mut jpeg = Vec::new();
        DynamicImage::ImageRgb8(rgb).write_to(&mut Cursor::new(&mut jpeg), ImageFormat::Jpeg).unwrap();
        let out = decoded(&process(&jpeg).unwrap());
        let c = out.get_pixel(32, 32).0;
        assert!((c[0] as i32 - 200).abs() < 12 && (c[1] as i32 - 40).abs() < 12 && (c[2] as i32 - 40).abs() < 12 && c[3] == 255, "{c:?}");
    }

    #[test]
    fn webp_input_is_accepted_and_processing_twice_changes_nothing_visible() {
        let once = process(&png(100, 100, Rgba([0, 200, 0, 255]), Rgba([0, 200, 0, 255]))).unwrap();
        let twice = process(&once).unwrap();
        let (a, b) = (decoded(&once), decoded(&twice));
        assert_eq!(a.get_pixel(32, 32), b.get_pixel(32, 32));
        assert_eq!(b.get_pixel(0, 0).0[3], 0);
        assert_eq!(b.get_pixel(32, 0).0[3], 255);
    }

    #[test]
    fn transparency_of_the_picture_is_kept() {
        let out = decoded(&process(&png(80, 80, Rgba([255, 255, 255, 128]), Rgba([255, 255, 255, 128]))).unwrap());
        let a = out.get_pixel(32, 32).0[3];
        assert!((127..=129).contains(&a), "alpha {a}");
    }

    #[test]
    fn tiny_pictures_work() {
        let one = RgbaImage::from_pixel(1, 1, Rgba([7, 8, 9, 255]));
        let out = decoded(&process(&encode(&one, ImageFormat::Png)).unwrap());
        assert_eq!(out.get_pixel(32, 32).0, [7, 8, 9, 255]);
    }

    #[test]
    fn webp_is_lossless_for_what_we_store() {
        // a gradient with some transparency: encode, decode, compare every pixel that is visible
        let img = RgbaImage::from_fn(SIZE, SIZE, |x, y| Rgba([(x * 4) as u8, (y * 4) as u8, ((x + y) * 2) as u8, if (x + y) % 5 == 0 { 0 } else { 255 - (x as u8) }]));
        let mut bytes = Vec::new();
        WebPEncoder::new_lossless(&mut bytes).encode(img.as_raw(), SIZE, SIZE, ExtendedColorType::Rgba8).unwrap();
        let back = decoded(&bytes);
        for (x, y, p) in img.enumerate_pixels() {
            let q = back.get_pixel(x, y);
            assert_eq!(p.0[3], q.0[3], "alpha {x},{y}");
            if p.0[3] > 0 {
                assert_eq!(p.0, q.0, "{x},{y}");
            }
        }
    }

    #[test]
    fn a_received_picture_survives_a_round_trip_through_accept() {
        let ours = process(&png(100, 100, Rgba([50, 60, 70, 255]), Rgba([50, 60, 70, 255]))).unwrap();
        let kept = accept_received(&ours).unwrap();
        assert_eq!(decoded(&kept), decoded(&ours));
    }
}
