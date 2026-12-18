//! Colour emoji drawn at runtime from the system emoji font (see Decisions in `DECISIONS.md`).

pub mod bridge;
pub mod catalog;
pub mod icons;
pub mod input;
pub mod layout;
pub mod line;
pub mod message;
pub mod multiline;
pub mod picker;
pub mod render;
pub mod segment;
pub mod tint;

/// A rendered bitmap as a Slint image (straight alpha).
pub fn to_slint(img: &image::RgbaImage) -> slint::Image {
    let buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(img.as_raw(), img.width(), img.height());
    slint::Image::from_rgba8(buffer)
}
