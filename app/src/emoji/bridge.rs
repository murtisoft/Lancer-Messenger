//! Connects `EmojiBridge` (Slint) to the message box drawing and editing, and keeps its scale.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use slint::{ComponentHandle, Image, SharedString, Timer, TimerMode};

use super::input::Edit;
use super::layout::TextLayout;
use super::line::{render_line, scroll_to_caret, LineLayout, LineParams};
use super::multiline::render_text;
use super::to_slint;
use crate::{CaretRect, EditState, EmojiBridge, MainWindow, SelRect};

const LINE_FACTOR: f32 = 1.3;

/// The message-box line last drawn: the line callbacks of one frame all ask for the same text.
struct DrawnLine {
    key: (String, u32, u32),
    color: [u8; 3],
    image: Image,
    layout: LineLayout,
}

type LineCache = Rc<RefCell<Option<DrawnLine>>>;

/// Install the message box callbacks and keep `EmojiBridge.scale` in step with the window; the returned
/// timer must stay alive for as long as the window.
pub fn wire(ui: &MainWindow) -> Timer {
    let bridge = ui.global::<EmojiBridge>();
    bridge.set_scale(ui.window().scale_factor());
    crate::assets::install_emoji(ui);

    wire_line(&bridge);
    wire_block(&bridge);

    let timer = Timer::default();
    let weak = ui.as_weak();
    timer.start(TimerMode::Repeated, Duration::from_millis(500), move || {
        let Some(ui) = weak.upgrade() else { return };
        let (bridge, now) = (ui.global::<EmojiBridge>(), ui.window().scale_factor());
        if bridge.get_scale() != now {
            bridge.set_scale(now);
            crate::assets::install_emoji(&ui); // the icons are drawn per scale
        }
    });
    timer
}

