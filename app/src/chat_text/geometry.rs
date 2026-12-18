//! Pure: where every chat row and selectable block sits, and which text position a point means.
//! All values are logical pixels in content coordinates (they move with the scroll). Blocks are
//! numbered in reading order: sender, time (or gutter time), body, links; `doc.rs` uses the same.

use super::doc::Pos;

/// Far enough outside any block to mean "its very start / end", small enough to keep `f32` exact.
const FAR: f32 = 1.0e6;

/// Sizes of the chat log; the caller fills them from `Theme` (`chat-view.slint` is the model).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Metrics {
    /// Around the whole list.
    pub pad: f32,
    pub row_gap: f32,
    /// Avatar side, also the gutter width of stacked rows.
    pub avatar: f32,
    /// Between gutter, text column and ticks.
    pub column_gap: f32,
    pub ticks: f32,
    /// Above a row with a header.
    pub head_top: f32,
    pub row_bottom: f32,
    /// Between header, body and links.
    pub line_gap: f32,
    pub header_gap: f32,
    pub link_height: f32,
    pub rule_height: f32,
    pub day_top: f32,
    pub day_bottom: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Size {
    pub w: f32,
    pub h: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Body {
    Text(Size),
    Rule,
    /// A file card, not selectable.
    File(f32),
}

pub enum Row {
    /// Day rule, not selectable.
    Day { text_height: f32 },
    System { text: Size },
    Message {
        /// `(sender, time)`; `None` for a stacked row.
        header: Option<(Size, Size)>,
        /// The time of a stacked row.
        gutter: Option<Size>,
        ticks: bool,
        body: Body,
        links: Vec<Size>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RowBox {
    pub top: f32,
    pub height: f32,
    /// Top left of the body (text, rule or file card).
    pub body_x: f32,
    pub body_y: f32,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Geometry {
    pub rows: Vec<RowBox>,
    /// Indexed by block number.
    pub blocks: Vec<Rect>,
    pub height: f32,
}

/// `(x, width)` of the text column in a list `width` wide: what to wrap message text at.
pub fn text_column(m: &Metrics, width: f32, ticks: bool) -> (f32, f32) {
    let x = m.pad + m.avatar + m.column_gap;
    let right = m.pad + if ticks { m.ticks + m.column_gap } else { 0.0 };
    (x, (width - x - right).max(1.0).floor())
}

/// `width` is that of the list (without the scrollbar).
pub fn layout(m: &Metrics, width: f32, rows: &[Row]) -> Geometry {
    let mut g = Geometry::default();
    let mut top = m.pad;
    for (i, row) in rows.iter().enumerate() {
        if i > 0 {
            top += m.row_gap;
        }
        let (mut body_x, mut body_y) = (m.pad, top);
        let height = match row {
            Row::Day { text_height } => m.day_top + text_height.ceil() + m.day_bottom,
            Row::System { text } => {
                body_x = m.pad + ((width - 2.0 * m.pad - text.w) / 2.0).max(0.0).floor();
                g.blocks.push(Rect { x: body_x, y: top, w: text.w, h: text.h });
                text.h.ceil()
            }
            Row::Message { header, gutter, ticks, body, links } => {
                let (x, column) = text_column(m, width, *ticks);
                let head_top = if header.is_some() { m.head_top } else { 0.0 };
                let mut y = top + head_top;
                body_x = x;
                if let Some((sender, time)) = header {
                    let line = sender.h.max(time.h).ceil();
                    g.blocks.push(Rect { x, y: y + line - sender.h, w: sender.w.min(column), h: sender.h });
                    let time_x = x + sender.w.min(column).ceil() + m.header_gap;
                    g.blocks.push(Rect { x: time_x, y: (y + line - time.h).floor(), w: time.w, h: time.h });
                    y += line + m.line_gap;
                }
                if let Some(t) = gutter {
                    let gutter_x = m.pad + (m.avatar - t.w).max(0.0).floor(); // right-aligned
                    g.blocks.push(Rect { x: gutter_x, y, w: t.w, h: t.h });
                }
                body_y = y;
                y += match body {
                    Body::Text(s) => {
                        g.blocks.push(Rect { x, y, w: s.w, h: s.h });
                        s.h.ceil()
                    }
                    Body::Rule => m.rule_height,
                    Body::File(h) => h.ceil(),
                };
                for link in links {
                    y += m.line_gap;
                    let line = m.link_height.max(link.h.ceil());
                    g.blocks.push(Rect { x, y: y + ((line - link.h) / 2.0).floor(), w: link.w.min(column), h: link.h });
                    y += line;
                }
                let used = y - top - head_top;
                let content = if header.is_some() { used.max(m.avatar) } else { used };
                head_top + content + m.row_bottom
            }
        };
        g.rows.push(RowBox { top, height, body_x, body_y });
        top += height;
    }
    g.height = top + m.pad;
    g
}

impl Geometry {
    /// The row under `y`; `None` in the padding and gaps.
    pub fn row_at(&self, y: f32) -> Option<usize> {
        let i = self.rows.partition_point(|r| r.top <= y).checked_sub(1)?;
        (y < self.rows[i].top + self.rows[i].height).then_some(i)
    }

    /// The text position for a point anywhere, as a drag needs it. `offset(block, x, y)` gives the
    /// byte at a point relative to the block (`TextLayout::offset_at`). Level with some blocks:
    /// the nearest of them sideways. Between blocks: the start of the next one. Below all: the end.
    /// `None` only without blocks.
    pub fn hit(&self, x: f32, y: f32, offset: impl Fn(usize, f32, f32) -> usize) -> Option<Pos> {
        let sideways = |r: &Rect| (r.x - x).max(x - (r.x + r.w)).max(0.0);
        let level = self
            .blocks
            .iter()
            .enumerate()
            .filter(|(_, r)| y >= r.y && y < r.y + r.h)
            .min_by(|a, b| sideways(a.1).total_cmp(&sideways(b.1)));
        let (block, dx, dy) = if let Some((i, r)) = level {
            (i, x - r.x, y - r.y)
        } else if let Some(i) = self.blocks.iter().position(|r| r.y > y) {
            (i, -FAR, -FAR)
        } else {
            (self.blocks.len().checked_sub(1)?, FAR, FAR)
        };
        Some(Pos { block, byte: offset(block, dx, dy) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const M: Metrics = Metrics {
        pad: 10.0, row_gap: 2.0, avatar: 40.0, column_gap: 8.0, ticks: 20.0, head_top: 6.0, row_bottom: 4.0,
        line_gap: 2.0, header_gap: 6.0, link_height: 20.0, rule_height: 9.0, day_top: 8.0, day_bottom: 4.0,
    };
    const BODY: Size = Size { w: 100.0, h: 20.0 };
    const TIME: Size = Size { w: 30.0, h: 14.0 };

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }

    fn stacked() -> Geometry {
        let row = Row::Message { header: None, gutter: Some(TIME), ticks: false, body: Body::Text(BODY), links: Vec::new() };
        layout(&M, 400.0, &[row])
    }

    #[test]
    fn ticks_narrow_the_text_column() {
        assert_eq!(text_column(&M, 400.0, false), (58.0, 332.0));
        assert_eq!(text_column(&M, 400.0, true), (58.0, 304.0));
    }

    #[test]
    fn a_day_rule_and_a_message_with_a_header() {
        let header = Some((Size { w: 30.0, h: 20.0 }, TIME));
        let message = Row::Message { header, gutter: None, ticks: false, body: Body::Text(BODY), links: Vec::new() };
        let g = layout(&M, 400.0, &[Row::Day { text_height: 15.0 }, message]);
        assert_eq!(g.blocks, [rect(58.0, 45.0, 30.0, 20.0), rect(94.0, 51.0, 30.0, 14.0), rect(58.0, 67.0, 100.0, 20.0)]);
        assert_eq!(g.height, 101.0);
        assert_eq!(g.row_at(5.0), None);
        assert_eq!(g.row_at(10.0), Some(0));
        assert_eq!(g.row_at(37.0), None);
        assert_eq!(g.row_at(39.0), Some(1));
        assert_eq!(g.row_at(91.0), None);
    }

    #[test]
    fn a_stacked_row_has_its_time_in_the_gutter() {
        let g = stacked();
        assert_eq!(g.blocks, [rect(20.0, 10.0, 30.0, 14.0), rect(58.0, 10.0, 100.0, 20.0)]);
        assert_eq!(g.rows[0].height, 24.0);
    }

    #[test]
    fn a_point_anywhere_means_a_text_position() {
        let g = stacked();
        let hit = |x, y| g.hit(x, y, |_, dx, _| dx as usize).map(|p| (p.block, p.byte));
        assert_eq!(hit(70.0, 15.0), Some((1, 12)));
        assert_eq!(hit(52.0, 15.0), Some((0, 32)));
        assert_eq!(hit(0.0, 0.0), Some((0, 0)));
        assert_eq!(hit(0.0, 500.0), Some((1, 1_000_000)));
        assert_eq!(Geometry::default().hit(0.0, 0.0, |_, _, _| 0), None);
    }
}
