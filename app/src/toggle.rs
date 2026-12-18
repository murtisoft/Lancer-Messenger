//! The mic, speaker and camera buttons have three states: on, off, and disabled (nothing to use them
//! for: no active call, and neither the settings page nor a mic/camera test is open). A disabled
//! button ignores clicks. Pure logic; the UI only shows what `state` says and asks `clicked`.

/// How a toggle button looks and behaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToggleState {
    On,
    Off,
    Disabled,
}

impl ToggleState {
    /// The number the UI receives: 0 on, 1 off, 2 disabled.
    pub fn code(self) -> i32 {
        match self {
            Self::On => 0,
            Self::Off => 1,
            Self::Disabled => 2,
        }
    }
}

/// What the user is doing, as far as the toggles care.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Activity {
    pub call_active: bool,
    pub settings_open: bool,
    /// A mic level test or a camera preview is running.
    pub testing: bool,
}

impl Activity {
    /// The toggles do something only during a call, in the settings, or while testing.
    pub fn usable(self) -> bool {
        self.call_active || self.settings_open || self.testing
    }
}

/// The state of a toggle whose setting is `off`.
pub fn state(off: bool, activity: Activity) -> ToggleState {
    if !activity.usable() {
        ToggleState::Disabled
    } else if off {
        ToggleState::Off
    } else {
        ToggleState::On
    }
}

/// A click on the toggle: the new `off` value, or `None` when the button is disabled.
pub fn clicked(off: bool, activity: Activity) -> Option<bool> {
    activity.usable().then_some(!off)
}

#[cfg(test)]
mod tests {
    use super::*;

    const IDLE: Activity = Activity { call_active: false, settings_open: false, testing: false };

    #[test]
    fn nothing_to_use_them_for_means_disabled_whatever_the_setting() {
        assert_eq!(state(false, IDLE), ToggleState::Disabled);
        assert_eq!(state(true, IDLE), ToggleState::Disabled);
        assert_eq!(clicked(false, IDLE), None);
        assert_eq!(clicked(true, IDLE), None);
    }

    #[test]
    fn a_call_the_settings_or_a_test_make_them_usable() {
        for activity in [
            Activity { call_active: true, ..IDLE },
            Activity { settings_open: true, ..IDLE },
            Activity { testing: true, ..IDLE },
        ] {
            assert!(activity.usable());
            assert_eq!(state(false, activity), ToggleState::On);
            assert_eq!(state(true, activity), ToggleState::Off);
            assert_eq!(clicked(false, activity), Some(true));
            assert_eq!(clicked(true, activity), Some(false));
        }
    }

    #[test]
    fn after_a_call_the_reset_toggles_are_on_with_settings_open_and_disabled_without() {
        // the end of a call sets every `off` to false and the call flag to false
        let ended = Activity { call_active: false, settings_open: true, testing: false };
        assert_eq!(state(false, ended), ToggleState::On);
        assert_eq!(state(false, IDLE), ToggleState::Disabled);
    }

    #[test]
    fn codes_match_the_ui() {
        assert_eq!([ToggleState::On.code(), ToggleState::Off.code(), ToggleState::Disabled.code()], [0, 1, 2]);
    }
}
