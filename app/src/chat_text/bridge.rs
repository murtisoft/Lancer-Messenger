//! Connects `ChatLayout` (Slint) to `view::ChatText`. Slint asks for the layout from a binding, so
//! a new width, scale or touch mode lays out again by itself; `revision` covers what Slint cannot
//! see: changed rows and measured file cards.
//!
//! The pointer areas and highlights are models owned here and changed in place, so that a drag
//! survives a new message: its `TouchArea` is not created again.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use super::doc::{line_at, word_at, Kind, Pos, Selection};
use super::view::{ChatText, Viewport, PAD};
use crate::chat_model::ChatLog;
use crate::emoji::bridge::clip;
use crate::{ChatLayout, ChatPlaces, DrawnText, HitArea, LinkRect, MainWindow, MarkRect, RowPlace};

/// Until a file card has reported its height.
const CARD_GUESS: f32 = 72.0;
/// Presses this close in time and place count as a double or triple click.
const CLICK_TIME: Duration = Duration::from_millis(400);
const CLICK_SLOP: f32 = 4.0;

#[derive(Default)]
struct State {
    text: ChatText,
    selection: Option<Selection>,
    /// The unit the current drag started on.
    origin: Option<(Pos, Pos)>,
    /// 1 selects by characters, 2 by words, 3 by lines.
    clicks: u8,
    last_press: Option<(Instant, f32, f32)>,
    /// The areas of the last layout, until they are in `areas`. Several layouts may run before the
    /// timers do: only the first timer finds them, and the others must leave `areas` alone.
    next_areas: Option<Vec<HitArea>>,
    areas: Rc<VecModel<HitArea>>,
    /// Highlights, one model per row.
    marks: Vec<Rc<VecModel<MarkRect>>>,
}

impl State {
    /// Bring the models up to date. Not to be called while Slint evaluates the layout binding.
    fn publish(&mut self) {
        if let Some(next) = self.next_areas.take() {
            while self.areas.row_count() > next.len() {
                self.areas.remove(self.areas.row_count() - 1);
            }
            for (i, area) in next.into_iter().enumerate() {
                match self.areas.row_data(i) {
                    Some(old) if old == area => {}
                    Some(_) => self.areas.set_row_data(i, area),
                    None => self.areas.push(area),
                }
            }
        }
        self.mark();
    }

    fn mark(&self) {
        let text = &self.text;
        let mut rows: Vec<Vec<MarkRect>> = vec![Vec::new(); self.marks.len()];
        if let Some(selection) = self.selection {
            for (i, (block, rect)) in text.blocks.iter().zip(&text.geometry.blocks).enumerate() {
                let Some((a, b)) = selection.slice(&text.blocks, i) else { continue };
                let top = text.geometry.rows[block.row].top;
                rows[block.row].extend(
                    text.shaped[i].layout.selection_rects(a, b).into_iter().map(|(x, y, w, h)| MarkRect { x: rect.x + x - PAD, y: rect.y + y - top, w, h }),
                );
            }
        }
        for (model, rects) in self.marks.iter().zip(rows) {
            if !model.iter().eq(rects.iter().cloned()) {
                model.set_vec(rects);
            }
        }
    }

    fn position(&self, x: f32, y: f32) -> Option<Pos> {
        let text = &self.text;
        text.geometry.hit(x, y, |i, dx, dy| text.shaped[i].layout.offset_at(&text.blocks[i].text, dx, dy))
    }

    /// The character position, word or line at `at`, as the click count says.
    fn unit(&self, at: Pos) -> (Pos, Pos) {
        let Some(block) = self.text.blocks.get(at.block) else { return (at, at) };
        let (from, to) = match self.clicks {
            2 => word_at(&block.text, at.byte),
            3 => line_at(&block.text, at.byte),
            _ => return (at, at),
        };
        (Pos { byte: from, ..at }, Pos { byte: to, ..at })
    }

