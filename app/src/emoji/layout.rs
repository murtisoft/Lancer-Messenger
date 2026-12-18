//! Geometry of several lines of message text (hard breaks, optionally wrapped): which line a byte
//! offset sits on, caret and selection rectangles, mouse hits and Up/Down moves. Pure; the lines
//! come from `multiline::render_text`. All values are logical pixels.

use unicode_segmentation::UnicodeSegmentation;

use super::line::LineLayout;

/// Width shown for a selected line break, so an empty selected line is visible.
const BREAK_W: f32 = 4.0;

/// One visual line: `start..end` is its byte range (a hard line break at the end belongs to it).
#[derive(Debug, Clone, PartialEq)]
pub struct VisualLine {
    pub start: usize,
    pub end: usize,
    pub top: f32,
    /// Ends in a `\n` (as opposed to the last line, or a wrapped line that goes on below).
    pub hard_break: bool,
    /// Stops are relative to `start`; the `\n` is not part of its text.
    pub layout: LineLayout,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TextLayout {
    lines: Vec<VisualLine>,
    width: f32,
    height: f32,
    /// Baseline of the first line, from the top; 0 for an empty text.
    pub baseline: f32,
}

impl TextLayout {
    /// `lines` ascending by `start`; the first starts at 0 and each starts where the last ends.
    pub fn new(lines: Vec<VisualLine>, width: f32, height: f32) -> Self {
        Self { lines, width, height, baseline: 0.0 }
    }

    pub fn width(&self) -> f32 {
        self.width
    }

    pub fn height(&self) -> f32 {
        self.height
    }

    #[cfg(test)]
    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    /// Index of the line the caret at `byte` sits on; a wrap point belongs to the lower line.
    pub fn line_of(&self, byte: usize) -> usize {
        self.lines.partition_point(|l| l.start <= byte).saturating_sub(1).min(self.lines.len().saturating_sub(1))
    }

    /// `(x, y, height)` of the caret at `byte`.
    pub fn caret_rect(&self, byte: usize) -> (f32, f32, f32) {
        match self.lines.get(self.line_of(byte)) {
            Some(l) => (l.layout.caret_x(byte.saturating_sub(l.start)), l.top, l.layout.height()),
            None => (0.0, 0.0, 0.0),
        }
    }

    /// One `(x, y, width, height)` per line the selection between `a` and `b` touches.
    pub fn selection_rects(&self, a: usize, b: usize) -> Vec<(f32, f32, f32, f32)> {
        let (a, b) = (a.min(b), a.max(b));
        self.lines
            .iter()
            .filter_map(|l| {
                let (lo, hi) = (a.max(l.start), b.min(l.end));
                if lo >= hi {
                    return None;
                }
                let x1 = l.layout.caret_x(lo - l.start);
                let mut x2 = l.layout.caret_x(hi - l.start);
                if l.hard_break && hi == l.end {
                    x2 += BREAK_W;
                }
                Some((x1, l.top, x2 - x1, l.layout.height()))
            })
            .collect()
    }

    /// The caret position nearest to a mouse hit at `(x, y)`.
    pub fn offset_at(&self, text: &str, x: f32, y: f32) -> usize {
        if self.lines.is_empty() {
            return 0;
        }
        let i = self.lines.partition_point(|l| l.top <= y).saturating_sub(1);
        let l = &self.lines[i];
        let slice = text.get(l.start..self.line_end(text, i)).unwrap_or("");
        let rel = l.layout.offset_at(slice, x);
        l.start + rel.min(slice.len())
    }

    /// Up (`-1`) or down (`1`) from `byte`, aiming at `goal_x`; past the first or last line the
    /// caret goes to the start or the end of the text.
    pub fn vertical(&self, text: &str, byte: usize, dir: i32, goal_x: f32) -> usize {
        let to = self.line_of(byte) as i64 + dir as i64;
        if to < 0 {
            return 0;
        }
        match self.lines.get(to as usize) {
            None => text.len(),
            Some(l) => self.offset_at(text, goal_x, l.top + l.layout.height() / 2.0),
        }
    }

    /// Byte offset of the start of the line holding `byte` (Home).
    pub fn line_start(&self, byte: usize) -> usize {
        self.lines.get(self.line_of(byte)).map_or(0, |l| l.start)
    }

    /// Byte offset of the end of the line holding `byte`, before its line break (End).
    pub fn line_end_of(&self, text: &str, byte: usize) -> usize {
        self.line_end(text, self.line_of(byte))
    }

