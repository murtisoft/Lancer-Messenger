//! Push-to-talk state (pure): the activation mode and whether the talk key is down. Only in push-to-talk
//! mode does the key count; the transmit gate is closed while it is up. Every method that can change
//! the gate returns `true` when it did, so the caller sends the new gate to the call once.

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

    /// Change the mode; a held key is let go (the key means something else now). True if the gate changed.
    pub fn set_mode(&mut self, mode: Activation) -> bool {
        let before = self.gate_closed();
        self.mode = mode;
        self.down = false;
        before != self.gate_closed()
    }

    /// The talk key went down or up; outside push to talk it is ignored. True if the gate changed.
    pub fn key(&mut self, down: bool) -> bool {
        if self.mode != Activation::PushToTalk {
            return false;
        }
        let before = self.gate_closed();
        self.down = down;
        before != self.gate_closed()
    }

    /// The key can no longer be heard (hotkeys released, focus gone): count it as up. True if the gate changed.
    pub fn release(&mut self) -> bool {
        self.key(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outside_push_to_talk_the_key_is_ignored_and_the_gate_stays_open() {
        for mode in [Activation::Continuous, Activation::VoiceActivity] {
            let mut p = Ptt::new(mode);
            assert!(!p.gate_closed());
            assert!(!p.key(true), "nothing changes");
            assert!(!p.is_down());
            assert!(!p.gate_closed());
            assert!(!p.release());
        }
    }

    #[test]
    fn push_to_talk_is_closed_until_the_key_goes_down() {
        let mut p = Ptt::new(Activation::PushToTalk);
        assert!(p.gate_closed() && !p.is_down());
        assert!(p.key(true), "opened");
        assert!(p.is_down() && !p.gate_closed());
        assert!(!p.key(true), "a repeat changes nothing");
        assert!(p.key(false), "closed again");
        assert!(!p.is_down() && p.gate_closed());
        assert!(!p.key(false), "a second release changes nothing");
    }

    #[test]
    fn choosing_push_to_talk_closes_the_gate_once() {
        let mut p = Ptt::new(Activation::Continuous);
        assert!(p.set_mode(Activation::PushToTalk), "open -> closed");
        assert!(p.gate_closed());
        assert!(!p.set_mode(Activation::PushToTalk), "closed -> closed");
    }

    #[test]
    fn leaving_push_to_talk_while_the_key_is_down_keeps_the_gate_open() {
        let mut p = Ptt::new(Activation::PushToTalk);
        p.key(true);
        assert!(!p.set_mode(Activation::Continuous), "was open, still open");
        assert!(!p.is_down(), "the key was let go");
        assert!(!p.gate_closed());
    }

    #[test]
    fn leaving_push_to_talk_with_the_key_up_opens_the_gate() {
        for mode in [Activation::Continuous, Activation::VoiceActivity] {
            let mut p = Ptt::new(Activation::PushToTalk);
            assert!(p.set_mode(mode), "closed -> open");
            assert!(!p.gate_closed());
        }
    }

    #[test]
    fn choosing_push_to_talk_again_with_the_key_down_closes_the_gate() {
        let mut p = Ptt::new(Activation::PushToTalk);
        p.key(true);
        assert!(p.set_mode(Activation::PushToTalk), "the held key is let go: open -> closed");
        assert!(p.gate_closed() && !p.is_down());
    }

    #[test]
    fn release_counts_a_held_key_as_up() {
        let mut p = Ptt::new(Activation::PushToTalk);
        assert!(!p.release(), "already up");
        p.key(true);
        assert!(p.release());
        assert!(p.gate_closed());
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
