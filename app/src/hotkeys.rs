//! Global hotkeys for the three keybinds (`global-hotkey`; not on Android): a key works while another
//! program has focus. To keep clashes with other programs rare they are registered only while a call
//! is active or the settings page is open (so they can be tried there), else released. `wire` owns
//! `keybind-changed` (store, save, re-register) and turns pressed keys into the same actions as the
//! sidebar icons: flip the property, then call the `*-off-changed` callback, exactly like a click. A
//! key that cannot be registered is reported in `Problem`s.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

use slint::ComponentHandle;

use crate::{
    i18n::{tr, tr_args},
    keybinds::{Action, Chord, Keybinds},
    mic_ui::Activation,
    App, MainWindow, Pane,
};

/// Why a bound action has no global key.
#[cfg_attr(target_os = "android", allow(dead_code))] // desktop only
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// The same combination is bound to another action that was registered first.
    Duplicate(Action),
    /// The key has no global-hotkey code (for example a letter outside A-Z).
    Unsupported,
    /// The system refused it (usually another program owns the combination).
    Refused(String),
    /// Global hotkeys cannot be used here at all.
    Unavailable,
}

#[cfg(not(target_os = "android"))]
mod imp {
    use std::collections::HashMap;

    use global_hotkey::{
        hotkey::{Code, HotKey, Modifiers},
        GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState,
    };

    use super::Problem;
    use crate::keybinds::{Action, Chord, Keybinds};

    /// The registered keys; create it on the thread that runs the window.
    pub struct Hotkeys {
        manager: Option<GlobalHotKeyManager>,
        active: HashMap<u32, (Action, HotKey)>,
    }

    impl Hotkeys {
        pub fn new() -> Hotkeys {
            let manager = GlobalHotKeyManager::new().map_err(|e| tracing::warn!("global hotkeys unavailable: {e}")).ok();
            Hotkeys { manager, active: HashMap::new() }
        }

        /// Give every key back to the system.
        pub fn release(&mut self) {
            if let Some(m) = &self.manager {
                for (_, (_, hk)) in self.active.drain() {
                    let _ = m.unregister(hk);
                }
            }
        }

        /// Drop every registration and register `keys` again, in `Action::ALL` order.
        pub fn apply(&mut self, keys: &Keybinds) -> Vec<(Action, Problem)> {
            self.release();
            let mut problems = Vec::new();
            for action in Action::ALL {
                let Some(chord) = keys.chord(action) else { continue }; // unbound
                let Some(hk) = to_hotkey(&chord) else {
                    problems.push((action, Problem::Unsupported));
                    continue;
                };
                if let Some((other, _)) = self.active.get(&hk.id()) {
                    problems.push((action, Problem::Duplicate(*other)));
                    continue;
                }
                match &self.manager {
                    Some(m) => match m.register(hk) {
                        Ok(()) => {
                            self.active.insert(hk.id(), (action, hk));
                        }
                        Err(e) => problems.push((action, Problem::Refused(e.to_string()))),
                    },
                    None => problems.push((action, Problem::Unavailable)),
                }
            }
            problems
        }

        /// Key events since the last call: the action and whether the key went down (else up).
        pub fn poll(&self) -> Vec<(Action, bool)> {
            let mut out = Vec::new();
            while let Ok(ev) = GlobalHotKeyEvent::receiver().try_recv() {
                if let Some((action, _)) = self.active.get(&ev.id) {
                    out.push((*action, ev.state == HotKeyState::Pressed));
                }
            }
            out
        }
    }

    /// The `global-hotkey` form of a chord; `None` for a key it has no code for. Pure.
    pub fn to_hotkey(c: &Chord) -> Option<HotKey> {
        let mut m = Modifiers::empty();
        for (on, flag) in [(c.ctrl, Modifiers::CONTROL), (c.alt, Modifiers::ALT), (c.shift, Modifiers::SHIFT), (c.meta, Modifiers::SUPER)] {
            if on {
                m |= flag;
            }
        }
        Some(HotKey::new(if m.is_empty() { None } else { Some(m) }, code_for(&c.key)?))
    }