    fn press(&mut self, x: f32, y: f32, shift: bool) {
        let Some(at) = self.position(x, y) else { return };
        let now = Instant::now();
        let again = self.last_press.is_some_and(|(t, px, py)| now - t < CLICK_TIME && (x - px).abs() < CLICK_SLOP && (y - py).abs() < CLICK_SLOP);
        self.clicks = if again && !shift { self.clicks % 3 + 1 } else { 1 };
        self.last_press = Some((now, x, y));
        match self.selection {
            Some(s) if shift => {
                self.origin = Some((s.anchor, s.anchor));
                self.selection = Some(Selection { focus: at, ..s });
            }
            _ => {
                let (from, to) = self.unit(at);
                self.origin = Some((from, to));
                self.selection = Some(Selection { anchor: from, focus: to });
            }
        }
        self.mark();
    }

    fn drag(&mut self, x: f32, y: f32) {
        let (Some(at), Some(origin)) = (self.position(x, y), self.origin) else { return };
        self.selection = Some(Selection::spanning(origin, self.unit(at)));
        self.mark();
    }

    fn select_all(&mut self) {
        self.selection = Selection::all(&self.text.blocks);
        self.mark();
    }

    fn copy(&self) {
        if let Some(s) = self.selection.filter(|s| !s.is_empty()) {
            clip::set(&s.copy_text(&self.text.blocks));
        }
    }
}

pub(crate) fn wire(ui: &MainWindow, log: &ChatLog) {
    let weak = ui.as_weak();
    let bump = Rc::new(move || {
        if let Some(ui) = weak.upgrade() {
            let layout = ui.global::<ChatLayout>();
            layout.set_revision(layout.get_revision().wrapping_add(1));
        }
    });

    let state: Rc<RefCell<State>> = Rc::default();
    let global = ui.global::<ChatLayout>();
    global.set_areas(ModelRc::from(state.borrow().areas.clone()));
    global.set_finger(cfg!(target_os = "android"));

    let cards: Rc<RefCell<HashMap<String, f32>>> = Rc::default();
    let (rows, heights, shared) = (log.rows(), cards.clone(), state.clone());
    global.on_layout(move |_revision, width, scale, touch| {
        let rows: Vec<_> = rows.iter().collect();
        let mut state = shared.borrow_mut();
        let heights = heights.borrow();
        let card = |id: &str| heights.get(id).copied().unwrap_or(CARD_GUESS);
        let laid = state.text.layout(&rows, &Viewport { width, scale }, card);
        while state.marks.len() < state.text.geometry.rows.len() {
            state.marks.push(Rc::default());
        }
        let (places, areas) = match laid {
            Some(()) => places(&state.text, &state.marks, touch, scale),
            None => Default::default(),
        };
        state.next_areas = Some(areas);
        let later = shared.clone();
        slint::Timer::single_shot(std::time::Duration::ZERO, move || later.borrow_mut().publish());
        places
    });

    let shared = state.clone();
    global.on_press(move |x, y, shift| shared.borrow_mut().press(x, y, shift));
    let shared = state.clone();
    global.on_drag(move |x, y| shared.borrow_mut().drag(x, y));
    let shared = state.clone();
    global.on_select_all(move || shared.borrow_mut().select_all());
    let shared = state.clone();
    global.on_copy(move || shared.borrow().copy());
    // typed text, not a key such as Enter or an arrow (Slint codes those as control or private characters)
    global.on_printable(|t: SharedString| !t.is_empty() && !t.chars().any(|c| c.is_control() || ('\u{F700}'..='\u{F8FF}').contains(&c)));
    let shared = state.clone();
    global.on_selected(move || shared.borrow().selection.is_some_and(|s| !s.is_empty()));

    let changed = bump.clone();
    global.on_card_height(move |id: SharedString, height: f32| {
        let old = cards.borrow_mut().insert(id.to_string(), height);
        if old.map_or(true, |o| (o - height).abs() > 0.5) {
            changed();
        }
    });
    log.on_change(move |replaced| {
        // another chat: its text is not what was selected
        if replaced {
            state.borrow_mut().selection = None;
        }
        bump();
    });
}

