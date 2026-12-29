//! Pure edit model of the message box: text, cursor and selection as byte offsets that
//! always sit on grapheme boundaries, so an emoji sequence (ZWJ, skin tone, flag) is one step for
//! the arrow keys and one unit for backspace/delete. No UI, no clipboard: the caller does those.

use unicode_segmentation::UnicodeSegmentation;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Edit {
    text: String,
    cursor: usize,
    /// The other end of the selection; equal to `cursor` when nothing is selected.
    anchor: usize,
}

impl Edit {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn anchor(&self) -> usize {
        self.anchor
    }

    /// `(start, end)` of the selection, `None` when it is empty.
    pub fn selection(&self) -> Option<(usize, usize)> {
        let (a, b) = self.range();
        (a != b).then_some((a, b))
    }

    pub fn selected_text(&self) -> &str {
        let (a, b) = self.range();
        &self.text[a..b]
    }

    /// Replace everything; the cursor goes to the end, nothing is selected.
    pub fn set_text(&mut self, text: &str) {
        self.text = sanitize(text);
        self.cursor = self.text.len();
        self.anchor = self.cursor;
    }

    /// Type or paste `s` at the cursor, replacing the selection. Line breaks are kept (as `\n`),
    /// tabs become a space, other control characters are dropped.
    pub fn insert(&mut self, s: &str) {
        let s = sanitize(s);
        // lone Shift, F-keys and the like arrive as text with nothing printable: keep the selection
        if s.is_empty() {
            return;
        }
        let (a, b) = self.range();
        self.text.replace_range(a..b, &s);
        self.cursor = a + s.len();
        self.anchor = self.cursor;
    }

    /// Remove the selection and return it (empty when nothing was selected).
    pub fn cut(&mut self) -> String {
        let (a, b) = self.range();
        let out = self.text[a..b].to_owned();
        self.text.replace_range(a..b, "");
        self.cursor = a;
        self.anchor = a;
        out
    }

    /// Deletes the selection, else the grapheme before the cursor.
    pub fn backspace(&mut self) {
        if self.selection().is_none() {
            self.anchor = prev_boundary(&self.text, self.cursor);
        }
        self.cut();
    }

    /// Deletes the selection, else the grapheme after the cursor.
    pub fn delete(&mut self) {
        if self.selection().is_none() {
            self.anchor = next_boundary(&self.text, self.cursor);
        }
        self.cut();
    }

    /// Ctrl+Backspace: deletes the selection, else back to the start of the previous word.
    pub fn delete_word_left(&mut self) {
        if self.selection().is_none() {
            self.word_left(true);
        }
        self.cut();
    }

    /// Ctrl+Delete: deletes the selection, else forward to the end of the next word.
    pub fn delete_word_right(&mut self) {
        if self.selection().is_none() {
            self.word_right(true);
        }
        self.cut();
    }

    /// Left arrow: with a selection and no shift it collapses to the selection's start.
    pub fn move_left(&mut self, select: bool) {
        match self.selection() {
            Some((a, _)) if !select => self.place(a, false),
            _ => self.place(prev_boundary(&self.text, self.cursor), select),
        }
    }

    /// Right arrow: with a selection and no shift it collapses to the selection's end.
    pub fn move_right(&mut self, select: bool) {
        match self.selection() {
            Some((_, b)) if !select => self.place(b, false),
            _ => self.place(next_boundary(&self.text, self.cursor), select),
        }
    }

    pub fn word_left(&mut self, select: bool) {
        let to = word_starts(&self.text).into_iter().rev().find(|&s| s < self.cursor).unwrap_or(0);
        self.place(to, select);
    }

    pub fn word_right(&mut self, select: bool) {
        let to = word_ends(&self.text).into_iter().find(|&e| e > self.cursor).unwrap_or(self.text.len());
        self.place(to, select);
    }

    pub fn home(&mut self, select: bool) {
        self.place(0, select);
    }

    pub fn end(&mut self, select: bool) {
        self.place(self.text.len(), select);
    }

    pub fn select_all(&mut self) {
        self.anchor = 0;
        self.cursor = self.text.len();
    }

    /// Put the cursor at `byte` (a mouse hit, for example), snapped to the nearest grapheme
    /// boundary; `select` keeps the anchor (shift-click, drag).
    pub fn set_cursor(&mut self, byte: usize, select: bool) {
        let to = snap(&self.text, byte);
        self.place(to, select);
    }

    fn place(&mut self, to: usize, select: bool) {
        self.cursor = to;
        if !select {
            self.anchor = to;
        }
    }

    fn range(&self) -> (usize, usize) {
        (self.cursor.min(self.anchor), self.cursor.max(self.anchor))
    }
}

/// Message text: `\r\n` and `\r` become `\n`, tabs become a space, other control characters go, and
/// so do private-use characters (Slint reports special keys such as the arrows as those).
pub fn sanitize(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut after_cr = false;
    for c in s.chars() {
        match c {
            '\n' if after_cr => {}
            '\r' | '\n' => out.push('\n'),
            '\t' => out.push(' '),
            c if c.is_control() || ('\u{E000}'..='\u{F8FF}').contains(&c) => {}
            c => out.push(c),
        }
        after_cr = c == '\r';
    }
    out
}

fn prev_boundary(text: &str, at: usize) -> usize {
    text[..at].grapheme_indices(true).next_back().map_or(0, |(i, _)| i)
}

fn next_boundary(text: &str, at: usize) -> usize {
    text[at..].graphemes(true).next().map_or(text.len(), |g| at + g.len())
}