    /// The physical key of a canonical key name (`A`, `7`, `F5`, `Space`, `-` ...).
    fn code_for(key: &str) -> Option<Code> {
        use Code::*;
        const LETTERS: [Code; 26] = [
            KeyA, KeyB, KeyC, KeyD, KeyE, KeyF, KeyG, KeyH, KeyI, KeyJ, KeyK, KeyL, KeyM, KeyN, KeyO, KeyP, KeyQ, KeyR, KeyS, KeyT, KeyU, KeyV, KeyW, KeyX, KeyY, KeyZ,
        ];
        const DIGITS: [Code; 10] = [Digit0, Digit1, Digit2, Digit3, Digit4, Digit5, Digit6, Digit7, Digit8, Digit9];
        const FKEYS: [Code; 24] = [
            F1, F2, F3, F4, F5, F6, F7, F8, F9, F10, F11, F12, F13, F14, F15, F16, F17, F18, F19, F20, F21, F22, F23, F24,
        ];
        let mut chars = key.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            return match c {
                'A'..='Z' => Some(LETTERS[c as usize - 'A' as usize]),
                '0'..='9' => Some(DIGITS[c as usize - '0' as usize]),
                '-' => Some(Minus),
                '=' => Some(Equal),
                '[' => Some(BracketLeft),
                ']' => Some(BracketRight),
                '\\' => Some(Backslash),
                ';' => Some(Semicolon),
                '\'' => Some(Quote),
                ',' => Some(Comma),
                '.' => Some(Period),
                '/' => Some(Slash),
                '`' => Some(Backquote),
                _ => None,
            };
        }
        match key {
            "Space" => Some(Space),
            "Enter" => Some(Enter),
            "Tab" => Some(Tab),
            "Up" => Some(ArrowUp),
            "Down" => Some(ArrowDown),
            "Left" => Some(ArrowLeft),
            "Right" => Some(ArrowRight),
            "Home" => Some(Home),
            "End" => Some(End),
            "PageUp" => Some(PageUp),
            "PageDown" => Some(PageDown),
            "Insert" => Some(Insert),
            "Delete" => Some(Delete),
            _ => key.strip_prefix('F').and_then(|n| n.parse::<usize>().ok()).filter(|n| (1..=24).contains(n)).map(|n| FKEYS[n - 1]),
        }
    }
}

#[cfg(target_os = "android")]
mod imp {
    use super::Problem;
    use crate::keybinds::{Action, Keybinds};

    /// No global hotkeys on Android.
    pub struct Hotkeys;

    impl Hotkeys {
        pub fn new() -> Hotkeys {
            Hotkeys
        }
        pub fn release(&mut self) {}
        pub fn apply(&mut self, _keys: &Keybinds) -> Vec<(Action, Problem)> {
            Vec::new()
        }
        pub fn poll(&self) -> Vec<(Action, bool)> {
            Vec::new()
        }
    }
}

pub use imp::Hotkeys;
#[cfg(all(test, not(target_os = "android")))]
pub use imp::to_hotkey; // only the tests below use it through here

/// Press the sidebar icon for `action` (the same two steps as its `clicked` handler).
fn toggle(ui: &MainWindow, action: Action) {
    match action {
        Action::Mic => {
            let off = !ui.get_mic_off();
            ui.set_mic_off(off);
            ui.invoke_mic_off_changed(off);
        }
        Action::Speaker => {
            let off = !ui.get_speaker_off();
            ui.set_speaker_off(off);
            ui.invoke_speaker_off_changed(off);
        }
        Action::Camera => {
            let off = !ui.get_camera_off();
            ui.set_camera_off(off);
            ui.invoke_camera_off_changed(off);
        }
    }
}

/// Show one binding in the settings page.
fn show_key(ui: &MainWindow, action: Action, keys: &Keybinds) {
    let text = keys.get(action).to_string();
    match action {
        Action::Mic => ui.set_key_mic(text.into()),
        Action::Speaker => ui.set_key_speaker(text.into()),
        Action::Camera => ui.set_key_camera(text.into()),
    }
}

