//! Pure: the selectable text of the chat log as blocks in reading order, the selection over them,
//! the text that Copy gives, and word / line bounds. No UI, no fonts.

use unicode_segmentation::UnicodeSegmentation;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The name in a row header.
    Sender,
    /// The time next to the name.
    Time,
    /// The time in the gutter of a stacked row.
    GutterTime,
    Body,
    System,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    /// Index of the chat log row.
    pub row: usize,
    pub kind: Kind,
    pub text: String,
}

/// A caret position; the order is the reading order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pos {
    pub block: usize,
    pub byte: usize,
}

/// `anchor` is where the drag started, `focus` where it is now; either may come first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    pub anchor: Pos,
    pub focus: Pos,
}

impl Selection {
    #[cfg(test)]
    pub fn new(at: Pos) -> Self {
        Self { anchor: at, focus: at }
    }

    /// A drag by words or lines: from the unit where it started (`origin`) to the unit under the
    /// pointer, both wholly selected whichever comes first.
    pub fn spanning(origin: (Pos, Pos), unit: (Pos, Pos)) -> Self {
        if unit.0 >= origin.0 {
            Self { anchor: origin.0, focus: unit.1.max(origin.1) }
        } else {
            Self { anchor: origin.1, focus: unit.0 }
        }
    }

    /// `(start, end)` in reading order.
    pub fn range(&self) -> (Pos, Pos) {
        (self.anchor.min(self.focus), self.anchor.max(self.focus))
    }

    pub fn is_empty(&self) -> bool {
        self.anchor == self.focus
    }

    /// Everything; `None` for an empty log.
    pub fn all(blocks: &[Block]) -> Option<Self> {
        let last = blocks.last()?;
        Some(Self { anchor: Pos { block: 0, byte: 0 }, focus: Pos { block: blocks.len() - 1, byte: last.text.len() } })
    }

    /// The selected byte range of block `index`, for highlight and copy; `None` when nothing of it is.
    pub fn slice(&self, blocks: &[Block], index: usize) -> Option<(usize, usize)> {
        let (start, end) = self.range();
        if index < start.block || index > end.block {
            return None;
        }
        let text = &blocks.get(index)?.text;
        let from = if index == start.block { floor_boundary(text, start.byte) } else { 0 };
        let to = if index == end.block { floor_boundary(text, end.byte) } else { text.len() };
        (from < to).then_some((from, to))
    }

    /// The text for the clipboard: `Name 08:37`, then the message lines, one block per line. The
    /// time of a stacked row leads its message, as in the history page.
    pub fn copy_text(&self, blocks: &[Block]) -> String {
        let mut out = String::new();
        let mut previous: Option<&Block> = None;
        for (i, block) in blocks.iter().enumerate() {
            let Some((from, to)) = self.slice(blocks, i) else { continue };
            if let Some(p) = previous {
                let same_line = p.row == block.row && matches!(p.kind, Kind::Sender | Kind::GutterTime);
                out.push(if same_line { ' ' } else { '\n' });
            }
            out.push_str(&block.text[from..to]);
            previous = Some(block);
        }
        out
    }
}

/// `byte` moved back to a character boundary inside `text`.
fn floor_boundary(text: &str, byte: usize) -> usize {
    let mut b = byte.min(text.len());
    while !text.is_char_boundary(b) {
        b -= 1;
    }
    b
}

/// The word (or run of spaces, or punctuation mark) at `byte`, for double-click. At the end of the
/// text it is the last one.
pub fn word_at(text: &str, byte: usize) -> (usize, usize) {
    text.split_word_bound_indices()
        .take_while(|&(start, _)| start <= byte)
        .last()
        .map_or((0, 0), |(start, word)| (start, start + word.len()))
}

/// The line at `byte` between hard line breaks (not wrapped lines), for triple-click.
pub fn line_at(text: &str, byte: usize) -> (usize, usize) {
    let at = floor_boundary(text, byte);
    let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let end = text[at..].find('\n').map_or(text.len(), |i| at + i);
    (start, end)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(row: usize, kind: Kind, text: &str) -> Block {
        Block { row, kind, text: text.into() }
    }

    fn pos(block: usize, byte: usize) -> Pos {
        Pos { block, byte }
    }

    fn log() -> Vec<Block> {
        vec![
            block(0, Kind::Sender, "Amy"),
            block(0, Kind::Time, "08:37"),
            block(0, Kind::Body, "hi there"),
            block(1, Kind::GutterTime, "08:38"),
            block(1, Kind::Body, "bye"),
        ]
    }

    #[test]
    fn copy_of_everything_reads_like_the_history_page() {
        let blocks = log();
        let all = Selection::all(&blocks).unwrap();
        assert_eq!(all.copy_text(&blocks), "Amy 08:37\nhi there\n08:38 bye");
        assert_eq!(Selection::all(&[]), None);
    }

    #[test]
    fn a_backwards_drag_selects_the_same_text() {
        let blocks = log();
        let s = Selection { anchor: pos(4, 1), focus: pos(2, 3) };
        assert_eq!(s.copy_text(&blocks), "there\n08:38 b");
        assert_eq!(s.slice(&blocks, 1), None);
        assert!(Selection::new(pos(2, 3)).is_empty());
    }

    #[test]
    fn a_drag_by_units_keeps_the_first_unit_selected() {
        let origin = (pos(2, 3), pos(2, 8));
        let back = Selection::spanning(origin, (pos(2, 0), pos(2, 2)));
        assert_eq!(back.range(), (pos(2, 0), pos(2, 8)));
        let forward = Selection::spanning(origin, (pos(4, 0), pos(4, 3)));
        assert_eq!(forward.range(), (pos(2, 3), pos(4, 3)));
    }

    #[test]
    fn a_position_inside_a_character_moves_back_to_its_start() {
        let blocks = [block(0, Kind::Body, "\u{e9}")];
        let s = Selection { anchor: pos(0, 1), focus: pos(0, 2) };
        assert_eq!(s.slice(&blocks, 0), Some((0, 2)));
    }

    #[test]
    fn word_and_line_bounds() {
        assert_eq!(word_at("hi there", 4), (3, 8));
        assert_eq!(word_at("hi there", 8), (3, 8));
        assert_eq!(word_at("hi there", 2), (2, 3));
        assert_eq!(word_at("", 0), (0, 0));
        assert_eq!(line_at("ab\ncd", 2), (0, 2));
        assert_eq!(line_at("ab\ncd", 4), (3, 5));
    }
}