/// The image and layout of a message-box line; `color` None accepts whatever colour is cached.
fn fetch(cache: &LineCache, text: &str, font: f32, color: Option<[u8; 3]>, scale: f32) -> Option<(Image, LineLayout)> {
    let key = (text.to_owned(), font.to_bits(), scale.to_bits());
    if let Some(l) = cache.borrow().as_ref() {
        if l.key == key && color.map_or(true, |c| c == l.color) {
            return Some((l.image.clone(), l.layout.clone()));
        }
    }
    let color = color.unwrap_or([255; 3]);
    let params = LineParams { font_px: font, line_factor: LINE_FACTOR, color, scale };
    let (img, layout) = render_line(text, &params)?;
    let image = to_slint(&img);
    *cache.borrow_mut() = Some(DrawnLine { key, color, image: image.clone(), layout: layout.clone() });
    Some((image, layout))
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
        None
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

fn wire_line(bridge: &EmojiBridge) {
    let cache: LineCache = Rc::default();
    let c = cache.clone();
    bridge.on_line_image(move |text: SharedString, font: f32, color: slint::Color, scale: f32| {
        let rgb = [color.red(), color.green(), color.blue()];
        fetch(&c, &text, font, Some(rgb), scale).map(|(i, _)| i).unwrap_or_default()
    });
    let c = cache.clone();
    bridge.on_line_width(move |text: SharedString, font: f32, scale: f32| {
        fetch(&c, &text, font, None, scale).map_or(0.0, |(_, l)| l.width())
    });
    let c = cache.clone();
    bridge.on_line_height(move |text: SharedString, font: f32, scale: f32| {
        fetch(&c, &text, font, None, scale).map_or(0.0, |(_, l)| l.height())
    });
    let c = cache.clone();
    bridge.on_caret_x(move |text: SharedString, byte: i32, font: f32, scale: f32| {
        fetch(&c, &text, font, None, scale).map_or(0.0, |(_, l)| l.caret_x(byte.max(0) as usize))
    });
    let c = cache;
    bridge.on_offset_at(move |text: SharedString, x: f32, font: f32, scale: f32| {
        fetch(&c, &text, font, None, scale).map_or(0, |(_, l)| l.offset_at(&text, x) as i32)
    });
    bridge.on_scroll_to_caret(scroll_to_caret);
    bridge.on_edit(|state: EditState, op: SharedString, arg: SharedString| apply(state, &op, &arg));
}

/// The multi-line message box text last drawn (the callbacks of one frame all ask for the same text).
struct Block {
    key: (String, u32, u32, u32),
    color: [u8; 3],
    image: Image,
    layout: Rc<TextLayout>,
}

type BlockCache = Rc<RefCell<Option<Block>>>;

/// `wrap` is a width in logical pixels; 0 or less means lines never wrap.
fn fetch_block(cache: &BlockCache, text: &str, wrap: f32, font: f32, color: Option<[u8; 3]>, scale: f32) -> Option<(Image, Rc<TextLayout>)> {
    let key = (text.to_owned(), wrap.max(0.0).to_bits(), font.to_bits(), scale.to_bits());
    if let Some(b) = cache.borrow().as_ref() {
        if b.key == key && color.map_or(true, |c| c == b.color) {
            return Some((b.image.clone(), b.layout.clone()));
        }
    }
    let color = color.unwrap_or([255; 3]);
    let params = LineParams { font_px: font, line_factor: LINE_FACTOR, color, scale };
    let (img, layout) = render_text(text, &params, (wrap > 0.0).then_some(wrap))?;
    let (image, layout) = (to_slint(&img), Rc::new(layout));
    *cache.borrow_mut() = Some(Block { key, color, image: image.clone(), layout: layout.clone() });
    Some((image, layout))
}

/// The multi-line geometry callbacks (`emoji/layout.rs`); byte offsets are clamped to the text.
fn wire_block(bridge: &EmojiBridge) {
    let cache: BlockCache = Rc::default();
    let c = cache.clone();
    bridge.on_text_image(move |text: SharedString, wrap: f32, font: f32, color: slint::Color, scale: f32| {
        let rgb = [color.red(), color.green(), color.blue()];
        fetch_block(&c, &text, wrap, font, Some(rgb), scale).map(|(i, _)| i).unwrap_or_default()
    });
    let c = cache.clone();
    bridge.on_text_width(move |text: SharedString, wrap: f32, font: f32, scale: f32| {
        fetch_block(&c, &text, wrap, font, None, scale).map_or(0.0, |(_, l)| l.width())
    });
    let c = cache.clone();
    bridge.on_text_height(move |text: SharedString, wrap: f32, font: f32, scale: f32| {
        fetch_block(&c, &text, wrap, font, None, scale).map_or(0.0, |(_, l)| l.height())
    });
    let c = cache.clone();
    bridge.on_caret_rect(move |text: SharedString, byte: i32, wrap: f32, font: f32, scale: f32| {
        let (x, y, height) = fetch_block(&c, &text, wrap, font, None, scale).map_or((0.0, 0.0, 0.0), |(_, l)| l.caret_rect(byte.max(0) as usize));
        CaretRect { x, y, height }
    });
    let c = cache.clone();
    bridge.on_selection_rects(move |text: SharedString, a: i32, b: i32, wrap: f32, font: f32, scale: f32| {
        let rects = fetch_block(&c, &text, wrap, font, None, scale).map(|(_, l)| l.selection_rects(a.max(0) as usize, b.max(0) as usize)).unwrap_or_default();
        let rects: Vec<SelRect> = rects.into_iter().map(|(x, y, width, height)| SelRect { x, y, width, height }).collect();
        slint::ModelRc::new(slint::VecModel::from(rects))
    });
    let c = cache.clone();
    bridge.on_hit_offset(move |text: SharedString, x: f32, y: f32, wrap: f32, font: f32, scale: f32| {
        fetch_block(&c, &text, wrap, font, None, scale).map_or(0, |(_, l)| l.offset_at(&text, x, y) as i32)
    });
    let c = cache.clone();
    bridge.on_move_vertical(move |text: SharedString, byte: i32, dir: i32, goal_x: f32, wrap: f32, font: f32, scale: f32| {
        let byte = (byte.max(0) as usize).min(text.len());
        fetch_block(&c, &text, wrap, font, None, scale).map_or(byte as i32, |(_, l)| l.vertical(&text, byte, dir, goal_x) as i32)
    });
    let c = cache.clone();
    bridge.on_line_start(move |text: SharedString, byte: i32, wrap: f32, font: f32, scale: f32| {
        let byte = (byte.max(0) as usize).min(text.len());
        fetch_block(&c, &text, wrap, font, None, scale).map_or(0, |(_, l)| l.line_start(byte) as i32)
    });
    let c = cache;
    bridge.on_line_end(move |text: SharedString, byte: i32, wrap: f32, font: f32, scale: f32| {
        let byte = (byte.max(0) as usize).min(text.len());
        fetch_block(&c, &text, wrap, font, None, scale).map_or(text.len() as i32, |(_, l)| l.line_end_of(&text, byte) as i32)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(text: &str, cursor: i32, anchor: i32) -> EditState {
        EditState { text: text.into(), cursor, anchor }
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