/// Send the push-to-talk gate to the call and show the held key in the settings bar. Closed only when
/// the mic binding exists (a cleared talk key must not leave you unable to talk).
fn apply_gate(ui: &MainWindow, app: &Rc<RefCell<App>>) {
    let a = app.borrow();
    a.engine.set_call_ptt_gate(a.ptt.gate_closed() && a.keys.chord(Action::Mic).is_some());
    ui.set_mic_ptt_down(a.ptt.is_down());
}

/// How long the microphone stays open after the talk key goes up, so that the last syllable is not cut off.
const RELEASE_DELAY: Duration = Duration::from_millis(200);

/// The talk key went down (open at once) or up (close after `RELEASE_DELAY`, unless it is pressed again).
fn talk(ui: &MainWindow, app: &Rc<RefCell<App>>, tail: &slint::Timer, down: bool) {
    if down {
        tail.stop();
        app.borrow_mut().ptt.key(true);
        apply_gate(ui, app);
        return;
    }
    let (weak, app) = (ui.as_weak(), app.clone());
    tail.start(slint::TimerMode::SingleShot, RELEASE_DELAY, move || {
        app.borrow_mut().ptt.release();
        if let Some(ui) = weak.upgrade() {
            apply_gate(&ui, &app);
        }
    });
}

/// Whether our window has the keyboard. Android has no window-handled talk key worth releasing: `true`.
fn has_focus(ui: &MainWindow) -> bool {
    #[cfg(not(target_os = "android"))]
    {
        use slint::winit_030::WinitWindowAccessor;
        ui.window().with_winit_window(|w| w.has_focus()).unwrap_or(true)
    }
    #[cfg(target_os = "android")]
    {
        let _ = ui;
        true
    }
}

/// The short sentence under the key row for a problem.
pub fn note(problem: &Problem) -> String {
    match problem {
        Problem::Duplicate(other) => tr_args("Already used by {}.", &[&tr(other.label())]),
        Problem::Unsupported => tr("This key can't be used as a global shortcut."),
        Problem::Refused(_) => tr("Another program is using this key."),
        Problem::Unavailable => tr("Global shortcuts aren't available here."),
    }
}

/// Log the problems, remember which actions have no global key (the window handles those keys
/// itself) and show one note per action (empty for an action without a problem).
fn report(ui: &MainWindow, failing: &RefCell<Vec<Action>>, problems: &[(Action, Problem)]) {
    for (action, problem) in problems {
        tracing::warn!("hotkey for {}: {problem:?}", action.id());
    }
    *failing.borrow_mut() = problems.iter().map(|(a, _)| *a).collect();
    let note_of = |action: Action| problems.iter().find(|(a, _)| *a == action).map(|(_, p)| note(p)).unwrap_or_default();
    ui.set_key_mic_note(note_of(Action::Mic).into());
    ui.set_key_speaker_note(note_of(Action::Speaker).into());
    ui.set_key_camera_note(note_of(Action::Camera).into());
}

