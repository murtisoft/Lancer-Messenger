//! Connects `EmojiBridge` (Slint) to the message box drawing and editing, and keeps its scale.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use slint::{ComponentHandle, Image, ModelRc, SharedString, Timer, TimerMode, VecModel};
use unicode_segmentation::UnicodeSegmentation;

use super::input::Edit;
use super::layout::TextLayout;
use super::line::LineParams;
use super::multiline::{layout_text, render_tiles};
use super::to_slint;
use crate::{CaretRect, EditState, EmojiBridge, MainWindow, SelRect};

const LINE_FACTOR: f32 = 1.3;

/// Install the message box callbacks and keep `EmojiBridge.scale` in step with the window; the returned
/// timer must stay alive for as long as the window.
pub fn wire(ui: &MainWindow) -> Timer {
    let bridge = ui.global::<EmojiBridge>();
    bridge.set_scale(ui.window().scale_factor());
    crate::assets::install_emoji(ui);

    wire_edit(&bridge);
    wire_block(&bridge);

    let timer = Timer::default();
    let weak = ui.as_weak();
    timer.start(TimerMode::Repeated, Duration::from_millis(500), move || {
        let Some(ui) = weak.upgrade() else { return };
        let (bridge, now) = (ui.global::<EmojiBridge>(), ui.window().scale_factor());
        if bridge.get_scale() != now {
            bridge.set_scale(now);
            crate::assets::install_emoji(&ui); // the icons are drawn per scale
            super::picker::rescale(now);
        }
    });
    timer
}

/// Text clipboard of the message box (desktop only). One long-lived handle: on X11 the copied text is
/// served by it, and would vanish with a handle dropped right after the copy.
#[cfg(not(target_os = "android"))]
pub(crate) mod clip {
    use std::cell::RefCell;

    thread_local! { static KEPT: RefCell<Option<arboard::Clipboard>> = const { RefCell::new(None) }; }

    fn with<R>(f: impl FnOnce(&mut arboard::Clipboard) -> Option<R>) -> Option<R> {
        KEPT.with(|k| {
            let mut k = k.borrow_mut();
            if k.is_none() {
                *k = arboard::Clipboard::new().ok();
            }
            k.as_mut().and_then(f)
        })
    }

    pub fn get() -> Option<String> {
        with(|c| c.get_text().ok()).filter(|t| !t.is_empty())
    }

    pub fn set(text: &str) {
        let _ = with(|c| c.set_text(text.to_owned()).ok());
    }
}

#[cfg(target_os = "android")]
pub(crate) mod clip {
    pub fn get() -> Option<String> {
        let found = crate::platform::jni::call_string("pasteText").unwrap_or_else(|e| {
            eprintln!("paste from clipboard failed: {e}");
            None
        });
        found.filter(|t| !t.is_empty())
    }

    pub fn set(text: &str) {
        if let Err(e) = crate::platform::jni::call_with_string("copyText", text) {
            eprintln!("copy to clipboard failed: {e}");
        }
    }
}

/// Put the selection (if any) on the clipboard.
fn copy(e: &Edit) {
    if e.selection().is_some() {
        clip::set(e.selected_text());
    }
}

/// The bytes a double click at `pos` selects: the word, emoji or run of spaces there. A click just
/// after a word (its last letter's right half) takes the word.
fn word_at(text: &str, pos: usize) -> (usize, usize) {
    let blank = |w: &str| w.trim().is_empty();
    let mut before: Option<(usize, &str)> = None;
    for (start, word) in text.split_word_bound_indices() {
        if pos < start + word.len() {
            return match before {
                Some((s, w)) if pos == start && blank(word) && !blank(w) => (s, start),
                _ => (start, start + word.len()),
            };
        }
        before = Some((start, word));
    }
    before.map_or((0, 0), |(s, w)| (s, s + w.len()))
}

