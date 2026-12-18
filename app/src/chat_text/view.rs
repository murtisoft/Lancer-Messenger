//! The chat rows as laid-out selectable text: blocks for `doc`, their bitmaps from `shape` and
//! their places from `geometry`, all with the same block numbers. No UI is touched here.

use std::rc::Rc;

use slint::Model;

use super::doc::{Block, Kind};
use super::geometry::{self, Body, Geometry, Metrics, Row, Size};
use super::shape::{LineParams, Shaped, Shaper, Style};
use crate::ChatMessage;

// These mirror `Theme` and `message-item.slint`: change them together.
const FONT_MD: f32 = 15.0;
const FONT_SM: f32 = 13.0;
const FONT_XS: f32 = 11.0;
const LINE_FACTOR: f32 = 1.3;
/// Padding around the whole list.
pub const PAD: f32 = 16.0;
const PRIMARY: [u8; 3] = [0xf2, 0xf3, 0xf5];
const SECONDARY: [u8; 3] = [0xc4, 0xc9, 0xd0];
const MUTED: [u8; 3] = [0x95, 0x9b, 0xa5];
const ACCENT_HOVER: [u8; 3] = [0x6b, 0x77, 0xf5];
/// The date of a day rule stays a native `Text` of this height.
const DAY_TEXT: f32 = 15.0;

fn metrics(touch: bool) -> Metrics {
    Metrics {
        pad: PAD,
        row_gap: 8.0,
        avatar: 40.0,
        column_gap: 12.0,
        ticks: 12.0, // text reserve = this + column_gap = 24px from the edge; the 20px tick box is drawn flush right (keep in step with `message-item.slint`)
        head_top: 8.0,
        row_bottom: 2.0,
        line_gap: 2.0,
        header_gap: 8.0,
        link_height: if touch { 32.0 } else { 20.0 },
        rule_height: 9.0,
        day_top: 8.0,
        day_bottom: 4.0,
    }
}

/// What the layout depends on besides the rows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Viewport {
    /// Width of the list without the scrollbar.
    pub width: f32,
    pub scale: f32,
    pub touch: bool,
}

#[derive(Default)]
pub struct ChatText {
    shaper: Shaper,
    pub blocks: Vec<Block>,
    pub shaped: Vec<Rc<Shaped>>,
    pub geometry: Geometry,
}

impl ChatText {
    /// Lay out all of `rows`. `card_height` gives the height of a file card by transfer id (only
    /// the UI knows it). `None`, with nothing laid out, while the viewport has no size yet.
    pub fn layout(&mut self, rows: &[ChatMessage], view: &Viewport, card_height: impl Fn(&str) -> f32) -> Option<()> {
        self.blocks.clear();
        self.shaped.clear();
        self.geometry = Geometry::default();
        if view.width <= 0.0 || view.scale <= 0.0 {
            return None;
        }
        let m = metrics(view.touch);
        let mut out = Vec::with_capacity(rows.len());
        for (i, msg) in rows.iter().enumerate() {
            out.push(self.row(&m, view, i, msg, &card_height)?);
        }
        self.geometry = geometry::layout(&m, view.width, &out);
        self.align_times();
        self.shaper.sweep();
        Some(())
    }

    /// Put each time on the baseline of the text it stands beside: the name, or in the gutter the
    /// first line of the message.
    fn align_times(&mut self) {
        for i in 1..self.blocks.len() {
            let (first, second) = (&self.blocks[i - 1], &self.blocks[i]);
            let (time, beside) = match (first.kind, second.kind) {
                (Kind::Sender, Kind::Time) => (i, i - 1),
                (Kind::GutterTime, Kind::Body) => (i - 1, i),
                _ => continue,
            };
            if first.row == second.row {
                let y = self.geometry.blocks[beside].y + self.shaped[beside].layout.baseline - self.shaped[time].layout.baseline;
                self.geometry.blocks[time].y = y;
            }
        }
    }

    fn row(&mut self, m: &Metrics, view: &Viewport, i: usize, msg: &ChatMessage, card_height: &impl Fn(&str) -> f32) -> Option<Row> {
        if msg.is_day {
            return Some(Row::Day { text_height: DAY_TEXT });
        }
        let scale = view.scale;
        if msg.is_system {
            let wrap = (view.width - 2.0 * m.pad).max(1.0).floor();
            let text = self.block(i, Kind::System, &msg.text, (FONT_SM, MUTED, false), Some(wrap), scale)?;
            return Some(Row::System { text });
        }
        let ticks = msg.delivery != 0;
        let (_, column) = geometry::text_column(m, view.width, ticks);
        let (mut header, mut gutter) = (None, None);
        if msg.stacked {
            gutter = Some(self.block(i, Kind::GutterTime, &msg.time, (FONT_XS, MUTED, false), None, scale)?);
        } else {
            let color = PRIMARY;
            // leave room for the time beside a very long name
            let wrap = (column - 60.0).max(1.0);
            let sender = self.block(i, Kind::Sender, &msg.sender, (FONT_MD, color, true), Some(wrap), scale)?;
            let time = self.block(i, Kind::Time, &msg.time, (FONT_XS, MUTED, false), None, scale)?;
            header = Some((sender, time));
        }
        let body = if msg.is_file {
            Body::File(card_height(&msg.file_id))
        } else if msg.is_rule {
            Body::Rule
        } else {
            Body::Text(self.block(i, Kind::Body, &msg.text, (FONT_MD, SECONDARY, false), Some(column), scale)?)
        };
        let mut links = Vec::new();
        if !msg.is_file && !msg.is_rule {
            for link in msg.link_texts.iter() {
                links.push(self.block(i, Kind::Link, &link, (FONT_SM, ACCENT_HOVER, false), Some(column), scale)?);
            }
        }
        Some(Row::Message { header, gutter, ticks, body, links })
    }

    /// Shape one block and number it. `look` is `(font size, colour, bold)`.
    fn block(&mut self, row: usize, kind: Kind, text: &str, look: (f32, [u8; 3], bool), wrap: Option<f32>, scale: f32) -> Option<Size> {
        let (font_px, color, bold) = look;
        let params = LineParams { font_px, line_factor: LINE_FACTOR, color, scale };
        let shaped = self.shaper.shape(text, &Style { params, wrap, bold })?;
        let size = Size { w: shaped.width, h: shaped.height };
        self.blocks.push(Block { row, kind, text: text.to_owned() });
        self.shaped.push(shaped);
        Some(size)
    }
}