/// The grapheme boundary nearest to `byte` (clamped to the text).
fn snap(text: &str, byte: usize) -> usize {
    if byte >= text.len() {
        return text.len();
    }
    for (i, g) in text.grapheme_indices(true) {
        if byte < i + g.len() {
            return if byte - i > g.len() / 2 { i + g.len() } else { i };
        }
    }
    text.len()
}

/// Start offsets of the words (segments with a letter or digit).
fn word_starts(text: &str) -> Vec<usize> {
    text.split_word_bound_indices().filter(|(_, w)| is_word(w)).map(|(i, _)| i).collect()
}

/// End offsets of the words.
fn word_ends(text: &str) -> Vec<usize> {
    text.split_word_bound_indices().filter(|(_, w)| is_word(w)).map(|(i, w)| i + w.len()).collect()
}

fn is_word(w: &str) -> bool {
    w.chars().any(char::is_alphanumeric)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAMILY: &str = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}"; // one grapheme, 18 bytes
    const FLAG: &str = "\u{1F1F9}\u{1F1F7}"; // one grapheme, 8 bytes

    fn with(text: &str) -> Edit {
        let mut e = Edit::new();
        e.set_text(text);
        e
    }

    #[test]
    fn typing_replaces_the_selection() {
        let mut e = with("hello world");
        e.set_cursor(0, false);
        e.set_cursor(5, true);
        e.insert("bye");
        assert_eq!(e.text(), "bye world");
        assert_eq!((e.cursor(), e.anchor()), (3, 3));
    }

    #[test]
    fn inserted_text_keeps_line_breaks_and_drops_junk() {
        let mut e = Edit::new();
        e.insert("a\r\nb\tc\u{7}\u{F702}");
        assert_eq!(e.text(), "a\nb c");
    }

    #[test]
    fn backspace_and_delete_take_a_whole_grapheme() {
        let mut e = with(&format!("a{}{}", FAMILY, FLAG));
        e.backspace();
        assert_eq!(e.text(), format!("a{}", FAMILY));
        e.backspace();
        assert_eq!(e.text(), "a");
        let mut e = with(&format!("{}b", FAMILY));
        e.home(false);
        e.delete();
        assert_eq!(e.text(), "b");
    }

    #[test]
    fn arrows_step_over_graphemes_and_collapse_a_selection() {
        let mut e = with(&format!("a{}b", FAMILY)); // 20 bytes
        e.home(false);
        e.move_right(false);
        assert_eq!(e.cursor(), 1);
        e.move_right(false);
        assert_eq!(e.cursor(), 19);
        e.move_left(true);
        assert_eq!(e.selection(), Some((1, 19)));
        e.move_left(false);
        assert_eq!((e.cursor(), e.selection()), (1, None));
        e.select_all();
        e.move_right(false);
        assert_eq!(e.cursor(), 20);
    }

    #[test]
    fn word_moves_skip_spaces() {
        let mut e = with("one two  three");
        e.end(false);
        e.word_left(false);
        assert_eq!(e.cursor(), 9);
        e.word_left(false);
        assert_eq!(e.cursor(), 4);
        e.word_right(false);
        assert_eq!(e.cursor(), 7);
        e.word_right(false);
        assert_eq!(e.cursor(), 14);
        e.word_left(true);
        assert_eq!(e.selected_text(), "three");
    }

    #[test]
    fn a_click_inside_an_emoji_snaps_to_its_nearer_edge() {
        let mut e = with(&format!("a{}b", FAMILY));
        e.set_cursor(5, false);
        assert_eq!(e.cursor(), 1);
        e.set_cursor(15, false);
        assert_eq!(e.cursor(), 19);
        e.set_cursor(999, true);
        assert_eq!((e.cursor(), e.anchor()), (20, 19));
    }

    #[test]
    fn cut_returns_the_selection() {
        let mut e = with("abcd");
        e.set_cursor(1, false);
        e.set_cursor(3, true);
        assert_eq!(e.cut(), "bc");
        assert_eq!((e.text(), e.cursor()), ("ad", 1));
        assert_eq!(e.cut(), "");
    }

    fn at(text: &str, byte: usize) -> Edit {
        let mut e = with(text);
        e.set_cursor(byte, false);
        e
    }

    #[test]
    fn delete_word_left_cuts_back_to_the_word_start() {
        let mut e = at("one two three", 6);
        e.delete_word_left();
        assert_eq!((e.text(), e.cursor()), ("one o three", 4));
        let mut e = at("one two three", 8);
        e.delete_word_left();
        assert_eq!((e.text(), e.cursor()), ("one three", 4));
    }

    #[test]
    fn delete_word_right_cuts_forward_to_the_word_end() {
        let mut e = at("one two three", 5);
        e.delete_word_right();
        assert_eq!((e.text(), e.cursor()), ("one t three", 5));
        let mut e = at("one two three", 7);
        e.delete_word_right();
        assert_eq!((e.text(), e.cursor()), ("one two", 7));
    }

    #[test]
    fn word_deletes_take_the_selection_first() {
        let mut e = at("one two three", 0);
        e.set_cursor(3, true);
        e.delete_word_left();
        assert_eq!(e.text(), " two three");
        let mut e = at("one two three", 0);
        e.set_cursor(3, true);
        e.delete_word_right();
        assert_eq!(e.text(), " two three");
    }

    #[test]
    fn word_deletes_at_the_text_ends_do_nothing() {
        let mut e = at("one two", 0);
        e.delete_word_left();
        assert_eq!((e.text(), e.cursor()), ("one two", 0));
        let mut e = at("one two", 7);
        e.delete_word_right();
        assert_eq!((e.text(), e.cursor()), ("one two", 7));
    }
}
