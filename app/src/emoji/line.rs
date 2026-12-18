//! One line of message-box text drawn to a bitmap (emoji from the system emoji font, 1.5x the text
//! size), plus the geometry the editor needs: caret x for a byte offset, byte offset for an x, the
//! x span of a selection, and the horizontal scroll that keeps the caret in view. The geometry is
//! pure (`LineLayout`); only `render_line` touches fonts. Left-to-right text only. All `LineLayout`
//! values are logical pixels; the bitmap is `scale` times larger (show it at its logical size).

use cosmic_text::{Buffer, Color, Metrics, Shaping};
use image::RgbaImage;
use unicode_segmentation::UnicodeSegmentation;

use super::message::{faces, spans};
use super::render;
use super::segment::segment;

/// Longest bitmap side in physical pixels; a longer line is cut off at the right.
const MAX_W: u32 = 8192;
const MAX_H: u32 = 512;
/// Room kept right of the caret when scrolling, and after the last glyph.
const CARET_ROOM: f32 = 2.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LineParams {
    pub font_px: f32,
    /// Line height as a multiple of the font size.
    pub line_factor: f32,
    pub color: [u8; 3],
    pub scale: f32,
}

/// Where each byte offset of the text sits horizontally.
#[derive(Debug, Clone, PartialEq)]
pub struct LineLayout {
    /// `(byte offset, x)`, strictly ascending in both; ends with `(text.len(), width)`.
    stops: Vec<(usize, f32)>,
    width: f32,
    height: f32,
}

impl LineLayout {
    pub fn new(stops: Vec<(usize, f32)>, width: f32, height: f32) -> Self {
        Self { stops, width, height }
    }

    pub fn width(&self) -> f32 {
        self.width
    }

    pub fn height(&self) -> f32 {
        self.height
    }

    /// X of the caret at `byte`; offsets inside a glyph are interpolated, offsets past the end sit
    /// at the end of the text.
    pub fn caret_x(&self, byte: usize) -> f32 {
        let (Some(first), Some(last)) = (self.stops.first(), self.stops.last()) else { return 0.0 };
        if byte <= first.0 {
            return first.1;
        }
        if byte >= last.0 {
            return last.1;
        }
        let i = self.stops.partition_point(|s| s.0 <= byte) - 1;
        let (a, b) = (self.stops[i], self.stops[i + 1]);
        a.1 + (b.1 - a.1) * (byte - a.0) as f32 / (b.0 - a.0) as f32
    }

    /// The grapheme boundary of `text` whose caret is nearest to `x` (a mouse hit).
    pub fn offset_at(&self, text: &str, x: f32) -> usize {
        text.grapheme_indices(true)
            .map(|(i, _)| i)
            .chain(std::iter::once(text.len()))
            .min_by(|&a, &b| {
                let (da, db) = ((self.caret_x(a) - x).abs(), (self.caret_x(b) - x).abs());
                da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
            })
            .unwrap_or(0)
    }

    /// `(x, width)` of the selection between two byte offsets, in either order.
    #[cfg(test)]
    pub fn selection_span(&self, a: usize, b: usize) -> (f32, f32) {
        let (xa, xb) = (self.caret_x(a), self.caret_x(b));
        (xa.min(xb), (xa - xb).abs())
    }
}

/// The new horizontal scroll (>= 0) of a `view_w` wide box showing `content_w` wide text, moved the
/// least that keeps the caret visible.
pub fn scroll_to_caret(scroll: f32, caret_x: f32, view_w: f32, content_w: f32) -> f32 {
    if view_w <= CARET_ROOM {
        return 0.0;
    }
    let mut s = scroll;
    if caret_x < s {
        s = caret_x;
    }
    if caret_x > s + view_w - CARET_ROOM {
        s = caret_x - view_w + CARET_ROOM;
    }
    s.clamp(0.0, (content_w + CARET_ROOM - view_w).max(0.0))
}

