//! Drag & drop of files from the file manager onto the window: every dropped file is handed to
//! `on_file`, which offers it to the open chat. Desktop only (winit reports the drop; Slint has no API
//! for it), so this needs Slint's `unstable-winit-030` feature (see `Cargo.toml`).

use std::path::{Path, PathBuf};

use slint::{
    winit_030::{winit::event::WindowEvent, EventResult, WinitWindowAccessor},
    ComponentHandle,
};

/// Only real files can be sent: folders, links to nothing and the like are skipped.
pub fn is_sendable(path: &Path) -> bool {
    path.is_file()
}

/// Call `on_file` for every file dropped onto `ui`'s window. One call per file: winit reports a
/// multi-file drop as one event per file.
pub fn install<C: ComponentHandle>(ui: &C, on_file: impl Fn(PathBuf) + 'static) {
    ui.window().on_winit_window_event(move |_window, event| {
        if let WindowEvent::DroppedFile(path) = event {
            if is_sendable(path) {
                on_file(path.clone());
            }
        }
        EventResult::Propagate
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_files_are_sendable() {
        let dir = std::env::temp_dir().join(format!("lancer_drop_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.txt");
        std::fs::write(&file, b"x").unwrap();
        assert!(is_sendable(&file));
        assert!(!is_sendable(&dir), "a folder");
        assert!(!is_sendable(&dir.join("missing.txt")));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
