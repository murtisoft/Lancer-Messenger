//! Push-to-talk state (pure): the activation mode and whether the talk key is down. Only in push-to-talk
//! mode does the key count; the transmit gate is closed while it is up.

use crate::mic_ui::Activation;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ptt {
    mode: Activation,
    down: bool,
}

impl Ptt {
    pub fn new(mode: Activation) -> Ptt {
        Ptt { mode, down: false }
    }

    pub fn mode(&self) -> Activation {
        self.mode
    }

    /// The talk key is held (always false outside push-to-talk).
    pub fn is_down(&self) -> bool {
        self.down
    }

    /// Transmitting is blocked by push to talk: that mode, key up.
    pub fn gate_closed(&self) -> bool {
        self.mode == Activation::PushToTalk && !self.down
    }

    /// Change the mode; a held key is let go (the key means something else now).
    pub fn set_mode(&mut self, mode: Activation) {
        self.mode = mode;
        self.down = false;
    }

    /// The talk key went down or up; outside push to talk it is ignored.
    pub fn key(&mut self, down: bool) {
        if self.mode == Activation::PushToTalk {
            self.down = down;
        }
    }

    /// The key can no longer be heard (hotkeys released, focus gone): count it as up.
    pub fn release(&mut self) {
        self.key(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outside_push_to_talk_the_key_is_ignored_and_the_gate_stays_open() {
        for mode in [Activation::Continuous, Activation::VoiceActivity] {
            let mut p = Ptt::new(mode);
            p.key(true);
            assert!(!p.is_down() && !p.gate_closed());
        }
    }

    #[test]
    fn push_to_talk_is_open_only_while_the_key_is_down() {
        let mut p = Ptt::new(Activation::PushToTalk);
        assert!(p.gate_closed() && !p.is_down());
        p.key(true);
        assert!(p.is_down() && !p.gate_closed());
        p.release();
        assert!(!p.is_down() && p.gate_closed());
    }

    #[test]
    fn changing_the_mode_lets_the_key_go() {
        let mut p = Ptt::new(Activation::PushToTalk);
        p.key(true);
        p.set_mode(Activation::PushToTalk);
        assert!(p.gate_closed() && !p.is_down());
        p.set_mode(Activation::Continuous);
        assert!(!p.gate_closed());
    }

    #[test]
    fn activation_indexes_round_trip_and_odd_ones_are_continuous() {
        for a in [Activation::Continuous, Activation::PushToTalk, Activation::VoiceActivity] {
            assert_eq!(Activation::from_index(a.index()), a);
        }
        for odd in [-1, 3, 99, i32::MIN, i32::MAX] {
            assert_eq!(Activation::from_index(odd), Activation::Continuous, "{odd}");
        }
    }
}
