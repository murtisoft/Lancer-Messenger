//! The list of input devices for the settings page, and the watcher that notices plugging and
//! unplugging. cpal only knows "the default device", so the list always starts with the fixed entry
//! `DEFAULT_ENTRY` (which means "whatever the system default is"); the other entries are real device
//! names. An empty list besides the default entry is fine: a call without a microphone is listen-only.

#[cfg(not(target_os = "android"))]
use super::mic::input_device_names;

/// First entry of every device list: use the system default.
pub const DEFAULT_ENTRY: &str = "Default communication device";

/// `DEFAULT_ENTRY` followed by the device names (duplicates and empty names left out, order kept). Pure.
pub fn with_default_entry(names: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut list = vec![DEFAULT_ENTRY.to_string()];
    for n in names {
        if !n.is_empty() && !list.contains(&n) {
            list.push(n);
        }
    }
    list
}

/// The entries now: the default one and every input device cpal can see.
pub fn list_input_devices() -> Vec<String> {
    // Android (oboe) only offers the system default: always use it, nothing to pick
    #[cfg(target_os = "android")]
    return with_default_entry(std::iter::empty());
    #[cfg(not(target_os = "android"))]
    with_default_entry(input_device_names())
}

/// Index in `list` of the saved device; a missing or unknown one falls back to the default entry (0). Pure.
pub fn selection(saved: Option<&str>, list: &[String]) -> usize {
    saved.and_then(|s| list.iter().position(|d| d == s)).unwrap_or(0)
}

/// What to ask the audio code to open for the entry `name`: `None` = the system default. Pure.
pub fn wanted_device(name: &str) -> Option<String> {
    (name != DEFAULT_ENTRY && !name.is_empty()).then(|| name.to_string())
}

/// The device list changed (plugged or unplugged since the last look).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DevicesChanged {
    /// The whole list now (starts with the default entry).
    pub list: Vec<String>,
    pub added: Vec<String>,
    pub removed: Vec<String>,
}

/// Remembers the last list; call `poll` every ~2 s.
#[derive(Debug)]
pub struct DeviceWatcher {
    last: Vec<String>,
}

impl DeviceWatcher {
    /// Starts from the current devices.
    pub fn new() -> DeviceWatcher {
        DeviceWatcher { last: list_input_devices() }
    }

    /// The list as of the last look.
    pub fn list(&self) -> &[String] {
        &self.last
    }

    /// Look at the devices now; `Some` only when something changed.
    pub fn poll(&mut self) -> Option<DevicesChanged> {
        self.update(list_input_devices())
    }

    /// Like `poll` with the current list given (pure).
    pub fn update(&mut self, current: Vec<String>) -> Option<DevicesChanged> {
        if current == self.last {
            return None;
        }
        let added = current.iter().filter(|d| !self.last.contains(d)).cloned().collect();
        let removed = self.last.iter().filter(|d| !current.contains(d)).cloned().collect();
        self.last = current.clone();
        Some(DevicesChanged { list: current, added, removed })
    }

    /// Test helper: a watcher that starts from `list`.
    #[cfg(test)]
    pub fn with_list(list: Vec<String>) -> DeviceWatcher {
        DeviceWatcher { last: list }
    }
}

impl Default for DeviceWatcher {
    fn default() -> Self {
        DeviceWatcher::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn the_default_entry_comes_first_and_junk_is_dropped() {
        let list = with_default_entry(s(&["Mic B", "", "Mic A", "Mic B"]));
        assert_eq!(list, s(&[DEFAULT_ENTRY, "Mic B", "Mic A"]), "order kept, duplicates and empty names gone");
        assert_eq!(with_default_entry(Vec::new()), s(&[DEFAULT_ENTRY]), "no devices at all is a valid list");
    }

    #[test]
    fn a_missing_saved_device_falls_back_to_the_default_entry() {
        let list = s(&[DEFAULT_ENTRY, "Mic A", "Mic B"]);
        assert_eq!(selection(Some("Mic B"), &list), 2);
        assert_eq!(selection(Some("Unplugged"), &list), 0);
        assert_eq!(selection(None, &list), 0);
        assert_eq!(selection(Some("x"), &[]), 0);
    }

    #[test]
    fn the_default_entry_asks_for_the_system_default() {
        assert_eq!(wanted_device(DEFAULT_ENTRY), None);
        assert_eq!(wanted_device(""), None);
        assert_eq!(wanted_device("Mic A").as_deref(), Some("Mic A"));
    }

    #[test]
    fn the_watcher_reports_only_real_changes() {
        let mut w = DeviceWatcher::with_list(s(&[DEFAULT_ENTRY, "A", "B"]));
        assert_eq!(w.update(s(&[DEFAULT_ENTRY, "A", "B"])), None);
        let ch = w.update(s(&[DEFAULT_ENTRY, "B", "C"])).expect("changed");
        assert_eq!(ch.added, s(&["C"]));
        assert_eq!(ch.removed, s(&["A"]));
        assert_eq!(ch.list, s(&[DEFAULT_ENTRY, "B", "C"]));
        assert_eq!(w.list(), &s(&[DEFAULT_ENTRY, "B", "C"])[..], "the new list is remembered");
        assert_eq!(w.update(s(&[DEFAULT_ENTRY, "B", "C"])), None);
    }

    #[test]
    fn unplugging_everything_leaves_the_default_entry() {
        let mut w = DeviceWatcher::with_list(s(&[DEFAULT_ENTRY, "A"]));
        let ch = w.update(s(&[DEFAULT_ENTRY])).expect("changed");
        assert_eq!((ch.added.len(), ch.removed), (0, s(&["A"])));
        assert_eq!(selection(Some("A"), &ch.list), 0, "the chosen device is gone: the default entry shows");
    }
}
