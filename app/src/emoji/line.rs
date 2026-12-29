//! Geometry of one line of message-box text: caret x for a byte offset and byte offset for an x
//! (pure; `multiline` builds it). Left-to-right text only. All `LineLayout` values are logical pixels.

use unicode_segmentation::UnicodeSegmentation;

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
}
