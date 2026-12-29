//! Several lines of message text drawn to one bitmap: hard line breaks, and soft wrapping when a
//! width is given. Colour emoji are drawn at 1.5x; the geometry is a
//! `TextLayout`. Left-to-right text only. The bitmap is `scale` times larger than the layout.

use cosmic_text::{Buffer, Color, Metrics, Shaping, Weight, Wrap};
use image::RgbaImage;

use super::layout::{TextLayout, VisualLine};
use super::line::{LineLayout, LineParams};
use super::message::{faces, spans};
use super::render;
use super::segment::segment;

const MAX_W: u32 = 8192;
const MAX_H: u32 = 4096;
/// Height of one tile of `render_tiles`, within every renderer's texture limit.
pub const TILE_H: u32 = 2048;
/// A bound on memory, far above any real message.
const MAX_TILES: u32 = 64;

/// A byte range of the text drawn in its own colour: `(start, end, rgb)`. Ranges do not overlap and lie on
/// character boundaries; emoji keep their own colours.
pub type Tint = (usize, usize, [u8; 3]);

/// `wrap` is the logical width at which lines wrap (`None`: never). An empty text is one empty
/// line (1x1 transparent bitmap). `None` for unusable parameters.
#[cfg(test)]
pub fn render_text(text: &str, p: &LineParams, wrap: Option<f32>) -> Option<(RgbaImage, TextLayout)> {
    let (mut tiles, layout) = draw(text, p, wrap, false, &[], MAX_H, 1)?;
    Some((tiles.pop()?, layout))
}

/// The geometry of `text` alone, without painting a bitmap.
pub fn layout_text(text: &str, p: &LineParams, wrap: Option<f32>) -> Option<TextLayout> {
    draw(text, p, wrap, false, &[], MAX_H, 0).map(|(_, layout)| layout)
}

/// `render_text` for text of any height, with the plain (non-emoji) runs optionally in bold and the `tints` ranges
/// in their own colour: the
/// bitmap comes as tiles of `TILE_H` pixels (the last one shorter), top to bottom.
pub fn render_tiles(text: &str, p: &LineParams, wrap: Option<f32>, bold: bool, tints: &[Tint]) -> Option<(Vec<RgbaImage>, TextLayout)> {
    draw(text, p, wrap, bold, tints, TILE_H, MAX_TILES)
}

