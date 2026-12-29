//! Watches the system clipboard for changes (no polling) and reports whether it holds anything to paste
//! (text, an image or files), so the context menu's Paste item knows its state before the menu opens.
//! Desktop only. Windows and X11 are supported by `clipboard-master`; elsewhere (Wayland) it fails to start,
//! logs a warning and the caller keeps its default (Paste enabled).

use std::io;
#[cfg(not(windows))]
use std::time::Duration;

use clipboard_master::{CallbackResult, ClipboardHandler, Master};

#[cfg(not(windows))]
use crate::clipboard::{self, Clip};

/// Is there anything on the clipboard? Windows says which formats it holds without handing over the data.
#[cfg(windows)]
fn has_content() -> bool {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn IsClipboardFormatAvailable(format: u32) -> i32;
        fn RegisterClipboardFormatW(name: *const u16) -> u32;
    }
    // CF_UNICODETEXT, CF_DIB, CF_DIBV5, CF_HDROP (files); some programs offer an image as "PNG" only
    let png: Vec<u16> = "PNG\0".encode_utf16().collect();
    // SAFETY: `png` is a nul-terminated UTF-16 string that outlives the call; the rest takes plain numbers
    unsafe { [13, 8, 17, 15, RegisterClipboardFormatW(png.as_ptr())].iter().any(|&f| IsClipboardFormatAvailable(f) != 0) }
}

/// Is there anything on the clipboard? A copy can still be held by its owner when the change arrives, so an
/// empty answer is checked once more after a short wait before it is believed.
#[cfg(not(windows))]
fn has_content() -> bool {
    if !matches!(clipboard::read(), Clip::None) {
        return true;
    }
    std::thread::sleep(Duration::from_millis(100));
    !matches!(clipboard::read(), Clip::None)
}

struct Handler<F: Fn(bool)>(F);

impl<F: Fn(bool)> ClipboardHandler for Handler<F> {
    fn on_clipboard_change(&mut self) -> CallbackResult {
        (self.0)(has_content());
        CallbackResult::Next
    }

    fn on_clipboard_error(&mut self, error: io::Error) -> CallbackResult {
        lancer_core::debuglog::warn(format!("clipboard watcher error: {error}"));
        CallbackResult::Next
    }
}

/// Start the watcher on its own thread: `on_change(has_content)` runs once at start and after every change of
/// the clipboard, on that thread (hand the value to the UI thread there). It stops only with the process.
pub fn start(on_change: impl Fn(bool) + Clone + Send + 'static) {
    let spawned = std::thread::Builder::new().name("clipboard-watch".into()).spawn(move || {
        on_change(has_content());
        if let Err(e) = Master::new(Handler(on_change.clone())).run() {
            lancer_core::debuglog::warn(format!("clipboard watcher not running: {e}"));
            on_change(true); // nothing will update the first report: leave Paste enabled
        }
    });
    if let Err(e) = spawned {
        lancer_core::debuglog::warn(format!("clipboard watcher thread not started: {e}"));
    }
}
