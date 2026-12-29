//! The three keybinds (toggle microphone, toggle speaker, toggle camera) as the settings page and
//! `settings.json` hold them: text like `Ctrl + Alt + Z`, `""` = none. Parsing is tolerant (an older
//! `Ctrl+Alt+Z` or `ctrl + alt + z` still loads) and formatting is canonical, so `set` always stores
//! one spelling. Pure; `hotkeys.rs` registers the keys.

use serde::{Deserialize, Serialize};

/// What a key combination does. Under push to talk the microphone binding is the talk key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    Mic,
    Speaker,
    Camera,
}

impl Action {
    pub const ALL: [Action; 3] = [Action::Mic, Action::Speaker, Action::Camera];

    /// The id the settings page uses (`keybind-changed(id, text)`).
    pub fn id(self) -> &'static str {
        match self {
            Action::Mic => "mic",
            Action::Speaker => "speaker",
            Action::Camera => "camera",
        }
    }

    pub fn from_id(id: &str) -> Option<Action> {
        Action::ALL.into_iter().find(|a| a.id() == id)
    }

    /// Name in messages (`Already used by Toggle speaker`).
    pub fn label(self) -> &'static str {
        match self {
            Action::Mic => "Toggle microphone",
            Action::Speaker => "Toggle speaker",
            Action::Camera => "Toggle camera",
        }
    }

    /// What the `Default` button restores.
    pub fn default_text(self) -> &'static str {
        match self {
            Action::Mic => "Ctrl + Alt + Z",
            Action::Speaker => "Ctrl + Alt + X",
            Action::Camera => "Ctrl + Alt + C",
        }
    }
}

/// One key with its modifiers. `key` is canonical: one upper-case character, `Space`, `Enter`,
/// `Tab`, a navigation key (`NAV_KEYS`) or `F1`..`F24`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Chord {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
    pub key: String,
}

impl Chord {
    /// Split on `+`, trim, any case, modifiers in any order (`Control`, `Option`, `Win`, `Cmd`, `Super`
    /// also work). Exactly one key; a bound `+` key is the last part (`Ctrl + +`). `None` when there is
    /// no key, an unknown word, or an empty part.
    pub fn parse(text: &str) -> Option<Chord> {
        let t = text.trim();
        let (mod_text, key_text) = if t == "+" {
            ("", "+")
        } else if let Some(rest) = t.strip_suffix('+') {
            (rest.trim_end().strip_suffix('+')?, "+")
        } else {
            match t.rsplit_once('+') {
                Some((m, k)) => (m, k.trim()),
                None => ("", t),
            }
        };
        let mut chord = Chord { ctrl: false, alt: false, shift: false, meta: false, key: canonical_key(key_text)? };
        if !mod_text.trim().is_empty() {
            for part in mod_text.split('+') {
                match part.trim().to_lowercase().as_str() {
                    "ctrl" | "control" => chord.ctrl = true,
                    "alt" | "option" => chord.alt = true,
                    "shift" => chord.shift = true,
                    "meta" | "win" | "windows" | "cmd" | "command" | "super" => chord.meta = true,
                    _ => return None,
                }
            }
        }
        Some(chord)
    }

    /// Whether this can be a global shortcut without stealing typing: it has Ctrl, Alt or Meta, or is a
    /// function key.
    pub fn bindable(&self) -> bool {
        let function_key = self.key.len() > 1 && self.key.strip_prefix('F').is_some_and(|n| n.parse::<u8>().is_ok());
        self.ctrl || self.alt || self.meta || function_key
    }

    /// `Ctrl + Alt + Shift + Meta + Key`, only the parts that are set.
    pub fn format(&self) -> String {
        let mut parts = Vec::new();
        for (on, name) in [(self.ctrl, "Ctrl"), (self.alt, "Alt"), (self.shift, "Shift"), (self.meta, "Meta")] {
            if on {
                parts.push(name);
            }
        }
        parts.push(&self.key);
        parts.join(" + ")
    }
}

const NAV_KEYS: [&str; 10] = ["Up", "Down", "Left", "Right", "Home", "End", "PageUp", "PageDown", "Insert", "Delete"];

