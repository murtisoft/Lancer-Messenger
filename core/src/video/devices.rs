//! The video source list of the settings page: `Still image` (a black 720p picture with the user's
//! avatar centred; the default and always there), `Desktop 1..n`, then the webcams. Windows are not
//! listed here (they belong to the picker of `sources.rs`). `build_device_list` is pure; the
//! `SourceWatcher` notices plugged and unplugged screens and cameras (call `poll` about every 2 s).
//! Fallback rule as for the microphone: a wanted source that is gone shows (and uses) `Still image`.

use std::collections::HashMap;

use super::{
    camera::{list_cameras, CameraEntry},
    screen::{list_monitors, ScreenEntry, ScreenSource},
    sources::VideoSource,
};

/// Name and stable key of the first entry.
pub const STILL_NAME: &str = "Still image";
pub const STILL_KEY: &str = "still";

/// What a list entry stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Choice {
    /// Black 720p picture with the avatar in the middle (no capture device needed).
    Still,
    Source(VideoSource),
}

impl Choice {
    /// `still`, or the key of the source (`cam:0`, `mon:65537`).
    pub fn key(&self) -> String {
        match self {
            Choice::Still => STILL_KEY.to_string(),
            Choice::Source(s) => s.key(),
        }
    }

    pub fn from_key(key: &str) -> Option<Choice> {
        if key == STILL_KEY {
            return Some(Choice::Still);
        }
        VideoSource::from_key(key).filter(|s| !matches!(s, VideoSource::Screen(ScreenSource::Window(_)))).map(Choice::Source)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceEntry {
    pub choice: Choice,
    pub name: String,
}

/// `Still image`, monitors as `Desktop 1..n` (in the given order), then cameras by index (their own name, or
/// `Camera <n>`). Equal names get " (2)", " (3)". Windows in `screens` are ignored. Pure.
pub fn build_device_list(cameras: &[CameraEntry], screens: &[ScreenEntry]) -> Vec<DeviceEntry> {
    // monitors keep the order the system code gave them (display number / position), duplicates dropped
    let mut monitors: Vec<u32> = Vec::new();
    for s in screens {
        if let ScreenSource::Monitor(id) = s.source {
            if !monitors.contains(&id) {
                monitors.push(id);
            }
        }
    }
    let mut cams: Vec<&CameraEntry> = cameras.iter().collect();
    cams.sort_by_key(|c| c.index);

    let mut out = vec![DeviceEntry { choice: Choice::Still, name: STILL_NAME.to_string() }];
    for (n, id) in monitors.into_iter().enumerate() {
        out.push(DeviceEntry { choice: Choice::Source(VideoSource::Screen(ScreenSource::Monitor(id))), name: format!("Desktop {}", n + 1) });
    }
    for c in cams {
        let name = if c.name.trim().is_empty() { format!("Camera {}", c.index) } else { c.name.trim().to_string() };
        out.push(DeviceEntry { choice: Choice::Source(VideoSource::Camera(c.index)), name });
    }
    let mut seen: HashMap<String, u32> = HashMap::new();
    for e in &mut out {
        let count = seen.entry(e.name.clone()).or_insert(0);
        *count += 1;
        if *count > 1 {
            e.name = format!("{} ({count})", e.name);
        }
    }
    out
}

/// What the system offers now (a backend that fails contributes nothing).
pub fn list_devices() -> Vec<DeviceEntry> {
    let cameras = list_cameras().unwrap_or_else(|e| {
        tracing::debug!("no camera list: {e:#}");
        Vec::new()
    });
    let screens = list_monitors().unwrap_or_else(|e| {
        tracing::debug!("no screen list: {e:#}");
        Vec::new()
    });
    build_device_list(&cameras, &screens)
}

/// Index in `list` of the saved choice; a missing or unknown one falls back to `Still image` (0). Pure.
pub fn selection(saved: Option<Choice>, list: &[DeviceEntry]) -> usize {
    saved.and_then(|c| list.iter().position(|e| e.choice == c)).unwrap_or(0)
}

/// What is really used for the saved choice: itself when listed, else `Still`. Pure.
pub fn effective(saved: Option<Choice>, list: &[DeviceEntry]) -> Choice {
    list[selection(saved, list)].choice
}

/// The list changed since the last look.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourcesChanged {
    /// The whole list now (starts with `Still image`).
    pub list: Vec<DeviceEntry>,
    pub added: Vec<DeviceEntry>,
    pub removed: Vec<DeviceEntry>,
}

/// Remembers the last list; call `poll` every ~2 s (listing cameras can take a moment).
#[derive(Debug)]
pub struct SourceWatcher {
    last: Vec<DeviceEntry>,
}

impl SourceWatcher {
    pub fn new() -> SourceWatcher {
        SourceWatcher { last: list_devices() }
    }

    /// The list as of the last look.
    pub fn list(&self) -> &[DeviceEntry] {
        &self.last
    }

    /// Look at the system now; `Some` only when something changed.
    pub fn poll(&mut self) -> Option<SourcesChanged> {
        self.update(list_devices())
    }

    /// Like `poll` with the current list given (pure).
    pub fn update(&mut self, current: Vec<DeviceEntry>) -> Option<SourcesChanged> {
        if current == self.last {
            return None;
        }
        let added = current.iter().filter(|e| !self.last.contains(e)).cloned().collect();
        let removed = self.last.iter().filter(|e| !current.contains(e)).cloned().collect();
        self.last = current.clone();
        Some(SourcesChanged { list: current, added, removed })
    }

