//! Call sounds (cues and ringtone) and the ringing prompt.

use lancer_core::{identity::UserId, model::ChatId, model::Status};
use crate::{call_cues::hangup_cue, sound::Sound, view_data::initial_for, view_data::tint_for, App};

impl App {
    /// Sounds play only when they are on and we are not Busy.
    pub(crate) fn sound_allowed(&self) -> bool {
        self.sound_on && self.me.status != Status::Busy
    }

    /// Short cue sound (mute, deafen...), not when Busy or sound is off.
    pub(crate) fn cue(&self, sound: Sound) {
        if self.sound_allowed() {
            if let Some(player) = &self.sound {
                player.play_sound(sound);
            }
        }
    }

    /// Plays the one hang-up sound of an active call (`hangup_cue`): for the devices that are on right now.
    /// Call it before the bar is hidden (that closes the audio and resets the toggles).
    pub(crate) fn play_hangup_cue(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let (camera_on, mic_on, speaker_on) = (!self.video.was_off(), !ui.get_mic_off() && self.mic_present(), !ui.get_speaker_off() && self.speaker_present());
        if let Some(sound) = hangup_cue(camera_on, mic_on, speaker_on) {
            self.cue(sound);
        }
    }

    /// Show the ringing prompt in the call frame of `peer`'s chat and start the ringtone (silent when Busy or sound is off).
    pub(crate) fn show_call(&mut self, peer: &UserId, incoming: bool, video: bool) {
        self.set_call_chat(Some(ChatId::Direct(peer.clone())));
        self.set_call_face(peer, video);
        if let Some(ui) = self.ui.upgrade() {
            ui.set_call_incoming(incoming);
            ui.set_call_ringing(true);
        }
        if self.sound_allowed() {
            if let Some(player) = &self.sound {
                player.start_loop(if incoming { Sound::RingIn } else { Sound::RingOut });
            }
        }
    }

    /// Who the call frame shows (name and picture) and whether it is a video call.
    pub(crate) fn set_call_face(&mut self, peer: &UserId, video: bool) {
        let name = self.display_name(peer);
        let live = self.known.get(peer).and_then(|p| p.avatar.clone());
        let picture = self.avatar_of(peer, live.as_deref());
        if let Some(ui) = self.ui.upgrade() {
            ui.set_call_name(name.as_str().into());
            ui.set_call_initial(initial_for(&name).into());
            ui.set_call_tint(tint_for(&peer.0));
            ui.set_call_avatar(picture);
            ui.set_call_is_video(video);
        }
    }

    /// About once a second: open the sound output again when there was none or it changed (headphones,
    /// Bluetooth), and make the ringtone loop follow the call prompt, the sound switch and Busy.
    pub(crate) fn poll_sound(&mut self) {
        if self.sound.as_ref().map_or(true, crate::sound::Player::needs_reopen) {
            self.sound = crate::sound::Player::open().map(|mut p| {
                p.set_volume(self.volume);
                p
            });
        }
        let ringing = self.ui.upgrade().and_then(|ui| {
            ui.get_call_ringing().then(|| if ui.get_call_incoming() { Sound::RingIn } else { Sound::RingOut })
        });
        let wanted = if self.sound_allowed() { ringing } else { None };
        if let Some(p) = &self.sound {
            if p.loop_sound() != wanted {
                match wanted {
                    Some(s) => p.start_loop(s),
                    None => p.stop_loop(),
                }
            }
        }
    }

    /// The call is answered or over: close the prompt and stop the ringtone.
    pub(crate) fn hide_call(&mut self) {
        if let Some(player) = &self.sound {
            player.stop_loop();
        }
        if let Some(ui) = self.ui.upgrade() {
            ui.set_call_ringing(false);
        }
    }
}
