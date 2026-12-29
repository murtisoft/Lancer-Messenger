//! Tests of the avatar clean-up (`sanitize_avatar`).

use super::*;
use image::{ImageFormat, Rgba, RgbaImage};

fn profile(avatar: Option<Vec<u8>>) -> Profile {
    Profile { id: UserId("amy@t".into()), name: "amy".into(), avatar, status: Status::Online, role: None, display_name: String::new() }
}

fn png(side: u32) -> Vec<u8> {
    let mut out = Vec::new();
    RgbaImage::from_pixel(side, side, Rgba([1, 2, 3, 255])).write_to(&mut std::io::Cursor::new(&mut out), ImageFormat::Png).unwrap();
    out
}

#[test]
fn no_avatar_stays_none() {
    let mut p = profile(None);
    sanitize_avatar(&mut p);
    assert_eq!(p.avatar, None);
}

#[test]
fn a_big_png_becomes_a_64_webp_and_a_64_webp_is_kept() {
    let mut p = profile(Some(png(128)));
    sanitize_avatar(&mut p);
    let webp = p.avatar.clone().expect("converted");
    assert_eq!(image::guess_format(&webp).unwrap(), ImageFormat::WebP);
    assert_eq!(image::load_from_memory(&webp).unwrap().width(), 64);
    sanitize_avatar(&mut p);
    assert_eq!(p.avatar, Some(webp), "already a 64x64 WebP: unchanged");
}

#[test]
fn garbage_is_dropped() {
    let mut p = profile(Some(vec![0xde, 0xad, 0xbe, 0xef]));
    sanitize_avatar(&mut p);
    assert_eq!(p.avatar, None);
}