/// The text (one line, see `input::sanitize`) as a bitmap and its layout. `None` for unusable
/// parameters; empty text gives a 1x1 transparent bitmap. Without an emoji font the emoji runs
/// fall back to the plain font (empty boxes), so the caret geometry still works.
pub fn render_line(text: &str, p: &LineParams) -> Option<(RgbaImage, LineLayout)> {
    if p.font_px <= 0.0 || p.scale <= 0.0 {
        return None;
    }
    let size = p.font_px * p.scale;
    let base_h = size * p.line_factor.max(1.0);
    let k = 1.0 / p.scale;
    if text.is_empty() {
        return Some((RgbaImage::new(1, 1), LineLayout::new(Vec::new(), 0.0, base_h * k)));
    }
    render::with(|r| {
        let family = r.family;
        let (base, emoji) = faces(family, size, base_h);
        let spans = spans(&segment(text), &base, &emoji);

        let mut buf = Buffer::new(&mut r.fonts, Metrics::new(size, base_h));
        buf.set_size(&mut r.fonts, None, None);
        buf.set_rich_text(&mut r.fonts, spans, &base, Shaping::Advanced, None);
        buf.shape_until_scroll(&mut r.fonts, true);

        let (mut stops, mut width, mut height) = (Vec::<(usize, f32)>::new(), 0.0f32, base_h);
        for run in buf.layout_runs() {
            width = width.max(run.line_w);
            height = height.max(run.line_height);
            for g in run.glyphs {
                if stops.last().map_or(true, |s| g.start > s.0) {
                    stops.push((g.start, g.x));
                }
            }
        }
        if stops.first().map_or(true, |s| s.0 > 0) {
            stops.insert(0, (0, 0.0));
        }
        if stops.last().map_or(true, |s| text.len() > s.0) {
            stops.push((text.len(), width));
        }
        stops.iter_mut().for_each(|s| s.1 *= k);

        let (w, h) = ((width.ceil() as u32).clamp(1, MAX_W), (height.ceil() as u32).clamp(1, MAX_H));
        let mut img = RgbaImage::new(w, h);
        render::paint(r, &mut buf, Color::rgb(p.color[0], p.color[1], p.color[2]), &mut img);
        Some((img, LineLayout::new(stops, width * k, height * k)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "a" + one 4-byte emoji + "b": boundaries at bytes 0, 1, 5, 6.
    fn layout() -> LineLayout {
        LineLayout::new(vec![(0, 0.0), (1, 10.0), (5, 40.0), (6, 50.0)], 50.0, 20.0)
    }

    #[test]
    fn caret_x_is_exact_on_stops_interpolated_inside_and_clamped() {
        let l = layout();
        assert_eq!((l.caret_x(0), l.caret_x(1), l.caret_x(5), l.caret_x(6)), (0.0, 10.0, 40.0, 50.0));
        assert_eq!(l.caret_x(3), 25.0);
        assert_eq!(l.caret_x(100), 50.0);
        assert_eq!(LineLayout::new(Vec::new(), 0.0, 20.0).caret_x(3), 0.0);
    }

    #[test]
    fn a_click_picks_the_nearest_grapheme_boundary() {
        let (l, text) = (layout(), "a\u{1F600}b");
        assert_eq!(l.offset_at(text, -5.0), 0);
        assert_eq!(l.offset_at(text, 24.0), 1);
        assert_eq!(l.offset_at(text, 26.0), 5);
        assert_eq!(l.offset_at(text, 500.0), 6);
        assert_eq!(l.offset_at("", 10.0), 0);
    }

    #[test]
    fn the_selection_span_ignores_the_order() {
        let l = layout();
        assert_eq!(l.selection_span(1, 5), (10.0, 30.0));
        assert_eq!(l.selection_span(5, 1), (10.0, 30.0));
        assert_eq!(l.selection_span(5, 5).1, 0.0);
    }

    #[test]
    fn scrolling_moves_the_least_that_shows_the_caret() {
        assert_eq!(scroll_to_caret(0.0, 50.0, 100.0, 400.0), 0.0);
        assert_eq!(scroll_to_caret(0.0, 150.0, 100.0, 400.0), 52.0);
        assert_eq!(scroll_to_caret(80.0, 10.0, 100.0, 400.0), 10.0);
        assert_eq!(scroll_to_caret(0.0, 400.0, 100.0, 400.0), 302.0);
        assert_eq!(scroll_to_caret(300.0, 10.0, 100.0, 50.0), 0.0); // text shrank: back to the start
        assert_eq!(scroll_to_caret(5.0, 5.0, 1.0, 50.0), 0.0); // no room at all
    }

    #[test]
    fn an_emoji_line_is_taller_and_wider_than_a_plain_one() {
        if !render::with(|r| r.has_font()) {
            return; // no emoji font on this machine
        }
        let p = LineParams { font_px: 15.0, line_factor: 1.3, color: [255; 3], scale: 1.0 };
        let plain = render_line("ab", &p).expect("renders").1;
        let emoji = render_line("a\u{1F600}", &p).expect("renders").1;
        assert!(emoji.height() > plain.height());
        assert!(emoji.width() > plain.width());
        assert!(render_line("ab", &LineParams { scale: 0.0, ..p }).is_none());
    }
}