/// Edit `state` with one operation of the message box (see `EmojiBridge.edit`).
fn apply(state: EditState, op: &str, arg: &str) -> EditState {
    let mut e = Edit::new();
    e.set_text(&state.text);
    let n = e.text().len();
    e.set_cursor((state.anchor.max(0) as usize).min(n), false);
    e.set_cursor((state.cursor.max(0) as usize).min(n), true);
    let select = arg == "shift";
    match op {
        "insert" => e.insert(arg),
        "backspace" => e.backspace(),
        "delete" => e.delete(),
        "word-backspace" => e.delete_word_left(),
        "word-delete" => e.delete_word_right(),
        "left" => e.move_left(select),
        "right" => e.move_right(select),
        "word-left" => e.word_left(select),
        "word-right" => e.word_right(select),
        "home" => e.home(select),
        "end" => e.end(select),
        "select-all" => e.select_all(),
        "select-word" => {
            let (start, end) = word_at(e.text(), e.cursor());
            e.set_cursor(start, false);
            e.set_cursor(end, true);
        }
        "copy" => copy(&e),
        "cut" => {
            copy(&e);
            e.cut();
        }
        "paste" => {
            if let Some(t) = clip::get() {
                e.insert(&t);
            }
        }
        _ => {}
    }
    EditState { text: e.text().into(), cursor: e.cursor() as i32, anchor: e.anchor() as i32 }
}

const MAX_UNDO: usize = 100;

struct Step {
    before: EditState,
    after: EditState,
}

/// Undo history of the message box. The text can also change behind its back, so a step is only
/// used when the current text is the one that step left.
#[derive(Default)]
struct History {
    undo: Vec<Step>,
    redo: Vec<Step>,
    typing: bool, // the last step was typed, so the next typed character joins it
}

impl History {
    fn record(&mut self, before: EditState, after: EditState, typed: bool) {
        if before.text == after.text {
            self.typing = false; // the caret moved: start a new step
            return;
        }
        if self.undo.last().is_some_and(|s| s.after.text != before.text) {
            self.undo.clear();
        }
        self.redo.clear();
        match self.undo.last_mut() {
            Some(s) if typed && self.typing && s.after.cursor == before.cursor && before.cursor == before.anchor => s.after = after,
            _ => {
                self.undo.push(Step { before, after });
                if self.undo.len() > MAX_UNDO {
                    self.undo.remove(0);
                }
            }
        }
        self.typing = typed;
    }

    fn undo(&mut self, now: EditState) -> EditState {
        self.typing = false;
        match self.undo.pop() {
            Some(s) if s.after.text == now.text => {
                let state = s.before.clone();
                self.redo.push(s);
                state
            }
            _ => {
                self.undo.clear();
                now
            }
        }
    }

    fn redo(&mut self, now: EditState) -> EditState {
        self.typing = false;
        match self.redo.pop() {
            Some(s) if s.before.text == now.text => {
                let state = s.after.clone();
                self.undo.push(s);
                state
            }
            _ => {
                self.redo.clear();
                now
            }
        }
    }
}

/// `apply` plus the operations on the history: `undo`, `redo` and `reset` (forget it).
fn edit(history: &mut History, state: EditState, op: &str, arg: &str) -> EditState {
    // `commit` is the text of the input proxy: empty when its space was deleted, else the space and what was typed
    let (op, arg) = match op {
        "commit" if arg.is_empty() => ("backspace", ""),
        "commit" => ("insert", arg.strip_prefix(' ').unwrap_or(arg)),
        _ => (op, arg),
    };
    match op {
        "undo" => history.undo(state),
        "redo" => history.redo(state),
        "reset" => {
            *history = History::default();
            state
        }
        _ => {
            let after = apply(state.clone(), op, arg);
            let typed = op == "insert" && arg.chars().count() == 1 && !arg.trim().is_empty();
            history.record(state, after.clone(), typed);
            after
        }
    }
}

fn wire_edit(bridge: &EmojiBridge) {
    let history = RefCell::new(History::default());
    bridge.on_edit(move |state: EditState, op: SharedString, arg: SharedString| edit(&mut history.borrow_mut(), state, &op, &arg));
}