/// The layout as the UI wants it: per row, with positions inside the row.
fn places(text: &ChatText, marks: &[Rc<VecModel<MarkRect>>], touch: bool, scale: f32) -> (ChatPlaces, Vec<HitArea>) {
    // bitmaps must start on whole physical pixels, or they are resampled and smear
    let snap = |v: f32| (v * scale).round() / scale;
    let geometry = &text.geometry;
    // the row rectangle starts at the list padding
    let pad = PAD;
    let mut blocks: Vec<Vec<DrawnText>> = vec![Vec::new(); geometry.rows.len()];
    let mut row_links: Vec<Vec<LinkRect>> = vec![Vec::new(); geometry.rows.len()];
    let mut areas = Vec::with_capacity(text.blocks.len());
    for (((block, shaped), rect), ranges) in text.blocks.iter().zip(&text.shaped).zip(&geometry.blocks).zip(&text.ranges) {
        areas.push(HitArea { x: rect.x, y: rect.y, w: rect.w, h: rect.h, row: block.row as i32, link: -1 });
        // a link inside the text: one area per line it covers, after (so above) the area of the block
        for (n, &(from, to)) in ranges.iter().enumerate() {
            for (x, y, w, h) in shaped.layout.selection_rects(from, to) {
                areas.push(HitArea { x: rect.x + x, y: rect.y + y, w, h, row: block.row as i32, link: n as i32 });
                let (rx, ry) = (rect.x + x - pad, rect.y + y - geometry.rows[block.row].top); // inside the row
                row_links[block.row].push(LinkRect { x: rx, y: ry, w, h, link: n as i32 });
            }
        }
        blocks[block.row].extend(shaped.tiles.iter().map(|tile| DrawnText {
            img: tile.image.clone(),
            x: snap(rect.x) - pad,
            y: snap(rect.y + tile.top) - snap(geometry.rows[block.row].top),
            w: shaped.width,
            h: tile.height,
            gutter: block.kind == Kind::GutterTime && !touch,
        }));
    }
    let rows: Vec<RowPlace> = geometry
        .rows
        .iter()
        .zip(blocks)
        .zip(marks)
        .zip(row_links)
        .map(|(((r, blocks), marks), links)| RowPlace {
            links: ModelRc::from(Rc::new(VecModel::from(links))),
            marks: ModelRc::from(marks.clone()),
            y: snap(r.top),
            height: r.height,
            body_x: r.body_x - pad,
            body_y: r.body_y - r.top,
            blocks: ModelRc::from(Rc::new(VecModel::from(blocks))),
        })
        .collect();
    (ChatPlaces { height: geometry.height, rows: ModelRc::from(Rc::new(VecModel::from(rows))) }, areas)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat_text::doc::Block;

    #[test]
    fn a_link_gets_a_pointer_area_and_a_row_rect_on_top_of_its_block() {
        if !crate::emoji::render::with(|r| r.has_font()) {
            return; // no fonts on this machine
        }
        let targets: Vec<SharedString> = vec!["https://a.com".into()];
        let msg = crate::ChatMessage {
            text: "see https://a.com now".into(),
            sender: "A".into(),
            time: "10:00".into(),
            link_targets: ModelRc::new(VecModel::from(targets)),
            ..Default::default()
        };
        let mut text = ChatText::default();
        text.layout(&[msg], &Viewport { width: 400.0, scale: 1.0 }, |_| 0.0).expect("lays out");
        let (places, areas) = places(&text, &[Rc::default()], false, 1.0);
        let on_link: Vec<_> = areas.iter().filter(|a| a.link == 0).collect();
        assert_eq!(on_link.len(), 1, "one line");
        let body = &areas[2]; // sender, time, body
        assert!(on_link[0].x > body.x && on_link[0].x + on_link[0].w <= body.x + body.w + 0.5);
        assert!(areas.iter().position(|a| a.link == 0).unwrap() > 2, "after its block, so above it");
        assert_eq!(places.rows.row_data(0).unwrap().links.row_count(), 1);
    }

    #[test]
    fn a_second_publish_keeps_the_pointer_areas() {
        // two layouts before their timers (startup): the second timer has nothing new
        let mut state = State { next_areas: Some(vec![HitArea::default()]), ..Default::default() };
        state.publish();
        state.publish();
        assert_eq!(state.areas.row_count(), 1);
        // a layout with no text does clear them
        state.next_areas = Some(Vec::new());
        state.publish();
        assert_eq!(state.areas.row_count(), 0);
    }

    #[test]
    fn select_all_selects_something_only_when_there_is_text() {
        let mut state = State::default();
        state.select_all();
        assert_eq!(state.selection, None);
        state.text.blocks.push(Block { row: 0, kind: Kind::Body, text: "hi".into() });
        state.select_all();
        assert!(state.selection.is_some_and(|s| !s.is_empty()));
    }
}
