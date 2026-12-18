//! Which sound belongs to which call action (pure logic, no audio).
//! A toggle plays only when its device exists; a call start plays one sound.

use crate::sound::Sound;

/// The call toggles whose sound is decided here (the camera sounds come from `calls::switch_source`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Toggle {
    Mic,
    Speaker,
}

/// Sound for switching `kind` off (`off == true`) or on. Silent without a device.
pub fn toggle_cue(kind: Toggle, off: bool, device_present: bool) -> Option<Sound> {
    if !device_present {
        return None;
    }
    Some(match (kind, off) {
        (Toggle::Mic, false) => Sound::MicOn,
        (Toggle::Mic, true) => Sound::MicOff,
        (Toggle::Speaker, false) => Sound::SpeakerOn,
        (Toggle::Speaker, true) => Sound::SpeakerOff,
    })
}

/// The one sound for a call start. Video: `CamOn` only if the camera (or the
/// chosen still image) really started. Voice: `MicOn`, else `SpeakerOn`, else none.
pub fn start_cue(video: bool, mic_present: bool, speaker_present: bool, camera_started: bool) -> Option<Sound> {
    if video {
        return camera_started.then_some(Sound::CamOn);
    }
    if mic_present {
        Some(Sound::MicOn)
    } else if speaker_present {
        Some(Sound::SpeakerOn)
    } else {
        None
    }
}

/// The one sound for hanging up an active call, only for devices that were on:
/// camera off > mic off > speaker off. None on = silent.
pub fn hangup_cue(camera_on: bool, mic_on: bool, speaker_on: bool) -> Option<Sound> {
    if camera_on {
        Some(Sound::CamOff)
    } else if mic_on {
        Some(Sound::MicOff)
    } else if speaker_on {
        Some(Sound::SpeakerOff)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_toggle_without_a_device_is_silent() {
        for kind in [Toggle::Mic, Toggle::Speaker] {
            assert_eq!(toggle_cue(kind, true, false), None);
            assert_eq!(toggle_cue(kind, false, false), None);
        }
    }

    #[test]
    fn toggles_map_to_their_own_on_and_off_sounds() {
        assert_eq!(toggle_cue(Toggle::Mic, false, true), Some(Sound::MicOn));
        assert_eq!(toggle_cue(Toggle::Mic, true, true), Some(Sound::MicOff));
        assert_eq!(toggle_cue(Toggle::Speaker, false, true), Some(Sound::SpeakerOn));
        assert_eq!(toggle_cue(Toggle::Speaker, true, true), Some(Sound::SpeakerOff));
    }

    #[test]
    fn a_video_call_start_is_cam_on_only_when_the_camera_started() {
        assert_eq!(start_cue(true, true, true, true), Some(Sound::CamOn));
        assert_eq!(start_cue(true, true, true, false), None);
        assert_eq!(start_cue(true, false, false, true), Some(Sound::CamOn));
    }

    #[test]
    fn a_voice_call_start_prefers_mic_then_speaker_then_nothing() {
        assert_eq!(start_cue(false, true, true, false), Some(Sound::MicOn));
        assert_eq!(start_cue(false, true, false, false), Some(Sound::MicOn));
        assert_eq!(start_cue(false, false, true, false), Some(Sound::SpeakerOn));
        assert_eq!(start_cue(false, false, false, false), None);
        // a camera that happens to run does not matter for a voice call
        assert_eq!(start_cue(false, true, true, true), Some(Sound::MicOn));
    }

    #[test]
    fn a_call_start_is_never_more_than_one_sound() {
        // the return type is a single Option; check every input combination yields at most the one rule above
        for bits in 0..16u8 {
            let (v, m, s, c) = (bits & 1 != 0, bits & 2 != 0, bits & 4 != 0, bits & 8 != 0);
            let got = start_cue(v, m, s, c);
            let expected = if v {
                c.then_some(Sound::CamOn)
            } else if m {
                Some(Sound::MicOn)
            } else if s {
                Some(Sound::SpeakerOn)
            } else {
                None
            };
            assert_eq!(got, expected);
        }
    }
}