/// The multi-line message box text last measured (the callbacks of one frame all ask for the same
/// text), and its bitmap tiles once they were asked for.
struct Block {
    key: (String, u32, u32, u32),
    layout: Rc<TextLayout>,
    tiles: Option<([u8; 3], ModelRc<Image>)>,
}

type BlockCache = Rc<RefCell<Option<Block>>>;

fn block_key(text: &str, wrap: f32, font: f32, scale: f32) -> (String, u32, u32, u32) {
    (text.to_owned(), wrap.max(0.0).to_bits(), font.to_bits(), scale.to_bits())
}

fn block_params(font: f32, color: [u8; 3], scale: f32) -> LineParams {
    LineParams { font_px: font, line_factor: LINE_FACTOR, color, scale }
}

/// The geometry only, so nothing is painted. `wrap` is a width in logical pixels; 0 or less means
/// lines never wrap.
fn fetch_layout(cache: &BlockCache, text: &str, wrap: f32, font: f32, scale: f32) -> Option<Rc<TextLayout>> {
    let key = block_key(text, wrap, font, scale);
    if let Some(b) = cache.borrow().as_ref().filter(|b| b.key == key) {
        return Some(b.layout.clone());
    }
    let layout = Rc::new(layout_text(text, &block_params(font, [255; 3], scale), (wrap > 0.0).then_some(wrap))?);
    *cache.borrow_mut() = Some(Block { key, layout: layout.clone(), tiles: None });
    Some(layout)
}

/// The bitmap in `color` as tiles of `TILE_H` pixels, top to bottom; `wrap` as in `fetch_layout`.
fn fetch_tiles(cache: &BlockCache, text: &str, wrap: f32, font: f32, color: [u8; 3], scale: f32) -> Option<ModelRc<Image>> {
    let key = block_key(text, wrap, font, scale);
    if let Some((c, tiles)) = cache.borrow().as_ref().filter(|b| b.key == key).and_then(|b| b.tiles.as_ref()) {
        if *c == color {
            return Some(tiles.clone());
        }
    }
    let (images, layout) = render_tiles(text, &block_params(font, color, scale), (wrap > 0.0).then_some(wrap), false, &[])?;
    let tiles = ModelRc::new(VecModel::from(images.iter().map(to_slint).collect::<Vec<_>>()));
    *cache.borrow_mut() = Some(Block { key, layout: Rc::new(layout), tiles: Some((color, tiles.clone())) });
    Some(tiles)
}