    /// The last caret position on line `i`: before a hard `\n`, before the last grapheme of a
    /// wrapped line (the wrap point is the next line's start), the text end for the last line.
    fn line_end(&self, text: &str, i: usize) -> usize {
        let Some(l) = self.lines.get(i) else { return text.len() };
        let end = l.end.min(text.len());
        if l.hard_break {
            return end.saturating_sub(1).max(l.start);
        }
        if i + 1 == self.lines.len() {
            return end;
        }
        text.get(l.start..end).and_then(|s| s.grapheme_indices(true).next_back()).map_or(end, |(g, _)| l.start + g)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(start: usize, end: usize, top: f32, hard: bool, stops: &[(usize, f32)]) -> VisualLine {
        let w = stops.last().map_or(0.0, |s| s.1);
        VisualLine { start, end, top, hard_break: hard, layout: LineLayout::new(stops.to_vec(), w, 20.0) }
    }

    const AB: [(usize, f32); 3] = [(0, 0.0), (1, 10.0), (2, 20.0)];

    /// "ab\ncd\n": three lines, the last one empty; every glyph is 10 wide, every line 20 high.
    fn three() -> (TextLayout, &'static str) {
        let lines = vec![line(0, 3, 0.0, true, &AB), line(3, 6, 20.0, true, &AB), line(6, 6, 40.0, false, &[])];
        (TextLayout::new(lines, 20.0, 60.0), "ab\ncd\n")
    }

    /// "ab cd" wrapped after the space.
    fn wrapped() -> (TextLayout, &'static str) {
        let first = [(0, 0.0), (1, 10.0), (2, 20.0), (3, 30.0)];
        let lines = vec![line(0, 3, 0.0, false, &first), line(3, 5, 20.0, false, &[(0, 0.0), (1, 10.0), (2, 20.0)])];
        (TextLayout::new(lines, 30.0, 40.0), "ab cd")
    }

    #[test]
    fn a_byte_belongs_to_one_line_and_a_wrap_point_to_the_lower() {
        let (l, _) = three();
        assert_eq!([0, 2, 3, 5, 6, 99].map(|b| l.line_of(b)), [0, 0, 1, 1, 2, 2]);
        assert_eq!(wrapped().0.line_of(3), 1);
        assert_eq!(TextLayout::new(Vec::new(), 0.0, 0.0).line_of(5), 0);
    }

    #[test]
    fn the_caret_sits_at_its_line_and_column() {
        let (l, _) = three();
        assert_eq!(l.caret_rect(1), (10.0, 0.0, 20.0));
        assert_eq!(l.caret_rect(4), (10.0, 20.0, 20.0));
        assert_eq!(l.caret_rect(6), (0.0, 40.0, 20.0));
        assert_eq!(TextLayout::new(Vec::new(), 0.0, 0.0).caret_rect(3), (0.0, 0.0, 0.0));
    }

    #[test]
    fn a_selection_over_a_break_gives_one_box_per_line_and_marks_the_break() {
        let (l, _) = three();
        assert_eq!(l.selection_rects(1, 4), vec![(10.0, 0.0, 14.0, 20.0), (0.0, 20.0, 10.0, 20.0)]);
        assert_eq!(l.selection_rects(4, 1), l.selection_rects(1, 4));
        assert!(l.selection_rects(2, 2).is_empty());
    }

    #[test]
    fn a_click_picks_the_line_by_y_and_the_column_by_x() {
        let (l, text) = three();
        assert_eq!(l.offset_at(text, 12.0, 5.0), 1);
        assert_eq!(l.offset_at(text, 100.0, 25.0), 5);
        assert_eq!(l.offset_at(text, 3.0, 500.0), 6);
        assert_eq!(l.offset_at(text, 3.0, -10.0), 0);
    }

    #[test]
    fn a_click_at_the_end_of_a_wrapped_line_stays_on_that_line() {
        let (l, text) = wrapped();
        assert_eq!(l.offset_at(text, 100.0, 5.0), 2);
        assert_eq!(l.offset_at(text, 100.0, 25.0), 5);
    }

    #[test]
    fn up_and_down_keep_the_column_and_stop_at_the_ends() {
        let (l, text) = three();
        assert_eq!(l.vertical(text, 1, 1, 10.0), 4);
        assert_eq!(l.vertical(text, 4, -1, 10.0), 1);
        assert_eq!(l.vertical(text, 1, -1, 10.0), 0);
        assert_eq!(l.vertical(text, 6, 1, 10.0), 6);
        assert_eq!(l.vertical(text, 4, 1, 10.0), 6); // the empty last line
    }

    #[test]
    fn home_and_end_go_to_the_edges_of_the_visual_line() {
        let (l, text) = three();
        assert_eq!((l.line_start(4), l.line_end_of(text, 4), l.line_end_of(text, 1)), (3, 5, 2));
        let (w, text) = wrapped();
        assert_eq!((w.line_end_of(text, 0), w.line_start(4), w.line_end_of(text, 4)), (2, 3, 5));
    }
}