/// Register the saved keys, store and re-register on `keybind-changed`, and act on key presses.
/// Keep the returned timer alive until the window closes.
pub(crate) fn wire(ui: &MainWindow, app: &Rc<RefCell<App>>) -> slint::Timer {
    let hotkeys = Rc::new(RefCell::new(Hotkeys::new()));
    let live = Rc::new(Cell::new(false)); // registered right now (a call is active or settings is open)
    let failing = Rc::new(RefCell::new(Vec::<Action>::new())); // bound, but without a global key
    let window_ptt = Rc::new(Cell::new(false)); // the talk key is held through the window handler, not a global key

    ui.on_keybind_changed({
        let (app, hotkeys, live, failing, weak) = (app.clone(), hotkeys.clone(), live.clone(), failing.clone(), ui.as_weak());
        move |id, text| {
            let (Some(action), Some(ui)) = (Action::from_id(&id), weak.upgrade()) else { return };
            let mut a = app.borrow_mut();
            let accepted = a.keys.set(action, &text);
            show_key(&ui, action, &a.keys); // the canonical spelling (`Ctrl+Z` becomes `Ctrl + Z`)
            a.persist();
            if live.get() {
                report(&ui, &failing, &hotkeys.borrow_mut().apply(&a.keys));
            }
            drop(a);
            // an unusable key is refused silently: the note below would not help
            if !accepted && Chord::parse(&text).is_some() {
                let note = tr("Use Ctrl, Alt or Meta with this key, or a function key.").into();
                match action {
                    Action::Mic => ui.set_key_mic_note(note),
                    Action::Speaker => ui.set_key_speaker_note(note),
                    Action::Camera => ui.set_key_camera_note(note),
                }
            }
            apply_gate(&ui, &app); // clearing the talk key opens the gate
        }
    });

    // Voice activity level: shown as saved, remembered while the knob moves, written once per drag.
    ui.set_mic_threshold(app.borrow().devices.mic_threshold);
    ui.on_mic_threshold_changed({
        let app = app.clone();
        move |v| {
            let mut a = app.borrow_mut();
            a.devices.mic_threshold = v.clamp(0.0, 1.0);
            a.apply_vad(); // the call follows the knob while it moves
        }
    });
    ui.on_mic_threshold_released({
        let app = app.clone();
        move || app.borrow().persist()
    });

    ui.on_mic_mode_chosen({
        let (app, weak) = (app.clone(), ui.as_weak());
        move |i| {
            {
                let mut a = app.borrow_mut();
                a.ptt.set_mode(Activation::from_index(i));
                a.persist();
            }
            if let Some(ui) = weak.upgrade() {
                apply_gate(&ui, &app);
            }
            app.borrow().apply_vad();
        }
    });

    let tail = Rc::new(slint::Timer::default()); // the pending release of the talk key

    // In-window fallback: a key that has a binding but no global key still works while the window
    // has focus (and only while the global keys would be registered).
    ui.on_window_key({
        let (app, live, failing, window_ptt, weak) = (app.clone(), live.clone(), failing.clone(), window_ptt.clone(), ui.as_weak());
        let tail = tail.clone();
        move |text| {
            let (true, Some(chord), Some(ui)) = (live.get(), Chord::parse(&text), weak.upgrade()) else { return false };
            let hit = failing.borrow().iter().copied().find(|&a| app.borrow().keys.chord(a).as_ref() == Some(&chord));
            match hit {
                Some(Action::Mic) if app.borrow().ptt.mode() == Activation::PushToTalk => {
                    window_ptt.set(true);
                    talk(&ui, &app, &tail, true);
                    true
                }
                Some(action) => {
                    toggle(&ui, action);
                    true
                }
                None => false,
            }
        }
    });

    // The talk key held through the window handler ends when its key or one of its modifiers goes up.
    ui.on_window_key_released({
        let (app, window_ptt, weak) = (app.clone(), window_ptt.clone(), ui.as_weak());
        let tail = tail.clone();
        move |name| {
            let (true, Some(ui)) = (window_ptt.get(), weak.upgrade()) else { return };
            let part_of_chord = app.borrow().keys.chord(Action::Mic).is_some_and(|c| {
                name == c.key || (name == "Ctrl" && c.ctrl) || (name == "Alt" && c.alt) || (name == "Shift" && c.shift) || (name == "Meta" && c.meta)
            });
            if part_of_chord {
                window_ptt.set(false);
                talk(&ui, &app, &tail, false);
            }
        }
    });

    let timer = slint::Timer::default();
    let (weak, app) = (ui.as_weak(), app.clone());
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(30), move || {
        let Some(ui) = weak.upgrade() else { return };
        let want = ui.get_call_active() || ui.get_pane() == Pane::Settings;
        if want != live.get() {
            live.set(want);
            if want {
                report(&ui, &failing, &hotkeys.borrow_mut().apply(&app.borrow().keys));
            } else {
                hotkeys.borrow_mut().release();
                failing.borrow_mut().clear();
                window_ptt.set(false);
                app.borrow_mut().ptt.release(); // nothing is listening any more: the talk key is up
                apply_gate(&ui, &app);
            }
        }
        // a key held through the window handler: its release never arrives once the focus is gone
        if window_ptt.get() && !has_focus(&ui) {
            window_ptt.set(false);
            app.borrow_mut().ptt.release();
            apply_gate(&ui, &app);
        }
        let events = hotkeys.borrow().poll();
        for (action, down) in events {
            if action == Action::Mic && app.borrow().ptt.mode() == Activation::PushToTalk {
                talk(&ui, &app, &tail, down); // the talk key: held = open
            } else if down {
                toggle(&ui, action);
            }
        }
    });
    timer
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_problem_has_a_sentence_and_names_the_other_action() {
        assert_eq!(note(&Problem::Duplicate(Action::Speaker)), "Already used by Toggle speaker.");
        for p in [Problem::Unsupported, Problem::Refused("x".into()), Problem::Unavailable, Problem::Duplicate(Action::Mic)] {
            assert!(note(&p).ends_with('.') && note(&p).len() > 10, "{p:?}");
        }
        assert!(!note(&Problem::Refused("os error 1409".into())).contains("1409"), "system details stay in the log");
    }

    #[cfg(not(target_os = "android"))]
    mod codes {
        use global_hotkey::hotkey::{Code, HotKey, Modifiers};

        use super::super::to_hotkey;
        use crate::keybinds::Chord;

        fn hk(text: &str) -> Option<HotKey> {
            to_hotkey(&Chord::parse(text).unwrap())
        }

        #[test]
        fn modifiers_and_keys_map_to_the_library_types() {
            assert_eq!(hk("Ctrl + Alt + Z").unwrap().id(), HotKey::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::KeyZ).id());
            assert_eq!(hk("Shift + F5").unwrap().id(), HotKey::new(Some(Modifiers::SHIFT), Code::F5).id());
            assert_eq!(hk("Meta + 7").unwrap().id(), HotKey::new(Some(Modifiers::SUPER), Code::Digit7).id());
            assert_eq!(hk("F24").unwrap().id(), HotKey::new(None, Code::F24).id(), "no modifiers: none");
            assert_eq!(hk("Ctrl + Space").unwrap().id(), HotKey::new(Some(Modifiers::CONTROL), Code::Space).id());
            assert_eq!(hk("Enter").unwrap().id(), HotKey::new(None, Code::Enter).id());
            assert_eq!(hk("Tab").unwrap().id(), HotKey::new(None, Code::Tab).id());
        }

        #[test]
        fn punctuation_keys_have_codes() {
            for (text, code) in [("-", Code::Minus), ("=", Code::Equal), ("[", Code::BracketLeft), ("]", Code::BracketRight), ("\\", Code::Backslash), (";", Code::Semicolon), ("'", Code::Quote), (",", Code::Comma), (".", Code::Period), ("/", Code::Slash), ("`", Code::Backquote)] {
                assert_eq!(hk(text).unwrap().id(), HotKey::new(None, code).id(), "{text}");
            }
        }

        #[test]
        fn keys_without_a_code_are_unsupported() {
            for text in ["Ä", "+", "€", "ß"] {
                assert!(hk(text).is_none(), "{text}");
            }
        }

        #[test]
        fn different_chords_have_different_ids_and_equal_ones_equal_ids() {
            let ids: Vec<_> = ["Ctrl + Alt + Z", "Ctrl + Alt + X", "Ctrl + Z", "Alt + Z", "Z"].iter().map(|t| hk(t).unwrap().id()).collect();
            for i in 0..ids.len() {
                for j in 0..i {
                    assert_ne!(ids[i], ids[j]);
                }
            }
            assert_eq!(hk("ctrl+alt+z").unwrap().id(), hk("Ctrl + Alt + Z").unwrap().id());
        }

        #[test]
        fn every_letter_digit_and_function_key_maps() {
            for c in ('A'..='Z').chain('0'..='9') {
                assert!(hk(&c.to_string()).is_some(), "{c}");
            }
            for n in 1..=24 {
                assert!(hk(&format!("F{n}")).is_some(), "F{n}");
            }
        }
    }
}