fn canonical_key(word: &str) -> Option<String> {
    let lower = word.trim().to_lowercase();
    match lower.as_str() {
        "" => return None,
        "space" => return Some("Space".into()),
        "enter" | "return" => return Some("Enter".into()),
        "tab" => return Some("Tab".into()),
        _ => {}
    }
    if let Some(name) = NAV_KEYS.iter().find(|n| n.eq_ignore_ascii_case(&lower)) {
        return Some(name.to_string());
    }
    if let Some(n) = lower.strip_prefix('f').filter(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_digit())) {
        return n.parse::<u32>().ok().filter(|n| (1..=24).contains(n)).map(|n| format!("F{n}"));
    }
    let mut chars = word.trim().chars();
    match (chars.next(), chars.next()) {
        // private-use characters are how Slint reports special keys (Menu, Pause, ScrollLock)
        (Some(c), None) if !c.is_control() && !c.is_whitespace() && !('\u{E000}'..='\u{F8FF}').contains(&c) => {
            // upper case, unless that makes several characters (`ß` -> `SS`): such a key stays as typed
            let mut up = c.to_uppercase();
            match (up.next(), up.next()) {
                (Some(u), None) => Some(u.to_string()),
                _ => Some(c.to_string()),
            }
        }
        _ => None,
    }
}

/// The three bindings, as text (`""` = none). Saved in `settings.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Keybinds {
    pub mic: String,
    pub speaker: String,
    pub camera: String,
}

impl Default for Keybinds {
    fn default() -> Self {
        Keybinds { mic: Action::Mic.default_text().into(), speaker: Action::Speaker.default_text().into(), camera: Action::Camera.default_text().into() }
    }
}

impl Keybinds {
    pub fn get(&self, action: Action) -> &str {
        match action {
            Action::Mic => &self.mic,
            Action::Speaker => &self.speaker,
            Action::Camera => &self.camera,
        }
    }

    fn slot(&mut self, action: Action) -> &mut String {
        match action {
            Action::Mic => &mut self.mic,
            Action::Speaker => &mut self.speaker,
            Action::Camera => &mut self.camera,
        }
    }

    /// Store what the key box produced, in canonical spelling; empty text unbinds. `false` (and the
    /// binding stays as it was) for text that is not a bindable key combination.
    pub fn set(&mut self, action: Action, text: &str) -> bool {
        if text.trim().is_empty() {
            self.slot(action).clear();
            return true;
        }
        let Some(chord) = Chord::parse(text).filter(Chord::bindable) else { return false };
        *self.slot(action) = chord.format();
        true
    }

    /// The `Default` button.
    pub fn reset(&mut self, action: Action) {
        *self.slot(action) = action.default_text().to_string();
    }

    /// The parsed binding, `None` when unbound.
    pub fn chord(&self, action: Action) -> Option<Chord> {
        Chord::parse(self.get(action))
    }

