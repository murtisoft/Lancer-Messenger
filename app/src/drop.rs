//! The one winit window-event hook (Slint allows a single handler): file drops and number keys.
//!
//! Drag & drop of files from the file manager onto the window: every dropped file is handed to
//! `on_file`, which offers it to the open chat (and says so when it cannot: folders). Desktop only (winit reports the drop; Slint has no API
//! for it), so this needs Slint's `unstable-winit-030` feature (see `Cargo.toml`).

use std::path::PathBuf;

use slint::{
    winit_030::{
        winit::{
            event::WindowEvent,
            keyboard::{KeyCode, PhysicalKey},
        },
        EventResult, WinitWindowAccessor,
    },
    ComponentHandle,
};

use crate::{KeyText, MainWindow};

/// Call `on_file` for every file dropped onto `ui`'s window. One call per file: winit reports a
/// multi-file drop as one event per file. Also keeps `KeyText.digit` current; this runs before Slint
/// handles the same key event.
pub fn install(ui: &MainWindow, on_file: impl Fn(PathBuf) + 'static) {
    let weak = ui.as_weak();
    ui.window().on_winit_window_event(move |_window, event| {
        match event {
            WindowEvent::DroppedFile(path) => on_file(path.clone()),
            WindowEvent::KeyboardInput { event, .. } => {
                if let Some(ui) = weak.upgrade() {
                    ui.global::<KeyText>().set_digit(digit(event.physical_key).into());
                }
            }
            _ => {}
        }
        EventResult::Propagate
    });
}

/// The digit printed on a number-row key, `""` for any other key.
fn digit(key: PhysicalKey) -> &'static str {
    let PhysicalKey::Code(code) = key else { return "" };
    match code {
        KeyCode::Digit0 => "0",
        KeyCode::Digit1 => "1",
        KeyCode::Digit2 => "2",
        KeyCode::Digit3 => "3",
        KeyCode::Digit4 => "4",
        KeyCode::Digit5 => "5",
        KeyCode::Digit6 => "6",
        KeyCode::Digit7 => "7",
        KeyCode::Digit8 => "8",
        KeyCode::Digit9 => "9",
        _ => "",
    }
}
