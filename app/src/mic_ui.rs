//! How the microphone is activated in a call. What the settings meter draws for each mode is decided in
//! `ui/settings-panel.slint`.

/// How the microphone is switched on in a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activation {
    /// Always sending.
    Continuous,
    /// Sending only while the push-to-talk key is held.
    PushToTalk,
    /// Sending while the level is at or above the threshold.
    VoiceActivity,
}

impl Activation {
    /// From the settings dropdown index (0 continuous, 1 push to talk, 2 voice activity); anything else is continuous.
    pub fn from_index(i: i32) -> Activation {
        match i {
            1 => Activation::PushToTalk,
            2 => Activation::VoiceActivity,
            _ => Activation::Continuous,
        }
    }

    pub fn index(self) -> i32 {
        match self {
            Activation::Continuous => 0,
            Activation::PushToTalk => 1,
            Activation::VoiceActivity => 2,
        }
    }
}
