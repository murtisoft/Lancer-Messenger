//! Pixel effects for the toggle icons: a light blue tint while on, faded grey with a red slash while off,
//! faded grey while disabled.
//! Pure functions on straight-alpha RGBA images; no I/O.

use image::{Rgba, RgbaImage};

/// The theme accent (`Theme.accent`), the colour the "on" tint leans towards.
const ACCENT: [u8; 3] = [0x58, 0x65, 0xf2];
const SLASH_RED: [u8; 3] = [0xed, 0x42, 0x45];

/// Tint the colours towards the accent's hue by `amount` (0 = unchanged, 1 = the full shift) without
/// changing how bright they are: every pixel moves by the accent's offset from the grey of its own
/// luma, an offset with zero luma, so the icon gets bluer but not darker. Alpha stays as it is.
pub fn lightly_blue(img: &mut RgbaImage, amount: f32) {
    let amount = amount.clamp(0.0, 1.0);
    let luma = 0.299 * ACCENT[0] as f32 + 0.587 * ACCENT[1] as f32 + 0.114 * ACCENT[2] as f32;
    let shift = [ACCENT[0] as f32 - luma, ACCENT[1] as f32 - luma, ACCENT[2] as f32 - luma];
    for p in img.pixels_mut() {
        for c in 0..3 {
            p.0[c] = (p.0[c] as f32 + shift[c] * amount).round().clamp(0.0, 255.0) as u8;
        }
    }
}

/// Convert to greyscale and fade it to `opacity` (1 = fully opaque), for disabled buttons.
pub fn greyscale_faded(img: &mut RgbaImage, opacity: f32) {
    let opacity = opacity.clamp(0.0, 1.0);
    for p in img.pixels_mut() {
        let [r, g, b, a] = p.0;
        let y = (0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32).round() as u8;
        *p = Rgba([y, y, y, (a as f32 * opacity).round() as u8]);
    }
}

/// Convert to greyscale and fade it to `opacity`, then draw a fully red slash from the top left to the
/// bottom right corner.
pub fn grey_with_red_slash(img: &mut RgbaImage, opacity: f32) {
    greyscale_faded(img, opacity);
    draw_slash(img);
}

/// Anti-aliased line, about a tenth of the icon wide, inset a little from the corners.
fn draw_slash(img: &mut RgbaImage) {
    let (w, h) = (img.width() as f32, img.height() as f32);
    if w < 2.0 || h < 2.0 {
        return;
    }
    let inset = 0.08 * w.min(h);
    let (ax, ay, bx, by) = (inset, inset, w - inset, h - inset);
    let half = (0.1 * w.min(h)).max(2.0) / 2.0;
    let (dx, dy) = (bx - ax, by - ay);
    let len2 = dx * dx + dy * dy;
    for (x, y, p) in img.enumerate_pixels_mut() {
        let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
        let t = (((px - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0);
        let dist = ((px - (ax + t * dx)).powi(2) + (py - (ay + t * dy)).powi(2)).sqrt();
        let cover = (half + 0.5 - dist).clamp(0.0, 1.0);
        if cover > 0.0 {
            over_straight(p, SLASH_RED, cover);
        }
    }
}

/// Draw `rgb` with coverage `cover` over a straight-alpha pixel.
fn over_straight(p: &mut Rgba<u8>, rgb: [u8; 3], cover: f32) {
    let below = p.0[3] as f32 / 255.0;
    let out = cover + below * (1.0 - cover);
    for c in 0..3 {
        let v = (rgb[c] as f32 * cover + p.0[c] as f32 * below * (1.0 - cover)) / out;
        p.0[c] = v.round().clamp(0.0, 255.0) as u8;
    }
    p.0[3] = (out * 255.0).round() as u8;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid_square(n: u32) -> RgbaImage {
        RgbaImage::from_pixel(n, n, Rgba([200, 100, 50, 255]))
    }

    #[test]
    fn blue_tint_keeps_alpha_and_moves_towards_accent() {
        let mut img = RgbaImage::from_pixel(2, 2, Rgba([200, 100, 50, 128]));
        lightly_blue(&mut img, 0.35);
        let p = img.get_pixel(0, 0);
        assert_eq!(p.0[3], 128);
        assert!(p.0[0] < 200 && p.0[2] > 50);
    }

    #[test]
    fn blue_tint_keeps_the_brightness() {
        let luma = |p: &Rgba<u8>| 0.299 * p.0[0] as f32 + 0.587 * p.0[1] as f32 + 0.114 * p.0[2] as f32;
        let mut img = solid_square(1);
        let before = luma(img.get_pixel(0, 0));
        lightly_blue(&mut img, 0.35);
        assert!((luma(img.get_pixel(0, 0)) - before).abs() < 1.5);
    }

    #[test]
    fn slash_is_red_on_the_diagonal_and_grey_elsewhere() {
        let mut img = solid_square(32);
        grey_with_red_slash(&mut img, 0.8);
        let on = img.get_pixel(16, 16);
        assert!(on.0[0] > 200 && on.0[1] < 100, "centre is red: {on:?}");
        let off = img.get_pixel(28, 3); // far from the top-left to bottom-right diagonal
        assert!(off.0[0] == off.0[1] && off.0[1] == off.0[2], "corner stays grey: {off:?}");
    }

    #[test]
    fn disabled_icons_are_grey_and_half_transparent() {
        let mut img = solid_square(4);
        greyscale_faded(&mut img, 0.5);
        let p = img.get_pixel(1, 1);
        assert!(p.0[0] == p.0[1] && p.0[1] == p.0[2], "greyscale: {p:?}");
        assert_eq!(p.0[3], 128, "50% opacity");
    }

    #[test]
    fn tiny_images_do_not_panic() {
        let mut img = RgbaImage::new(1, 1);
        grey_with_red_slash(&mut img, 0.8);
        lightly_blue(&mut img, 0.35);
    }
}
