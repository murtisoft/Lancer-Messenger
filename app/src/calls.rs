//! Call UI glue: opening the audio devices and reacting to the call events of `lancer_core::engine` (which
//! runs the call itself). The rest: `call_bar.rs`, `call_ring.rs`, `call_wire.rs`.

use std::{cell::RefCell, rc::Rc};
use lancer_core::{audio::switch::MicSwitch, audio::switch::SpeakerSwitch, audio::switch::Status as AudioStatus, call::CallState, engine::Engine, engine::Event, model::ChatId};
use crate::{i18n::tr, i18n::tr_args, chat_model::format_time, chat_model::Line, App};
pub(crate) use crate::call_wire::wire;
pub(crate) use crate::capture::{switch_source, Capture, Pending, VideoUi};

impl App {
    /// A microphone is running (not listen-only).
    pub(crate) fn mic_present(&self) -> bool {
        self.audio.as_ref().is_some_and(|(m, _)| matches!(m.status(), AudioStatus::Active { .. }))
    }

    /// A speaker is running (not silent).
    pub(crate) fn speaker_present(&self) -> bool {
        self.audio.as_ref().is_some_and(|(_, s)| matches!(s.status(), AudioStatus::Active { .. }))
    }

    /// A line in the chat of the call we are in: the group's chat, or the person's (video and audio problems).
    pub(crate) fn call_note(&mut self, text: String) {
        let chat = match (self.engine.group_call_id(), self.engine.call_state()) {
            (Some(group), _) => ChatId::GroupChat(group),
            (None, CallState::Active { peer, .. }) => ChatId::Direct(peer),
            _ => return,
        };
        let note = Line::system_note(text, format_time(chrono::Local::now()));
        self.add_line(chat, note);
    }

    /// Voice activity: in that mode the call sends only while the microphone is at or above the saved
    /// threshold; in the other modes the call sends always (push to talk has its own gate).
    pub(crate) fn apply_vad(&self) {
        let on = self.ptt.mode() == crate::mic_ui::Activation::VoiceActivity;
        self.engine.set_call_vad(on.then_some(self.devices.mic_threshold));
    }

    /// Open the microphone and speaker the first time a call needs them (kept alive here: their
    /// streams are not `Send`). If that fails the call still works, just without audio.
    pub(crate) fn ensure_audio(&mut self) {
        if self.audio.is_some() {
            return;
        }
        // Android asks now; until it is granted the microphone has no data, and `poll_audio` restarts it later.
        crate::platform::request_permission(crate::platform::Permission::Microphone);
        // The handles stay the same whatever happens to the devices: a call without a microphone
        // is listen-only, one without a speaker is silent, and `poll_audio` picks devices up later.
        let wanted = lancer_core::audio::devices::wanted_device(&self.devices.mic_device); // the settings choice, saved
        let (mic, speaker) = (MicSwitch::new(wanted), SpeakerSwitch::new(None));
        if mic.status() == AudioStatus::Nothing || speaker.status() == AudioStatus::Nothing {
            lancer_core::debuglog::warn(format!("call audio: microphone {:?}, speaker {:?}", mic.status(), speaker.status()));
        }
        self.engine.set_audio(mic.handle(), speaker.handle());
        self.audio = Some((mic, speaker));
    }

    /// A call did not start: close the microphone and speaker again, unless another call is using them.
    pub(crate) fn release_idle_audio(&mut self) {
        if self.engine.group_call_id().is_none() && matches!(self.engine.call_state(), CallState::Idle) {
            self.audio = None;
        }
    }

    /// About once a second: restart a device that failed or reappeared, and say so in the call.
    pub(crate) fn poll_audio(&mut self) {
        let Some((mic, speaker)) = &mut self.audio else { return };
        let changes = [(true, mic.poll()), (false, speaker.poll())];
        if !self.ui.upgrade().is_some_and(|ui| ui.get_call_active()) {
            return;
        }
        for (is_mic, status) in changes {
            let what = if is_mic { tr("Microphone") } else { tr("Speaker") };
            let note = match status {
                None => continue,
                Some(AudioStatus::Active { name, fell_back: true }) => tr_args("{} switched to {}", &[&what, &name]),
                Some(AudioStatus::Active { name, .. }) => tr_args("{}: {}", &[&what, &name]),
                Some(AudioStatus::Nothing) if is_mic => tr("No microphone available: you can listen, but not talk"),
                Some(AudioStatus::Nothing) => tr("No speaker available: you will not hear the call"),
            };
            self.call_note(note);
        }
    }

    /// The call events of `on_event`; other kinds are ignored.
    pub(crate) fn on_call_signal(&mut self, ev: Event) {
        match ev {
            Event::GroupCallStarted { group } => {
                lancer_core::debuglog::info(format!("group call started in {group}"));
                self.show_group_chat_bar()
            }
            Event::GroupCallPeerVideo { .. } => self.refresh_group_chat_video(),
            Event::GroupCallPeerJoined { .. } | Event::GroupCallPeerLeft { .. } => self.refresh_group_chat_bar(),
            Event::GroupCallEnded { group } => {
                lancer_core::debuglog::info(format!("group call ended in {group}"));
                self.hide_bar()
            }
            Event::GroupCallOngoing { group, count } => self.set_ongoing(group, count),
            Event::CallIncoming { from, video, .. } => self.show_call(&from, true, video),
            Event::CallEvent { chat, event } => self.on_call_event(chat, event),
            Event::CallStarted { peer, video, .. } => {
                lancer_core::debuglog::info(format!("call started with {peer}"));
                self.hide_call();
                self.set_call_face(&peer, video); // an answer can beat `ring`'s own `show_call`
                self.show_bar(&peer); // a video call: this starts our camera too
            }
            Event::CallPeerVideo { .. } => self.refresh_video(),
            Event::CallEnded { peer, reason, .. } => {
                lancer_core::debuglog::info(format!("call ended with {peer}"));
                // the other side hung up or the connection dropped during an active call: the same one
                // sound as our own hang-up (which plays in `call_wire::hang_up`); a ring that ends is silent
                let was_active = self.ui.upgrade().is_some_and(|ui| ui.get_call_active());
                if was_active && matches!(reason, lancer_core::call::EndReason::RemoteHangup | lancer_core::call::EndReason::ConnectionLost) {
                    self.play_hangup_cue();
                }
                self.hide_call();
                self.hide_bar();
            }
            _ => {}
        }
    }
}

/// Tell the others our video is on / off (group call or 1:1 call).
pub(crate) async fn set_video(engine: &Engine, on: bool) {
    if engine.group_call_id().is_some() {
        engine.set_group_video(on).await;
    } else {
        engine.set_call_video(on).await;
    }
}

/// Bring the video parts of the window in line with the call we are in.
pub(crate) fn refresh_any(app: &Rc<RefCell<App>>) {
    let mut a = app.borrow_mut();
    if a.engine.group_call_id().is_some() {
        a.refresh_group_chat_video();
    } else {
        a.refresh_video();
    }
}