/// The multi-line geometry callbacks (`emoji/layout.rs`); byte offsets are clamped to the text.
fn wire_block(bridge: &EmojiBridge) {
    let cache: BlockCache = Rc::default();
    let c = cache.clone();
    bridge.on_text_tiles(move |text: SharedString, wrap: f32, font: f32, color: slint::Color, scale: f32| {
        let rgb = [color.red(), color.green(), color.blue()];
        fetch_tiles(&c, &text, wrap, font, rgb, scale).unwrap_or_default()
    });
    let c = cache.clone();
    bridge.on_text_width(move |text: SharedString, wrap: f32, font: f32, scale: f32| {
        fetch_layout(&c, &text, wrap, font, scale).map_or(0.0, |l| l.width())
    });
    let c = cache.clone();
    bridge.on_text_height(move |text: SharedString, wrap: f32, font: f32, scale: f32| {
        fetch_layout(&c, &text, wrap, font, scale).map_or(0.0, |l| l.height())
    });
    let c = cache.clone();
    bridge.on_caret_rect(move |text: SharedString, byte: i32, wrap: f32, font: f32, scale: f32| {
        let (x, y, height) = fetch_layout(&c, &text, wrap, font, scale).map_or((0.0, 0.0, 0.0), |l| l.caret_rect(byte.max(0) as usize));
        CaretRect { x, y, height }
    });
    let c = cache.clone();
    bridge.on_selection_rects(move |text: SharedString, a: i32, b: i32, wrap: f32, font: f32, scale: f32| {
        let rects = fetch_layout(&c, &text, wrap, font, scale).map(|l| l.selection_rects(a.max(0) as usize, b.max(0) as usize)).unwrap_or_default();
        let rects: Vec<SelRect> = rects.into_iter().map(|(x, y, width, height)| SelRect { x, y, width, height }).collect();
        slint::ModelRc::new(slint::VecModel::from(rects))
    });
    let c = cache.clone();
    bridge.on_hit_offset(move |text: SharedString, x: f32, y: f32, wrap: f32, font: f32, scale: f32| {
        fetch_layout(&c, &text, wrap, font, scale).map_or(0, |l| l.offset_at(&text, x, y) as i32)
    });
    let c = cache.clone();
    bridge.on_move_vertical(move |text: SharedString, byte: i32, dir: i32, goal_x: f32, wrap: f32, font: f32, scale: f32| {
        let byte = (byte.max(0) as usize).min(text.len());
        fetch_layout(&c, &text, wrap, font, scale).map_or(byte as i32, |l| l.vertical(&text, byte, dir, goal_x) as i32)
    });
    let c = cache.clone();
    bridge.on_line_start(move |text: SharedString, byte: i32, wrap: f32, font: f32, scale: f32| {
        let byte = (byte.max(0) as usize).min(text.len());
        fetch_layout(&c, &text, wrap, font, scale).map_or(0, |l| l.line_start(byte) as i32)
    });
    let c = cache;
    bridge.on_line_end(move |text: SharedString, byte: i32, wrap: f32, font: f32, scale: f32| {
        let byte = (byte.max(0) as usize).min(text.len());
        fetch_layout(&c, &text, wrap, font, scale).map_or(text.len() as i32, |l| l.line_end_of(&text, byte) as i32)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(text: &str, cursor: i32, anchor: i32) -> EditState {
        EditState { text: text.into(), cursor, anchor }
    }

    #[test]
    fn undo_removes_typed_text_in_one_step_and_redo_restores_it() {
        let mut h = History::default();
        let a = edit(&mut h, state("", 0, 0), "insert", "a");
        let ab = edit(&mut h, a, "insert", "b");
        let undone = edit(&mut h, ab, "undo", "");
        assert_eq!(undone.text.as_str(), "");
        assert_eq!(edit(&mut h, undone, "redo", "").text.as_str(), "ab");
    }

    #[test]
    fn insert_puts_the_caret_after_the_text() {
        let s = apply(state("ab", 1, 1), "insert", "x");
        assert_eq!((s.text.as_str(), s.cursor, s.anchor), ("axb", 2, 2));
    }

    #[test]
    fn backspace_removes_a_whole_emoji() {
        let s = apply(state("a😀", 5, 5), "backspace", "");
        assert_eq!((s.text.as_str(), s.cursor), ("a", 1));
    }

    #[test]
    fn shift_left_selects() {
        let s = apply(state("ab", 2, 2), "left", "shift");
        assert_eq!((s.cursor, s.anchor), (1, 2));
    }

    #[test]
    fn double_click_selects_the_word_under_or_before_the_caret() {
        assert_eq!(word_at("one two", 5), (4, 7));
        assert_eq!(word_at("one two", 3), (0, 3));
        assert_eq!(word_at("one two", 7), (4, 7));
    }

    #[test]
    fn an_out_of_range_caret_is_clamped() {
        let s = apply(state("ab", 99, 99), "backspace", "");
        assert_eq!((s.text.as_str(), s.cursor), ("a", 1));
    }

    #[test]
    fn word_backspace_and_word_delete_cut_a_word() {
        let s = apply(state("one two", 7, 7), "word-backspace", "");
        assert_eq!((s.text.as_str(), s.cursor, s.anchor), ("one ", 4, 4));
        let s = apply(state("one two", 0, 0), "word-delete", "");
        assert_eq!((s.text.as_str(), s.cursor, s.anchor), (" two", 0, 0));
    }
}
