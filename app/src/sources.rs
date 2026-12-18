//! Glue for the video source picker: the system's sources become the picker's flat row list
//! (group headings + entries), and a click gives back a `VideoSource`.

use lancer_core::video::sources::{list_sources, SourceEntry, SourceKind, VideoSource};
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::{MainWindow, SourceRow};

const GROUPS: [(SourceKind, &str); 3] = [(SourceKind::Camera, "Cameras"), (SourceKind::Monitor, "Screens"), (SourceKind::Window, "Windows")];

/// Headings and entries in display order; a group with no entries has no heading.
pub fn rows_from(entries: &[SourceEntry]) -> Vec<SourceRow> {
    let mut rows = Vec::new();
    for (kind, title) in GROUPS {
        let mut group = entries.iter().filter(|e| e.kind() == kind).peekable();
        if group.peek().is_none() {
            continue;
        }
        rows.push(SourceRow { is_header: true, key: "".into(), name: title.into() });
        rows.extend(group.map(|e| SourceRow { is_header: false, key: e.source.key().into(), name: e.name.as_str().into() }));
    }
    rows
}

/// Ask the system for the current sources and show the picker.
pub fn open_picker(ui: &MainWindow) {
    ui.set_source_rows(ModelRc::new(VecModel::from(rows_from(&list_sources()))));
    ui.set_source_picker_open(true);
}

/// Connect the picker: a click closes it and calls `on_pick`; Cancel just closes it.
pub fn wire(ui: &MainWindow, on_pick: impl Fn(VideoSource) + 'static) {
    let weak = ui.as_weak();
    ui.on_source_picked(move |key| {
        if let Some(ui) = weak.upgrade() {
            ui.set_source_picker_open(false);
        }
        if let Some(source) = VideoSource::from_key(&key) {
            on_pick(source);
        }
    });
    let weak = ui.as_weak();
    ui.on_source_cancel(move || {
        if let Some(ui) = weak.upgrade() {
            ui.set_source_picker_open(false);
        }
    });
}

#[cfg(test)]
mod tests {
    use lancer_core::video::screen::ScreenSource;

    use super::*;

    fn entry(source: VideoSource, name: &str) -> SourceEntry {
        SourceEntry { source, name: name.into() }
    }

    #[test]
    fn groups_in_order_and_empty_groups_have_no_heading() {
        let entries = [
            entry(VideoSource::Screen(ScreenSource::Window(7)), "Notes"),
            entry(VideoSource::Camera(0), "Webcam"),
            entry(VideoSource::Screen(ScreenSource::Window(9)), "Browser"),
        ];
        let rows = rows_from(&entries);
        let shown: Vec<(bool, String)> = rows.iter().map(|r| (r.is_header, r.name.to_string())).collect();
        let expect = [(true, "Cameras"), (false, "Webcam"), (true, "Windows"), (false, "Notes"), (false, "Browser")];
        assert_eq!(shown, expect.map(|(h, n)| (h, n.to_string())));
        assert_eq!(rows[1].key.to_string(), VideoSource::Camera(0).key());
        assert!(rows_from(&[]).is_empty());
    }
}