    /// A watcher that starts from `list` (no system query; the first `update` fills it in).
    pub fn from_list(list: Vec<DeviceEntry>) -> SourceWatcher {
        SourceWatcher { last: list }
    }
}

impl Default for SourceWatcher {
    fn default() -> Self {
        SourceWatcher::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cam(index: u32, name: &str) -> CameraEntry {
        CameraEntry { index, name: name.into() }
    }
    fn mon(id: u32) -> ScreenEntry {
        ScreenEntry { source: ScreenSource::Monitor(id), name: format!("m{id}") }
    }
    fn win(id: u32) -> ScreenEntry {
        ScreenEntry { source: ScreenSource::Window(id), name: "w".into() }
    }
    fn names(list: &[DeviceEntry]) -> Vec<&str> {
        list.iter().map(|e| e.name.as_str()).collect()
    }

    #[test]
    fn still_image_is_always_first_even_with_nothing_else() {
        let list = build_device_list(&[], &[]);
        assert_eq!(names(&list), vec![STILL_NAME]);
        assert_eq!(list[0].choice, Choice::Still);
    }

    #[test]
    fn order_is_still_then_desktops_then_webcams_and_windows_are_left_out() {
        let list = build_device_list(&[cam(1, "Cam B"), cam(0, "Cam A")], &[win(7), mon(5), mon(6), win(8)]);
        assert_eq!(names(&list), vec!["Still image", "Desktop 1", "Desktop 2", "Cam A", "Cam B"]);
        assert_eq!(list[1].choice, Choice::Source(VideoSource::Screen(ScreenSource::Monitor(5))));
        assert_eq!(list[3].choice, Choice::Source(VideoSource::Camera(0)), "cameras are sorted by index");
    }

    #[test]
    fn desktops_keep_the_order_the_system_code_gave() {
        let list = build_device_list(&[], &[mon(30), mon(10), mon(30)]);
        assert_eq!(names(&list), vec!["Still image", "Desktop 1", "Desktop 2"], "the repeated id is dropped");
        assert_eq!(list[1].choice, Choice::Source(VideoSource::Screen(ScreenSource::Monitor(30))), "not sorted by id");
        assert_eq!(list[2].choice, Choice::Source(VideoSource::Screen(ScreenSource::Monitor(10))));
    }

    #[test]
    fn camera_names_have_fallbacks_and_equal_names_are_numbered() {
        let list = build_device_list(&[cam(3, "  "), cam(4, " Webcam "), cam(5, "Webcam")], &[]);
        assert_eq!(names(&list), vec!["Still image", "Camera 3", "Webcam", "Webcam (2)"]);
    }

    #[test]
    fn keys_round_trip_and_windows_are_refused() {
        let all = [Choice::Still, Choice::Source(VideoSource::Camera(2)), Choice::Source(VideoSource::Screen(ScreenSource::Monitor(65537)))];
        for c in all {
            assert_eq!(Choice::from_key(&c.key()), Some(c), "{c:?}");
        }
        assert_eq!(Choice::Still.key(), "still");
        for bad in ["", "win:5", "cam", "cam:x", "STILL", "still:1"] {
            assert_eq!(Choice::from_key(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_missing_choice_falls_back_to_the_still_image() {
        let list = build_device_list(&[cam(0, "Cam")], &[mon(1)]);
        let camera = Choice::Source(VideoSource::Camera(0));
        assert_eq!(selection(Some(camera), &list), 2);
        assert_eq!(effective(Some(camera), &list), camera);
        let gone = Choice::Source(VideoSource::Camera(9));
        assert_eq!(selection(Some(gone), &list), 0);
        assert_eq!(effective(Some(gone), &list), Choice::Still);
        assert_eq!(selection(None, &list), 0);
        assert_eq!(effective(Some(camera), &build_device_list(&[], &[])), Choice::Still, "unplugged: still image");
    }

    #[test]
    fn the_watcher_reports_plugging_and_unplugging() {
        let start = build_device_list(&[cam(0, "Cam")], &[mon(1)]);
        let mut w = SourceWatcher::from_list(start.clone());
        assert_eq!(w.update(start.clone()), None);
        let plugged = build_device_list(&[cam(0, "Cam"), cam(1, "USB")], &[mon(1)]);
        let ch = w.update(plugged.clone()).expect("changed");
        assert_eq!(names(&ch.added), vec!["USB"]);
        assert!(ch.removed.is_empty());
        assert_eq!(ch.list, plugged);
        let ch = w.update(start).expect("changed");
        assert_eq!(names(&ch.removed), vec!["USB"]);
        assert!(ch.added.is_empty());
        assert_eq!(w.list().len(), 3);
    }

    #[test]
    fn a_new_first_desktop_shifts_the_numbers() {
        let mut w = SourceWatcher::from_list(build_device_list(&[], &[mon(2)]));
        let ch = w.update(build_device_list(&[], &[mon(1), mon(2)])).expect("changed");
        assert_eq!(names(&ch.list), vec!["Still image", "Desktop 1", "Desktop 2"]);
        assert_eq!((ch.added.len(), ch.removed.len()), (2, 1), "monitor 2 is now \"Desktop 2\"; its old entry went");
    }
}
