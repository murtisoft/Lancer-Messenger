//! One block of chat text as a bitmap plus its geometry (`TextLayout`, which answers point to byte
//! and selection rectangles). Results are cached by everything that changes the picture.

use std::collections::HashMap;
use std::rc::Rc;

use crate::emoji::layout::TextLayout;
pub use crate::emoji::line::LineParams;
pub use crate::emoji::multiline::Tint;
use crate::emoji::multiline::{render_tiles, TILE_H};
use crate::emoji::to_slint;

/// How a block is to look. `wrap` is the logical width at which lines break (`None`: never).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Style {
    pub params: LineParams,
    pub wrap: Option<f32>,
    pub bold: bool,
}

/// A horizontal slice of a block's picture; `top` and `height` are logical.
pub struct Tile {
    pub image: slint::Image,
    pub top: f32,
    pub height: f32,
}

pub struct Shaped {
    /// Top to bottom. The pictures are `scale` times larger than the logical sizes.
    pub tiles: Vec<Tile>,
    pub layout: TextLayout,
    pub width: f32,
    pub height: f32,
}

#[derive(PartialEq, Eq, Hash)]
struct Key {
    text: String,
    /// Font size, line factor, scale and wrap width, as bits.
    sizes: [u32; 4],
    color: [u8; 3],
    bold: bool,
    tints: Vec<Tint>,
}

impl Key {
    fn new(text: &str, s: &Style, tints: &[Tint]) -> Self {
        let p = &s.params;
        let sizes = [p.font_px, p.line_factor, p.scale, s.wrap.unwrap_or(-1.0)].map(f32::to_bits);
        Self { text: text.to_owned(), sizes, color: p.color, bold: s.bold, tints: tints.to_vec() }
    }
}

/// The cache. No size limit while in use: a limit below what the log shows would re-render on every
/// pass. Instead `sweep` after each full layout drops what that pass did not ask for.
#[derive(Default)]
pub struct Shaper {
    cache: HashMap<Key, (Rc<Shaped>, bool)>,
}

impl Shaper {
    /// `None` for unusable parameters.
    #[cfg(test)]
    pub fn shape(&mut self, text: &str, style: &Style) -> Option<Rc<Shaped>> {
        self.shape_tinted(text, style, &[])
    }

    /// `shape` with the byte ranges of `tints` drawn in their own colour (links inside a message).
    pub fn shape_tinted(&mut self, text: &str, style: &Style, tints: &[Tint]) -> Option<Rc<Shaped>> {
        let key = Key::new(text, style, tints);
        if let Some((shaped, used)) = self.cache.get_mut(&key) {
            *used = true;
            return Some(shaped.clone());
        }
        let (bitmaps, layout) = render_tiles(text, &style.params, style.wrap, style.bold, tints)?;
        let k = 1.0 / style.params.scale;
        let width = bitmaps.first()?.width() as f32 * k;
        let tiles: Vec<Tile> = bitmaps
            .iter()
            .enumerate()
            .map(|(i, b)| Tile { image: to_slint(b), top: (i as u32 * TILE_H) as f32 * k, height: b.height() as f32 * k })
            .collect();
        let height = tiles.iter().map(|t| t.height).sum();
        let shaped = Rc::new(Shaped { tiles, width, height, layout });
        self.cache.insert(key, (shaped.clone(), true));
        Some(shaped)
    }

    /// Forget the blocks not asked for since the last sweep.
    pub fn sweep(&mut self) {
        self.cache.retain(|_, (_, used)| std::mem::take(used));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emoji::render;

    fn style(wrap: Option<f32>) -> Style {
        Style { params: LineParams { font_px: 15.0, line_factor: 1.3, color: [255; 3], scale: 1.0 }, wrap, bold: false }
    }

    #[test]
    fn unusable_parameters_give_nothing() {
        let mut bad = style(None);
        bad.params.scale = 0.0;
        assert!(Shaper::default().shape("a", &bad).is_none());
    }

    #[test]
    fn the_cache_returns_the_same_block_until_it_goes_unused() {
        if !render::with(|r| r.has_font()) {
            return; // no fonts on this machine
        }
        let mut shaper = Shaper::default();
        let first = shaper.shape("hello", &style(None)).expect("shapes");
        assert!(Rc::ptr_eq(&first, &shaper.shape("hello", &style(None)).unwrap()));
        let bold = Style { bold: true, ..style(None) };
        assert!(!Rc::ptr_eq(&first, &shaper.shape("hello", &bold).unwrap()));
        shaper.sweep(); // both were asked for: kept
        assert!(Rc::ptr_eq(&first, &shaper.shape("hello", &style(None)).unwrap()));
        shaper.sweep();
        shaper.sweep(); // nothing asked for in between: dropped
        assert!(!Rc::ptr_eq(&first, &shaper.shape("hello", &style(None)).unwrap()));
    }

    #[test]
    fn wrapping_and_tall_text() {
        if !render::with(|r| r.has_font()) {
            return;
        }
        let mut shaper = Shaper::default();
        let text = "a fairly long line that has to wrap in a narrow box";
        let whole = shaper.shape(text, &style(None)).unwrap();
        let narrow = shaper.shape(text, &style(Some(80.0))).unwrap();
        assert!(narrow.height > whole.height);

        let tall = shaper.shape(&"x\n".repeat(200), &style(None)).unwrap();
        assert!(tall.tiles.len() > 1);
        assert_eq!(tall.tiles[1].top, TILE_H as f32);
        assert_eq!(tall.height, tall.tiles.iter().map(|t| t.height).sum::<f32>());
    }
}
