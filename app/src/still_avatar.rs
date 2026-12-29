//! The picture in the middle of the `Still image` video source: our avatar, or, without one, the
//! same rounded square the UI shows (tint colour with the initial in white). The initial is drawn
//! with `fontdue` from a system sans-serif bold font (found with `fontdb`, loaded once); an initial
//! the font has no glyph for (an emoji) leaves the plain coloured square.

use std::sync::OnceLock;

use fontdb::{Database, Family, Query, Weight};
use lancer_core::{
    avatar::coverage,
    model::Profile,
    video::{
        frame::Frame,
        still::{still_frame, StillAvatar},
    },
};

use crate::view_data::{initial_for, tint_for};

/// Side of the generated initial avatar (the still picture shows it at 256 px).
const SIDE: u32 = 256;
/// Letter height as a fraction of the side (as the UI `Avatar`).
const LETTER: f32 = 0.45;

/// What the still picture shows for us.
#[derive(PartialEq)]
pub struct Look {
    avatar: Option<Vec<u8>>,
    initial: String,
    tint: [u8; 3],
}

impl Look {
    pub fn of(me: &Profile) -> Look {
        let tint = tint_for(&me.id.0);
        Look { avatar: me.avatar.clone(), initial: initial_for(me.shown_name()), tint: [tint.red(), tint.green(), tint.blue()] }
    }

    /// The 720p frame: the avatar if it decodes, else the initial avatar.
    pub fn frame(&self) -> Frame {
        let decoded = self.avatar.as_deref().and_then(|b| image::load_from_memory(b).ok()).map(|i| i.to_rgba8());
        let (width, height, rgba) = match decoded {
            Some(img) => (img.width(), img.height(), img.into_raw()),
            None => (SIDE, SIDE, initial_rgba(&self.initial, self.tint)),
        };
        still_frame(Some(StillAvatar { width, height, rgba: &rgba }))
    }
}

/// Rounded square of `tint` (corners transparent) with `initial` centred in white. RGBA, `SIDE` x `SIDE`.
pub fn initial_rgba(initial: &str, tint: [u8; 3]) -> Vec<u8> {
    let s = SIDE as usize;
    let mut px = vec![0u8; s * s * 4];
    for y in 0..s {
        for x in 0..s {
            let i = (y * s + x) * 4;
            px[i..i + 3].copy_from_slice(&tint);
            px[i + 3] = (coverage(x as u32, y as u32, SIDE) * 255.0).round() as u8;
        }
    }
    if let Some((w, h, coverage_map)) = glyph(initial) {
        let (x0, y0) = ((s - w) / 2, (s - h) / 2);
        for gy in 0..h {
            for gx in 0..w {
                let c = coverage_map[gy * w + gx] as f32 / 255.0;
                let i = ((y0 + gy) * s + x0 + gx) * 4;
                for k in 0..3 {
                    px[i + k] = (px[i + k] as f32 * (1.0 - c) + 255.0 * c).round() as u8;
                }
            }
        }
    }
    px
}

/// Width, height and coverage bytes of the first character of `initial`; `None` without a font or glyph.
fn glyph(initial: &str) -> Option<(usize, usize, Vec<u8>)> {
    let ch = initial.chars().next()?;
    let font = font()?;
    if font.lookup_glyph_index(ch) == 0 {
        return None;
    }
    let (m, bitmap) = font.rasterize(ch, SIDE as f32 * LETTER);
    (m.width > 0 && m.height > 0 && m.width <= SIDE as usize && m.height <= SIDE as usize).then_some((m.width, m.height, bitmap))
}

/// A bold sans-serif system font, loaded on first use (scanning the system fonts takes a moment).
fn font() -> Option<&'static fontdue::Font> {
    static FONT: OnceLock<Option<fontdue::Font>> = OnceLock::new();
    FONT.get_or_init(|| {
        let mut db = Database::new();
        db.load_system_fonts();
        let query = Query {
            families: &[Family::Name("Segoe UI"), Family::Name("Arial"), Family::Name("DejaVu Sans"), Family::SansSerif],
            weight: Weight::BOLD,
            ..Query::default()
        };
        let id = db.query(&query)?;
        db.with_face_data(id, |data, index| fontdue::Font::from_bytes(data, fontdue::FontSettings { collection_index: index, ..Default::default() }).ok())
            .flatten()
    })
    .as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn look(avatar: Option<Vec<u8>>, initial: &str) -> Look {
        Look { avatar, initial: initial.into(), tint: [10, 20, 30] }
    }

    fn png(w: u32, h: u32, px: [u8; 4]) -> Vec<u8> {
        let mut out = Vec::new();
        image::RgbaImage::from_pixel(w, h, image::Rgba(px)).write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
        out
    }

    #[test]
    fn the_initial_avatar_is_a_rounded_tint_square() {
        for initial in ["A", "😀", ""] {
            let px = initial_rgba(initial, [10, 20, 30]);
            assert_eq!(px.len(), (SIDE * SIDE * 4) as usize, "{initial:?}");
            let at = |x: u32, y: u32| &px[((y * SIDE + x) * 4) as usize..][..4];
            assert_eq!(at(0, 0)[3], 0, "corner is transparent {initial:?}");
            assert_eq!(at(20, SIDE / 2), &[10, 20, 30, 255], "left of the letter: the tint {initial:?}");
            assert_eq!(at(SIDE / 2, 2)[3], 255, "straight edge");
        }
    }

    #[test]
    fn the_frame_shows_a_decodable_avatar_in_the_middle_on_black() {
        let f = look(Some(png(4, 4, [200, 10, 20, 255])), "A").frame();
        assert_eq!((f.width(), f.height()), (1280, 720));
        assert_eq!(f.pixel(640, 360), Some([200, 10, 20]));
        assert_eq!(f.pixel(10, 10), Some([0, 0, 0]));
    }

    #[test]
    fn an_avatar_that_does_not_decode_falls_back_to_the_initial_avatar() {
        let f = look(Some(vec![1, 2, 3]), "A").frame();
        let x0 = (1280 - 256) / 2;
        assert_eq!(f.pixel(x0 + 20, 360), Some([10, 20, 30]), "tint, left of the letter");
        assert_eq!(f.pixel(x0, 360 - 128), Some([0, 0, 0]), "rounded corner of the avatar is black");
        let none = look(None, "A").frame();
        assert_eq!(none.pixel(x0 + 20, 360), Some([10, 20, 30]));
    }
}