    /// For a loaded file: every binding in canonical spelling; a non-empty one that cannot be bound
    /// goes back to its default, an empty one stays empty. A combination held by an earlier action
    /// (in `Action::ALL` order) is cleared from the later one.
    pub fn sanitized(mut self) -> Self {
        for action in Action::ALL {
            let text = self.get(action).to_string();
            match Chord::parse(&text).filter(Chord::bindable) {
                Some(c) => *self.slot(action) = c.format(),
                None if text.trim().is_empty() => self.slot(action).clear(),
                None => self.reset(action),
            }
            let now = self.get(action);
            if !now.is_empty() && Action::ALL.iter().take_while(|&&a| a != action).any(|&a| self.get(a) == now) {
                self.slot(action).clear();
            }
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chord(text: &str) -> Chord {
        Chord::parse(text).unwrap_or_else(|| panic!("{text:?} should parse"))
    }

    #[test]
    fn parsing_is_tolerant_about_case_spaces_and_order() {
        let want = Chord { ctrl: true, alt: true, shift: false, meta: false, key: "Z".into() };
        for text in ["Ctrl + Alt + Z", "Ctrl+Alt+Z", "ctrl + alt + z", "  CTRL+ALT +  Z  ", "Alt + Ctrl + Z", "Control+Option+z"] {
            assert_eq!(chord(text), want, "{text:?}");
        }
        assert!(chord("Win + Shift + F5").meta && chord("Cmd+K").meta && chord("Super + K").meta);
        assert_eq!(chord("Ctrl + Ctrl + Z"), chord("Ctrl + Z"), "a repeated modifier is harmless");
    }

    #[test]
    fn formatting_is_canonical() {
        assert_eq!(chord("shift+alt+ctrl+z").format(), "Ctrl + Alt + Shift + Z");
        assert_eq!(chord("meta + ctrl + f5").format(), "Ctrl + Meta + F5");
        assert_eq!(chord("z").format(), "Z", "no modifiers is allowed");
    }

    #[test]
    fn named_keys_and_function_keys() {
        for (text, key) in [("space", "Space"), ("Enter", "Enter"), ("return", "Enter"), ("TAB", "Tab"), ("f1", "F1"), ("F12", "F12"), ("f24", "F24"), ("f", "F")] {
            assert_eq!(chord(text).key, key, "{text:?}");
        }
        for bad in ["f0", "f25", "F100", "Esc", "Escape", "Backspace"] {
            assert_eq!(Chord::parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_plus_key_is_the_last_part() {
        assert_eq!(chord("Ctrl + +"), Chord { ctrl: true, alt: false, shift: false, meta: false, key: "+".into() });
        assert_eq!(chord("+").format(), "+");
        assert_eq!(chord("Ctrl + +").format(), "Ctrl + +");
        assert_eq!(chord(&chord("Ctrl + Alt + +").format()), chord("Ctrl + Alt + +"));
    }

    #[test]
    fn text_that_is_not_a_key_combination_is_refused() {
        for bad in ["", "   ", "Ctrl", "Ctrl + Alt", "Ctrl+", "Ctrl + + Z", "Foo + Z", "Z + Ctrl", "Ctrl + \t", "Ctrl + Shift + "] {
            assert_eq!(Chord::parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn other_characters_work_and_round_trip() {
        assert_eq!(chord("ä").key, "Ä");
        assert_eq!(chord("ß").key, "ß", "its upper case is two letters: kept as typed");
        for text in ["Ctrl + Alt + Z", "Shift + F5", "Alt + -", "Ctrl + /", "Space", "Ctrl + Meta + 7", "Ä", "ß"] {
            assert_eq!(chord(&chord(text).format()), chord(text), "{text:?}");
            assert_eq!(chord(text).format(), text, "{text:?} is already canonical");
        }
    }

    #[test]
    fn the_defaults_are_valid_and_distinct() {
        let k = Keybinds::default();
        for a in Action::ALL {
            assert_eq!(k.chord(a).map(|c| c.format()).as_deref(), Some(a.default_text()), "{a:?}");
        }
        assert_eq!((k.mic.as_str(), k.speaker.as_str(), k.camera.as_str()), ("Ctrl + Alt + Z", "Ctrl + Alt + X", "Ctrl + Alt + C"));
    }

    #[test]
    fn set_stores_the_canonical_text_and_clear_reset_work() {
        let mut k = Keybinds::default();
        k.set(Action::Mic, "ctrl+shift+m");
        assert_eq!(k.get(Action::Mic), "Ctrl + Shift + M");
        k.set(Action::Speaker, "nonsense + words");
        assert_eq!(k.get(Action::Speaker), "Ctrl + Alt + X", "unreadable text changes nothing");
        k.set(Action::Camera, "");
        assert_eq!(k.get(Action::Camera), "");
        k.reset(Action::Camera);
        assert_eq!(k.get(Action::Camera), "Ctrl + Alt + C");
        k.set(Action::Mic, "");
        assert_eq!(k.get(Action::Mic), "");
    }

    #[test]
    fn a_loaded_file_is_repaired_but_a_cleared_binding_stays_cleared() {
        let k = Keybinds { mic: "ctrl+alt+m".into(), speaker: "???".into(), camera: "".into() }.sanitized();
        assert_eq!(k.mic, "Ctrl + Alt + M", "normalized");
        assert_eq!(k.speaker, "Ctrl + Alt + X", "unreadable: back to the default");
        assert_eq!(k.camera, "", "cleared by the user: stays");
        assert_eq!(k.clone().sanitized(), k, "sanitizing twice changes nothing");
    }

    #[test]
    fn json_fills_missing_fields_with_the_defaults() {
        let none: Keybinds = serde_json::from_str("{}").unwrap();
        assert_eq!(none, Keybinds::default());
        let some: Keybinds = serde_json::from_str(r#"{"mic":""}"#).unwrap();
        assert_eq!((some.mic.as_str(), some.speaker.as_str()), ("", "Ctrl + Alt + X"));
        let k = Keybinds { mic: "F5".into(), speaker: "".into(), camera: "Ctrl + +".into() };
        assert_eq!(serde_json::from_str::<Keybinds>(&serde_json::to_string(&k).unwrap()).unwrap(), k);
    }

    #[test]
    fn actions_have_ids_and_labels() {
        for a in Action::ALL {
            assert_eq!(Action::from_id(a.id()), Some(a));
        }
        assert_eq!(Action::from_id("nope"), None);
        assert_eq!(Action::from_id(""), None);
        let labels: Vec<_> = Action::ALL.iter().map(|a| a.label()).collect();
        assert_eq!(labels, ["Toggle microphone", "Toggle speaker", "Toggle camera"]);
    }
}
