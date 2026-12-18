//! One list of everything that can be sent as video: cameras, monitors, windows. Each entry has a
//! stable key (`cam:0`, `mon:65537`, `win:1234`) that the UI and settings can store, and a readable
//! name. `build_list` is pure (ordering and naming); `list_sources` asks the system.

use std::collections::HashMap;

use super::{
    camera::{list_cameras, CameraEntry},
    screen::{list_screens, ScreenEntry, ScreenSource},
};

/// Longest window title shown in the list (longer ones end with "...").
pub const MAX_NAME_CHARS: usize = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SourceKind {
    Camera,
    Monitor,
    Window,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VideoSource {
    Camera(u32),
    Screen(ScreenSource),
}

impl VideoSource {
    pub fn kind(&self) -> SourceKind {
        match self {
            VideoSource::Camera(_) => SourceKind::Camera,
            VideoSource::Screen(ScreenSource::Monitor(_)) => SourceKind::Monitor,
            VideoSource::Screen(ScreenSource::Window(_)) => SourceKind::Window,
        }
    }

    /// Stable text form: `cam:<index>`, `mon:<id>`, `win:<id>`.
    pub fn key(&self) -> String {
        match self {
            VideoSource::Camera(i) => format!("cam:{i}"),
            VideoSource::Screen(ScreenSource::Monitor(id)) => format!("mon:{id}"),
            VideoSource::Screen(ScreenSource::Window(id)) => format!("win:{id}"),
        }
    }

    pub fn from_key(key: &str) -> Option<VideoSource> {
        let (kind, num) = key.split_once(':')?;
        let n: u32 = num.parse().ok()?;
        match kind {
            "cam" => Some(VideoSource::Camera(n)),
            "mon" => Some(VideoSource::Screen(ScreenSource::Monitor(n))),
            "win" => Some(VideoSource::Screen(ScreenSource::Window(n))),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceEntry {
    pub source: VideoSource,
    pub name: String,
}

impl SourceEntry {
    pub fn kind(&self) -> SourceKind {
        self.source.kind()
    }
}

fn shorten(name: &str) -> String {
    let name = name.trim();
    if name.chars().count() <= MAX_NAME_CHARS {
        return name.to_string();
    }
    let cut: String = name.chars().take(MAX_NAME_CHARS - 3).collect();
    format!("{}...", cut.trim_end())
}

/// Cameras (by index), then monitors (by id, numbered from 1), then windows (by name, then id).
/// Entries whose names come out the same get " (2)", " (3)", ... so the list is unambiguous.
pub fn build_list(cameras: &[CameraEntry], screens: &[ScreenEntry]) -> Vec<SourceEntry> {
    let mut cams: Vec<&CameraEntry> = cameras.iter().collect();
    cams.sort_by_key(|c| c.index);
    let (mut monitors, mut windows) = (Vec::new(), Vec::new());
    for s in screens {
        match s.source {
            ScreenSource::Monitor(id) => monitors.push((id, &s.name)),
            ScreenSource::Window(id) => windows.push((id, &s.name)),
        }
    }
    monitors.sort_by_key(|(id, _)| *id);
    windows.sort_by_key(|(id, name)| (name.to_lowercase(), *id));

    let mut out = Vec::new();
    for c in cams {
        let name = if c.name.trim().is_empty() { format!("Camera {}", c.index) } else { format!("Camera: {}", shorten(&c.name)) };
        out.push(SourceEntry { source: VideoSource::Camera(c.index), name });
    }
    for (n, (id, name)) in monitors.into_iter().enumerate() {
        let label = if name.trim().is_empty() { format!("Screen {}", n + 1) } else { format!("Screen {}: {}", n + 1, shorten(name)) };
        out.push(SourceEntry { source: VideoSource::Screen(ScreenSource::Monitor(id)), name: label });
    }
    for (id, name) in windows {
        out.push(SourceEntry { source: VideoSource::Screen(ScreenSource::Window(id)), name: format!("Window: {}", shorten(name)) });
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

/// What the system offers right now. A backend that fails (no camera driver, no display server)
/// just contributes nothing.
pub fn list_sources() -> Vec<SourceEntry> {
    let cameras = list_cameras().unwrap_or_else(|e| {
        tracing::debug!("no camera list: {e:#}");
        Vec::new()
    });
    let screens = list_screens().unwrap_or_else(|e| {
        tracing::debug!("no screen list: {e:#}");
        Vec::new()
    });
    build_list(&cameras, &screens)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cam(index: u32, name: &str) -> CameraEntry {
        CameraEntry { index, name: name.into() }
    }
    fn mon(id: u32, name: &str) -> ScreenEntry {
        ScreenEntry { source: ScreenSource::Monitor(id), name: name.into() }
    }
    fn win(id: u32, name: &str) -> ScreenEntry {
        ScreenEntry { source: ScreenSource::Window(id), name: name.into() }
    }
    fn names(list: &[SourceEntry]) -> Vec<&str> {
        list.iter().map(|e| e.name.as_str()).collect()
    }

    #[test]
    fn groups_come_in_order_cameras_screens_windows() {
        let list = build_list(&[cam(0, "Cam")], &[win(5, "Notes"), mon(1, "Main")]);
        let kinds: Vec<_> = list.iter().map(|e| e.kind()).collect();
        assert_eq!(kinds, vec![SourceKind::Camera, SourceKind::Monitor, SourceKind::Window]);
    }

    #[test]
    fn each_group_is_sorted_and_independent_of_the_input_order() {
        let cams = [cam(2, "C"), cam(0, "A"), cam(1, "B")];
        let screens = [win(9, "zebra"), mon(30, "Right"), win(4, "Apple"), mon(10, "Left"), win(3, "apple")];
        let list = build_list(&cams, &screens);
        assert_eq!(names(&list), vec![
            "Camera: A", "Camera: B", "Camera: C",
            "Screen 1: Left", "Screen 2: Right",
            "Window: apple", "Window: Apple", "Window: zebra",
        ]);
        let (mut rc, mut rs) = (cams.to_vec(), screens.to_vec());
        rc.reverse();
        rs.reverse();
        assert_eq!(build_list(&rc, &rs), list, "same list however the system orders them");
    }

    #[test]
    fn names_have_a_readable_fallback() {
        let list = build_list(&[cam(3, "  ")], &[mon(1, "A"), mon(2, "")]);
        assert_eq!(names(&list), vec!["Camera 3", "Screen 1: A", "Screen 2"]);
    }

    #[test]
    fn long_names_are_cut_by_characters_not_bytes() {
        let exact = "x".repeat(MAX_NAME_CHARS);
        assert_eq!(shorten(&exact), exact);
        let long = "é".repeat(100);
        let cut = shorten(&long);
        assert_eq!(cut.chars().count(), MAX_NAME_CHARS);
        assert!(cut.ends_with("..."));
        assert_eq!(shorten("  padded  "), "padded");
        let list = build_list(&[], &[win(1, &long)]);
        assert!(list[0].name.starts_with("Window: ") && list[0].name.chars().count() == "Window: ".len() + MAX_NAME_CHARS);
    }

    #[test]
    fn equal_names_get_numbers() {
        let list = build_list(&[cam(0, "Webcam"), cam(1, "Webcam")], &[win(1, "Doc"), win(2, "Doc"), win(3, "Doc")]);
        assert_eq!(names(&list), vec!["Camera: Webcam", "Camera: Webcam (2)", "Window: Doc", "Window: Doc (2)", "Window: Doc (3)"]);
    }

    #[test]
    fn nothing_in_nothing_out() {
        assert!(build_list(&[], &[]).is_empty());
    }

    #[test]
    fn keys_are_stable_text_and_round_trip() {
        let sources = [
            (VideoSource::Camera(0), "cam:0"),
            (VideoSource::Screen(ScreenSource::Monitor(65537)), "mon:65537"),
            (VideoSource::Screen(ScreenSource::Window(1234)), "win:1234"),
        ];
        for (source, key) in sources {
            assert_eq!(source.key(), key);
            assert_eq!(VideoSource::from_key(key), Some(source));
        }
        for bad in ["", "cam", "cam:", "cam:x", "cam:-1", "foo:1", "cam:1:2", ":1", "CAM:1"] {
            assert_eq!(VideoSource::from_key(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn entries_keep_their_source() {
        let list = build_list(&[cam(4, "C")], &[mon(8, "M"), win(2, "W")]);
        let keys: Vec<_> = list.iter().map(|e| e.source.key()).collect();
        assert_eq!(keys, vec!["cam:4", "mon:8", "win:2"]);
    }
}