/// `max_tiles` 0 paints nothing and returns only the geometry.
fn draw(text: &str, p: &LineParams, wrap: Option<f32>, bold: bool, tints: &[Tint], tile_h: u32, max_tiles: u32) -> Option<(Vec<RgbaImage>, TextLayout)> {
    if p.font_px <= 0.0 || p.scale <= 0.0 {
        return None;
    }
    let size = p.font_px * p.scale;
    let base_h = size * p.line_factor.max(1.0);
    let k = 1.0 / p.scale;
    // Byte offset where each hard line starts.
    let hard: Vec<usize> = std::iter::once(0).chain(text.match_indices('\n').map(|(i, _)| i + 1)).collect();
    if text.is_empty() {
        let line = VisualLine { start: 0, end: 0, top: 0.0, hard_break: false, layout: LineLayout::new(Vec::new(), 0.0, base_h * k) };
        return Some((vec![RgbaImage::new(1, 1)], TextLayout::new(vec![line], 0.0, base_h * k)));
    }
    render::with(|r| {
        let family = r.family;
        let (base, emoji) = faces(family, size, base_h);
        let base = if bold { base.weight(Weight::BOLD) } else { base };
        let spans = spans(&segment(text), &base, &emoji, tints);

        let mut buf = Buffer::new(&mut r.fonts, Metrics::new(size, base_h));
        buf.set_wrap(&mut r.fonts, if wrap.is_some() { Wrap::WordOrGlyph } else { Wrap::None });
        buf.set_size(&mut r.fonts, wrap.map(|w| (w * p.scale).max(1.0)), None);
        buf.set_rich_text(&mut r.fonts, spans, &base, Shaping::Advanced, None);
        buf.shape_until_scroll(&mut r.fonts, true);

        // One entry per visual line: (hard line, absolute start, top, height, width, stops).
        struct Raw {
            hard: usize,
            start: usize,
            top: f32,
            h: f32,
            w: f32,
            stops: Vec<(usize, f32)>,
        }
        let mut raws: Vec<Raw> = Vec::new();
        let mut width = 0.0f32;
        for run in buf.layout_runs() {
            let first_of_hard = raws.last().map_or(true, |l| l.hard != run.line_i);
            let base_off = hard.get(run.line_i).copied().unwrap_or(0);
            let start = match run.glyphs.first() {
                Some(g) if !first_of_hard => base_off + g.start,
                _ => base_off,
            };
            let stops = run.glyphs.iter().map(|g| (base_off + g.start - start, g.x * k)).collect();
            width = width.max(run.line_w);
            raws.push(Raw { hard: run.line_i, start, top: run.line_top * k, h: run.line_height.max(base_h) * k, w: run.line_w * k, stops });
        }
        // Some cosmic-text versions give no line for the empty text after a final `\n`: add it, so the
        // caret can sit there and the line count is the number of hard lines.
        if let Some(last) = raws.last().filter(|l| text.ends_with('\n') && l.hard + 1 < hard.len()) {
            let (top, h) = (last.top + last.h, base_h * k);
            raws.push(Raw { hard: hard.len() - 1, start: text.len(), top, h, w: 0.0, stops: Vec::new() });
        }
        let mut lines = Vec::with_capacity(raws.len());
        for (i, raw) in raws.iter().enumerate() {
            let end = raws.get(i + 1).map_or(text.len(), |n| n.start);
            let hard_break = end > raw.start && text.as_bytes()[end - 1] == b'\n';
            let text_len = end - raw.start - usize::from(hard_break);
            let mut stops: Vec<(usize, f32)> = Vec::new();
            for &(o, x) in &raw.stops {
                if o < text_len && stops.last().map_or(true, |s| o > s.0) {
                    stops.push((o, x));
                }
            }
            if stops.first().map_or(true, |s| s.0 > 0) && text_len > 0 {
                stops.insert(0, (0, 0.0));
            }
            if text_len > 0 {
                stops.push((text_len, raw.w));
            }
            lines.push(VisualLine { start: raw.start, end, top: raw.top, hard_break, layout: LineLayout::new(stops, raw.w, raw.h) });
        }
        let height = lines.last().map_or(base_h * k, |l| l.top + l.layout.height());

        let (w, h) = ((width.ceil() as u32).clamp(1, MAX_W), ((height / k).ceil() as u32).clamp(1, tile_h.saturating_mul(max_tiles.max(1))));
        let baseline = buf.layout_runs().next().map_or(0.0, |run| run.line_y * k);
        let color = Color::rgb(p.color[0], p.color[1], p.color[2]);
        let painted = if max_tiles == 0 { 0 } else { h };
        let tiles = (0..painted)
            .step_by(tile_h as usize)
            .map(|top| {
                let mut img = RgbaImage::new(w, tile_h.min(h - top));
                render::paint_band(r, &mut buf, color, &mut img, top);
                img
            })
            .collect();
        let mut layout = TextLayout::new(lines, width * k, height);
        layout.baseline = baseline;
        Some((tiles, layout))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params() -> LineParams {
        LineParams { font_px: 15.0, line_factor: 1.3, color: [255; 3], scale: 1.0 }
    }

    #[test]
    fn empty_text_is_one_empty_line_and_bad_parameters_give_nothing() {
        let (img, l) = render_text("", &params(), None).expect("renders");
        assert_eq!((img.width(), img.height(), l.line_count()), (1, 1, 1));
        assert!(render_text("a", &LineParams { scale: 0.0, ..params() }, None).is_none());
    }

    #[test]
    fn hard_breaks_make_lines_that_follow_each_other_downwards() {
        if !render::with(|r| r.has_font()) {
            return; // no fonts on this machine
        }
        let text = "ab\ncd\n";
        let (_, l) = render_text(text, &params(), None).expect("renders");
        assert_eq!(l.line_count(), 3);
        let (y0, y1, y2) = (l.caret_rect(0).1, l.caret_rect(3).1, l.caret_rect(6).1);
        assert!(y0 < y1 && y1 < y2);
        assert!(l.height() >= y2);
        assert_eq!(l.line_start(4), 3);
    }

    #[test]
    fn a_wrap_width_splits_a_long_line_and_none_keeps_it_whole() {
        if !render::with(|r| r.has_font()) {
            return;
        }
        let text = "a fairly long line that has to wrap in a narrow box";
        let whole = render_text(text, &params(), None).expect("renders").1;
        let narrow = render_text(text, &params(), Some(80.0)).expect("renders").1;
        assert_eq!(whole.line_count(), 1);
        assert!(narrow.line_count() > 1);
        assert!(narrow.width() <= 80.5);
        assert!(narrow.height() > whole.height());
    }
}
