//! Call UI glue: the ringing overlay, ringtones and opening the audio devices. The call itself
//! (signals, UDP, voice session) lives in `lancer_core::engine`; this file only reacts to its events.

use std::{cell::RefCell, rc::Rc, time::{Duration, Instant}};

use slint::{ComponentHandle, Image, Model, VecModel};
use lancer_core::{
    audio::{
        switch::{MicSwitch, SpeakerSwitch, Status as AudioStatus},
        util::TalkWhileMuted,
    },
    call::CallState,
    engine::Engine,
    identity::UserId,
    model::{ChatId, Status},
    video::{
        camera::CameraCapture,
        screen::{ScreenCapture, DEFAULT_FPS},
        slot::FrameSlot,
        devices::Choice,
        sources::VideoSource,
        still::StillCapture,
    },
};

use crate::call_cues::{hangup_cue, start_cue, toggle_cue, Toggle as CueToggle};
use crate::{
    chat_model::{format_time, Line},
    sound::Sound,
    still_avatar::Look,
    sources, video_view,
    view_data::{initial_for, tint_for},
    App, CallTile, MainWindow,
};

/// Where our outgoing picture comes from: a camera or a screen / window grab. Either one writes
/// into `engine.video_source()`; dropping it stops it.
enum Capture {
    // the payloads are guards: dropping them stops the capture
    Camera(#[allow(dead_code)] CameraCapture),
    Screen(#[allow(dead_code)] ScreenCapture),
    /// The still image (black picture with our avatar); counts as a camera.
    Still(#[allow(dead_code)] StillCapture),
}

impl Capture {
    fn is_camera(&self) -> bool {
        matches!(self, Capture::Camera(_) | Capture::Still(_))
    }
}

/// Video state of the UI during a call (lives in `App`).
#[derive(Default)]
pub(crate) struct VideoUi {
    capture: Option<Capture>,
    /// The call grid: the tile model shown in the window and the timers feeding its tiles (~15 fps).
    tiles: Option<Rc<VecModel<CallTile>>>,
    tile_views: Vec<slint::Timer>,
}

/// Call length for the bar: `mm:ss`, or `h:mm:ss` from one hour on.
pub(crate) fn call_time_text(secs: u64) -> String {
    if secs >= 3600 {
        format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
    } else {
        format!("{:02}:{:02}", secs / 60, secs % 60)
    }
}

/// The ribbon of a group chat with a running group call: "Ongoing group call - Book Club - 2/8 - 03:07".
pub(crate) fn ongoing_call_text(name: &str, count: usize, secs: u64) -> String {
    format!("Ongoing group call - {name} - {count}/{} - {}", lancer_core::group_call::MAX_PARTICIPANTS, call_time_text(secs))
}

impl App {
    /// Sounds play only when they are on and we are not Busy.
    fn sound_allowed(&self) -> bool {
        self.sound_on && self.me.status != Status::Busy
    }

    /// Short cue sound (mute, deafen...), not when Busy or sound is off.
    fn cue(&self, sound: Sound) {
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
        let (camera_on, mic_on, speaker_on) = (self.video.capture.is_some(), !ui.get_mic_off() && self.mic_present(), !ui.get_speaker_off() && self.speaker_present());
        if let Some(sound) = hangup_cue(camera_on, mic_on, speaker_on) {
            self.cue(sound);
        }
    }

    /// A microphone is running (not listen-only).
    pub(crate) fn mic_present(&self) -> bool {
        self.audio.as_ref().is_some_and(|(m, _)| matches!(m.status(), AudioStatus::Active { .. }))
    }

    /// A speaker is running (not silent).
    pub(crate) fn speaker_present(&self) -> bool {
        self.audio.as_ref().is_some_and(|(_, s)| matches!(s.status(), AudioStatus::Active { .. }))
    }

    /// The call belongs to `chat` (or no call any more): its frame shows only while that chat is open.
    pub(crate) fn set_call_chat(&mut self, chat: Option<ChatId>) {
        self.call_chat = chat;
        self.refresh_call_here();
    }

    pub(crate) fn refresh_call_here(&self) {
        if let Some(ui) = self.ui.upgrade() {
            ui.set_call_here(self.call_chat.is_some() && self.call_chat == self.selected);
            ui.set_ongoing_call(self.ongoing_text().into());
        }
    }

    /// Ribbon text of the open group chat: its call runs and we are not in a group call ourselves.
    fn ongoing_text(&self) -> String {
        match &self.selected {
            Some(ChatId::GroupChat(g)) if self.engine.group_call_id().is_none() => {
                let name = self.groups.iter().find(|x| x.id == *g).map_or("group chat", |x| x.name.as_str());
                let secs = self.ongoing_since.get(g).map_or(0, |t| t.elapsed().as_secs());
                self.ongoing_calls.get(g).map(|n| ongoing_call_text(name, *n, secs)).unwrap_or_default()
            }
            _ => String::new(),
        }
    }

    /// `count` people are in the group call of `group` (0 = over), and we are not.
    pub(crate) fn set_ongoing(&mut self, group: uuid::Uuid, count: usize) {
        if count == 0 {
            self.ongoing_calls.remove(&group);
            self.ongoing_since.remove(&group);
        } else {
            self.ongoing_calls.insert(group, count);
            self.ongoing_since.entry(group).or_insert_with(Instant::now);
        }
        self.refresh_call_here();
    }

    /// The ribbon's timer ticks (called twice a second; Slint only redraws when the text changed).
    pub(crate) fn refresh_ongoing(&self) {
        if let Some(ui) = self.ui.upgrade() {
            ui.set_ongoing_call(self.ongoing_text().into());
        }
    }

    /// The call is active: show the bar for `peer` and start its clock.
    pub(crate) fn show_bar(&mut self, peer: &UserId) {
        self.set_call_chat(Some(ChatId::Direct(peer.clone())));
        let title = format!("In call with {}", self.display_name(peer));
        let video = self.ui.upgrade().is_some_and(|ui| ui.get_call_is_video());
        self.start_bar(title, video);
        // 1:1 calls can carry video: Camera / Share buttons and the two picture views
        if let Some(ui) = self.ui.upgrade() {
            ui.set_call_video_buttons(true);
        }
        self.refresh_call_tiles();
        self.refresh_video();
    }

    /// (Re)build the call grid for the current call: one tile per participant (us included), the peer's
    /// avatar until their video arrives, then their picture. 1:1 calls show them and us; group chat calls
    /// show everybody in the call. Each tile is fed by a timer copying the latest picture of its slot.
    pub(crate) fn refresh_call_tiles(&mut self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let in_group = self.engine.group_call_id().is_some();
        let ids: Vec<UserId> = if in_group {
            self.engine.group_call_members().into_iter().map(|m| m.id).collect()
        } else if let Some(ChatId::Direct(peer)) = self.call_chat.clone() {
            vec![peer, self.me.id.clone()]
        } else {
            return;
        };
        let model = self
            .video
            .tiles
            .get_or_insert_with(|| {
                let m = Rc::new(VecModel::<CallTile>::default());
                ui.set_call_tiles(m.clone().into());
                m
            })
            .clone();
        self.video.tile_views.clear();
        let order: Rc<RefCell<Vec<UserId>>> = Rc::default();
        let mut rows = Vec::new();
        for id in &ids {
            let mine = *id == self.me.id;
            let name = if mine { "You".to_string() } else { self.display_name(id) };
            let live = if mine { self.me.avatar.clone() } else { self.known.get(id).and_then(|p| p.avatar.clone()) };
            rows.push(CallTile {
                initial: initial_for(&name).into(),
                tint: tint_for(&id.0),
                avatar: self.avatar_of(id, live.as_deref()),
                name: name.into(),
                frame: Image::default(),
                has_frame: false,
            });
            order.borrow_mut().push(id.clone());
            let slot = match (mine, in_group) {
                (true, _) => self.capture_slot(),
                (false, true) => self.engine.group_peer_video(id),
                (false, false) => Some(self.engine.remote_video()),
            };
            if let Some(slot) = slot {
                self.video.tile_views.push(video_view::pump(slot, tile_updater(model.clone(), order.clone(), id.clone())));
            }
        }
        model.set_vec(rows);
        ui.set_call_grid_visible(true);
    }

    /// Stop capturing and viewing, hide the video parts of the window.
    fn stop_video(&mut self) {
        self.video = VideoUi::default();
        if let Some(ui) = self.ui.upgrade() {
            ui.set_call_video_buttons(false);
            ui.set_call_camera_on(false);
            ui.set_call_sharing(false);
            ui.set_call_grid_visible(false);
        }
    }

    /// Bring the Camera / Share buttons and the video panel in line with the engine's video flags.
    pub(crate) fn refresh_video(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let (local, _remote) = self.engine.call_video();
        let local = local || self.video.capture.is_some(); // the engine may not know yet
        self.show_video_flags(&ui, local);
    }

    /// Camera / Share buttons and the sidebar toggle show the call's local video state.
    fn show_video_flags(&self, ui: &MainWindow, local: bool) {
        ui.set_call_camera_on(local && self.video.capture.as_ref().is_some_and(Capture::is_camera));
        ui.set_call_sharing(local && matches!(self.video.capture, Some(Capture::Screen(_))));
        ui.set_camera_off(!local); // the sidebar toggle shows the call's video state
    }

    /// Start grabbing `choice` into the engine's outgoing slot (stops the previous source first).
    /// A source that cannot be opened (camera busy or unplugged) is replaced by the still image;
    /// `Ok(true)` says that happened (a still image that was asked for is `Ok(false)`).
    fn start_capture(&mut self, choice: Choice) -> Result<bool, String> {
        self.video.capture = None;
        let slot = self.capture_slot().ok_or_else(|| "group video needs the audio devices".to_string())?;
        let open = |choice: Choice, slot: FrameSlot, look: &Look| -> Result<Capture, String> {
            slot.clear();
            match choice {
                Choice::Still => Ok(Capture::Still(StillCapture::start(look.frame(), slot))),
                Choice::Source(VideoSource::Camera(index)) => CameraCapture::start(index, slot).map(Capture::Camera).map_err(|e| format!("{e:#}")),
                Choice::Source(VideoSource::Screen(screen)) => ScreenCapture::start(screen, slot, DEFAULT_FPS).map(Capture::Screen).map_err(|e| format!("{e:#}")),
            }
        };
        let look = Look::of(&self.me);
        let mut fell_back = false;
        let capture = open(choice, slot.clone(), &look).or_else(|e| {
            fell_back = true;
            lancer_core::debuglog::warn(format!("video source: {e}; using the still image"));
            open(Choice::Still, slot, &look)
        });
        self.video.capture = Some(capture?);
        Ok(fell_back)
    }

    /// Stop our outgoing picture; says whether it was a camera.
    fn stop_capture(&mut self) -> bool {
        let was_on = self.video.capture.is_some();
        self.video.capture = None;
        if let Some(slot) = self.capture_slot() {
            slot.clear();
        }
        was_on
    }

    /// Where our outgoing picture goes: the group call's feed in a group chat call, else the 1:1 call's slot.
    pub(crate) fn capture_slot(&self) -> Option<FrameSlot> {
        if self.engine.group_call_id().is_some() {
            self.engine.group_video_feed()
        } else {
            Some(self.engine.video_source())
        }
    }

    /// The call started with our video on (we rang with video): open the first camera.
    /// Says whether the camera (or the chosen still image) really started; no sound here (`start_bar` plays it).
    pub(crate) fn start_default_camera(&mut self) -> bool {
        let started = match self.start_capture(self.cam_choice) {
            Ok(fell_back) => !fell_back,
            Err(e) => {
                lancer_core::debuglog::warn(format!("video call without camera: {e}"));
                let engine = self.engine.clone();
                let _ = slint::spawn_local(async move { set_video(&engine, false).await });
                false
            }
        };
        self.refresh_video();
        started
    }

    /// A line in the chat of the call we are in: the group's chat, or the person's (video and audio problems).
    fn call_note(&mut self, text: String) {
        let chat = match (self.engine.group_call_id(), self.engine.call_state()) {
            (Some(group), _) => ChatId::GroupChat(group),
            (None, CallState::Active { peer, .. }) => ChatId::Direct(peer),
            _ => return,
        };
        let note = Line::system_note(text, format_time(chrono::Local::now()));
        self.add_line(chat, note);
    }

    /// Bar text of our group call: group name and the other participants.
    fn group_chat_bar_title(&self) -> String {
        let group = self.engine.group_call_id();
        let name = group.and_then(|g| self.groups.iter().find(|x| x.id == g)).map_or("group chat", |g| g.name.as_str());
        let others: Vec<String> = self.engine.group_call_participants().iter().filter(|u| **u != self.me.id).map(|u| self.display_name(u)).collect();
        if others.is_empty() {
            format!("Group call \u{b7} {name} \u{b7} waiting for others")
        } else {
            format!("Group call \u{b7} {name} \u{b7} {} (+you)", others.join(", "))
        }
    }

    /// We joined a group call: show the bar with its participants and start the clock.
    pub(crate) fn show_group_chat_bar(&mut self) {
        self.set_call_chat(self.engine.group_call_id().map(ChatId::GroupChat));
        if let Some(group) = self.engine.group_call_id() {
            self.ongoing_since.entry(group).or_insert_with(Instant::now); // the ribbon's timer if we leave and the call goes on
        }
        let title = self.group_chat_bar_title();
        let video = std::mem::take(&mut self.video_on_join); // joined with the video button: camera on from the start
        self.start_bar(title, video);
        if let Some(ui) = self.ui.upgrade() {
            ui.set_call_video_buttons(true);
        }
        self.refresh_group_chat_video();
    }

    /// Rebuild the group video grid: one tile for each participant (us included) whose video is on.
    pub(crate) fn refresh_group_chat_video(&mut self) {
        let Some(ui) = self.ui.upgrade() else { return };
        if self.engine.group_call_id().is_none() {
            return;
        }
        // Our own picture counts as soon as the capture runs (the engine learns our flag a moment later).
        let local = self.video.capture.is_some() || self.engine.group_call_members().iter().any(|m| m.video && m.id == self.me.id);
        self.refresh_call_tiles();
        self.show_video_flags(&ui, local);
    }

    /// Someone joined or left our group call: refresh the participant list in the bar.
    pub(crate) fn refresh_group_chat_bar(&mut self) {
        let title = self.group_chat_bar_title();
        if let Some(ui) = self.ui.upgrade() {
            if ui.get_call_active() {
                ui.set_call_name(title.as_str().into());
            }
        }
        self.refresh_group_chat_video(); // somebody came or went: their tile too
    }

    fn start_bar(&mut self, title: String, video: bool) {
        self.stop_video();
        let Some(ui) = self.ui.upgrade() else { return };
        ui.set_call_name(title.as_str().into());
        // The toggles may have been changed in the settings and forgotten: every call starts with the
        // microphone and speaker on, and the camera on for a video call only.
        ui.set_mic_off(false);
        ui.set_speaker_off(false);
        ui.set_camera_off(!video);
        ui.set_call_muted(false);
        ui.set_call_deafened(false);
        self.engine.set_call_muted(false);
        self.engine.set_call_deafened(false);
        // push to talk: closed until the talk key goes down (never when the key is cleared)
        self.engine.set_call_ptt_gate(self.ptt.gate_closed() && self.keys.chord(crate::keybinds::Action::Mic).is_some());
        self.apply_vad();
        ui.set_call_time(call_time_text(0).into());
        ui.set_call_active(true);
        crate::platform::set_keep_alive(true, true); // Android: keep recording with the screen off
        crate::platform::set_call_audio(true); // Android: call volume, echo cancelling, loudspeaker
        let (weak, start) = (self.ui.clone(), Instant::now());
        self.call_timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_call_time(call_time_text(start.elapsed().as_secs()).into());
            }
        });
        let mut camera_started = false;
        if video && self.video.capture.is_none() {
            camera_started = self.start_default_camera();
            if self.video.capture.is_some() {
                let engine = self.engine.clone();
                let _ = slint::spawn_local(async move { set_video(&engine, true).await }); // tell the others
            }
        }
        // ONE sound for the call start (caller and callee, 1:1 and group); the toggle resets above are silent
        if let Some(sound) = start_cue(video, self.mic_present(), self.speaker_present(), camera_started) {
            self.cue(sound);
        }
    }

    /// Voice activity: in that mode the call sends only while the microphone is at or above the saved
    /// threshold; in the other modes the call sends always (push to talk has its own gate).
    pub(crate) fn apply_vad(&self) {
        let on = self.ptt.mode() == crate::mic_ui::Activation::VoiceActivity;
        self.engine.set_call_vad(on.then_some(self.devices.mic_threshold));
    }

    pub(crate) fn hide_bar(&mut self) {
        self.call_timer.stop();
        self.stop_video();
        self.audio = None; // closes the microphone and speaker streams (the next call reopens them)
        crate::platform::set_call_audio(false);
        crate::platform::set_keep_alive(self.keep_running, false); // Android: back to the quiet notification, or off
        self.set_call_chat(None);
        if let Some(ui) = self.ui.upgrade() {
            ui.set_call_active(false);
            // every toggle is back to on (a mute or deafen from the call must not outlive it)
            ui.set_call_muted(false);
            ui.set_call_deafened(false);
            ui.set_mic_off(false);
            ui.set_speaker_off(false);
            ui.set_camera_off(false); // the camera stopped with the call; the toggle is back to its default (on)
        }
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

    /// About once a second: restart a device that failed or reappeared, and say so in the call.
    pub(crate) fn poll_audio(&mut self) {
        let Some((mic, speaker)) = &mut self.audio else { return };
        let changes = [("Microphone", mic.poll()), ("Speaker", speaker.poll())];
        if !self.ui.upgrade().is_some_and(|ui| ui.get_call_active()) {
            return;
        }
        for (what, status) in changes {
            let note = match status {
                None => continue,
                Some(AudioStatus::Active { name, fell_back: true }) => format!("{what} switched to {name}"),
                Some(AudioStatus::Active { name, .. }) => format!("{what}: {name}"),
                Some(AudioStatus::Nothing) if what == "Microphone" => "No microphone available: you can listen, but not talk".to_string(),
                Some(AudioStatus::Nothing) => "No speaker available: you will not hear the call".to_string(),
            };
            self.call_note(note);
        }
    }

    /// Show the ringing prompt in the call frame of `peer`'s chat and start the ringtone (silent when Busy or sound is off).
    pub(crate) fn show_call(&mut self, peer: &UserId, incoming: bool, video: bool) {
        self.set_call_chat(Some(ChatId::Direct(peer.clone())));
        let name = self.display_name(peer);
        let live = self.known.get(peer).and_then(|p| p.avatar.clone());
        let picture = self.avatar_of(peer, live.as_deref());
        if let Some(ui) = self.ui.upgrade() {
            ui.set_call_name(name.as_str().into());
            ui.set_call_initial(initial_for(&name).into());
            ui.set_call_tint(tint_for(&peer.0));
            ui.set_call_avatar(picture);
            ui.set_call_incoming(incoming);
            ui.set_call_is_video(video);
            ui.set_call_ringing(true);
        }
        if self.sound_allowed() {
            if let Some(player) = &self.sound {
                player.start_loop(if incoming { Sound::RingIn } else { Sound::RingOut });
            }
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

/// Voice button, Accept, Decline/Cancel, call bar buttons. Returns the "talking while muted"
/// timer: the caller must keep it alive (dropping it stops the hint).
pub(crate) fn wire(ui: &MainWindow, app: &Rc<RefCell<App>>, engine: &Engine) -> slint::Timer {
    ui.on_call_voice({
        let (app, engine) = (app.clone(), engine.clone());
        move || {
            let selected = app.borrow().selected.clone();
            let peer = match selected {
                Some(ChatId::Direct(peer)) => peer,
                Some(ChatId::GroupChat(group)) => return join_group_call(&app, &engine, group, false),
                None => return,
            };
            ring(&app, &engine, peer, false);
        }
    });
    // Video button: in a direct chat ring with video (our camera opens when the call starts); in a group
    // chat join (or start) the group call with our camera on.
    ui.on_call_video({
        let (app, engine) = (app.clone(), engine.clone());
        move || {
            let selected = app.borrow().selected.clone(); // (a borrow kept in the `if let` would clash with `ring`)
            match selected {
                Some(ChatId::Direct(peer)) => ring(&app, &engine, peer, true),
                Some(ChatId::GroupChat(group)) => join_group_call(&app, &engine, group, true),
                None => {}
            }
        }
    });
    ui.on_call_camera_clicked({
        let (app, engine) = (app.clone(), engine.clone());
        move || {
            let Some(ui) = app.borrow().ui.upgrade() else { return };
            if ui.get_call_camera_on() {
                stop_source(&app, &engine);
                return;
            }
            let choice = app.borrow().cam_choice; // the source chosen in the settings
            switch_source(&app, &engine, choice);
        }
    });
    ui.on_call_share_clicked({
        let (app, engine) = (app.clone(), engine.clone());
        move || {
            let Some(ui) = app.borrow().ui.upgrade() else { return };
            if ui.get_call_sharing() {
                stop_source(&app, &engine);
            } else {
                sources::open_picker(&ui);
            }
        }
    });
    sources::wire(ui, {
        let (app, engine) = (app.clone(), engine.clone());
        move |source| switch_source(&app, &engine, Choice::Source(source))
    });
    ui.on_call_accept({
        let (app, engine) = (app.clone(), engine.clone());
        move || {
            app.borrow_mut().ensure_audio();
            app.borrow_mut().open_call_chat(); // the call's chat comes to the front
            let engine = engine.clone();
            let _ = slint::spawn_local(async move { engine.accept_call().await });
        }
    });
    // `hangup` declines a ringing-in call and cancels a ringing-out one; it also ends an active call.
    ui.on_call_decline({
        let (app, engine) = (app.clone(), engine.clone());
        move || hang_up(&app, &engine)
    });
    ui.on_call_hangup({
        let (app, engine) = (app.clone(), engine.clone());
        move || hang_up(&app, &engine)
    });
    ui.on_call_mute_clicked({
        let (app, engine) = (app.clone(), engine.clone());
        move || {
            let Some(ui) = app.borrow().ui.upgrade() else { return };
            let on = !ui.get_call_muted();
            ui.set_call_muted(on);
            ui.set_mic_off(on);
            engine.set_call_muted(on);
            let a = app.borrow();
            if let Some(s) = toggle_cue(CueToggle::Mic, on, a.mic_present()) {
                a.cue(s);
            }
        }
    });
    ui.on_call_speaker_clicked({
        let (app, engine) = (app.clone(), engine.clone());
        move || {
            let Some(ui) = app.borrow().ui.upgrade() else { return };
            let on = !ui.get_call_deafened();
            ui.set_call_deafened(on);
            ui.set_speaker_off(on);
            engine.set_call_deafened(on);
            let a = app.borrow();
            if let Some(s) = toggle_cue(CueToggle::Speaker, on, a.speaker_present()) {
                a.cue(s);
            }
        }
    });

    // Sidebar toggles: in a call they press the matching call button; outside calls they only keep
    // the state (`start_bar` applies it when the next call starts).
    ui.on_mic_off_changed({
        let (weak, app) = (ui.as_weak(), app.clone());
        move |off| {
            let Some(ui) = weak.upgrade() else { return };
            if !ui.get_call_active() {
                test_cue(&ui, &app, toggle_cue(CueToggle::Mic, off, true));
            } else if ui.get_call_muted() != off {
                ui.invoke_call_mute_clicked();
            }
        }
    });
    ui.on_speaker_off_changed({
        let (weak, app) = (ui.as_weak(), app.clone());
        move |off| {
            let Some(ui) = weak.upgrade() else { return };
            if !ui.get_call_active() {
                test_cue(&ui, &app, toggle_cue(CueToggle::Speaker, off, true));
            } else if ui.get_call_deafened() != off {
                ui.invoke_call_speaker_clicked();
            }
        }
    });
    ui.on_camera_off_changed({
        let (weak, app) = (ui.as_weak(), app.clone());
        move |off| {
            let Some(ui) = weak.upgrade() else { return };
            if !ui.get_call_active() {
                test_cue(&ui, &app, Some(if off { Sound::CamOff } else { Sound::CamOn }));
                return;
            }
            let video_on = ui.get_call_camera_on() || ui.get_call_sharing();
            if video_on == off {
                if ui.get_call_sharing() {
                    ui.invoke_call_share_clicked(); // sharing: the same button stops it
                } else {
                    ui.invoke_call_camera_clicked();
                }
            }
        }
    });

    // (The settings mic test, which mutes us in the call, is wired in `mic_settings.rs`.)

    // "You are talking while muted" hint: while the mic is silenced in a call, look at the mic level every 100 ms.
    let timer = slint::Timer::default();
    let (weak, app, engine) = (ui.as_weak(), app.clone(), engine.clone());
    let mut detector = TalkWhileMuted::default();
    let mut ticks = 0u32;
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(100), move || {
        let Some(ui) = weak.upgrade() else { return };
        ticks += 1;
        if ticks % 10 == 0 {
            app.borrow_mut().poll_audio(); // devices unplugged / plugged in
            app.borrow_mut().poll_sound(); // sound output unplugged / changed; ringtone follows the settings
            poll_camera(&app, &engine);
        }
        // Nothing is sent: muted, a mic test running, or push to talk with the key up (voice activity: never).
        let silenced = ui.get_call_active() && {
            let a = app.borrow();
            ui.get_call_muted()
                || engine.call_mic_silenced()
                || (a.ptt.gate_closed() && a.keys.chord(crate::keybinds::Action::Mic).is_some())
        };
        if !silenced {
            detector.hush();
            return;
        }
        if detector.update(engine.call_mic_level(), 100) {
            app.borrow().cue(Sound::MutedTalk);
        }
    });
    timer
}

/// Outside calls the sidebar toggles (and their hotkeys) sound only while the user is trying them
/// out: on the settings page or during a mic / camera test.
fn test_cue(ui: &MainWindow, app: &Rc<RefCell<App>>, sound: Option<Sound>) {
    let trying = ui.get_pane() == crate::Pane::Settings || ui.get_mic_testing() || ui.get_cam_preview_has();
    if let Some(sound) = sound.filter(|_| trying) {
        app.borrow().cue(sound);
    }
}

/// End whatever call there is: decline, cancel, hang up; the bar's Hang up also leaves a group call.
fn hang_up(app: &Rc<RefCell<App>>, engine: &Engine) {
    // one off sound, only for an active call (1:1 or group), not for declining or cancelling a ring
    let active = engine.group_call_id().is_some() || matches!(engine.call_state(), CallState::Active { .. });
    if active {
        app.borrow().play_hangup_cue();
    }
    let engine = engine.clone();
    let _ = slint::spawn_local(async move {
        engine.hangup().await;
        engine.leave_group_call().await;
    });
}

/// Join (or start) the group call of `group`, with our camera on if `video`; the bar appears on
/// `Event::GroupCallStarted` (`show_group_chat_bar` reads `video_on_join`).
fn join_group_call(app: &Rc<RefCell<App>>, engine: &Engine, group: uuid::Uuid, video: bool) {
    {
        let mut a = app.borrow_mut();
        a.video_on_join = video;
        a.ensure_audio();
    }
    let (app, engine) = (app.clone(), engine.clone());
    let _ = slint::spawn_local(async move {
        if let Err(e) = engine.join_group_call(group).await {
            let mut a = app.borrow_mut();
            a.video_on_join = false;
            let note = Line::system_note(format!("Call failed: {e}"), format_time(chrono::Local::now()));
            a.add_line(ChatId::GroupChat(group), note);
        }
    });
}

/// Ring `peer` (with video or without); the overlay shows while it rings.
fn ring(app: &Rc<RefCell<App>>, engine: &Engine, peer: UserId, video: bool) {
    app.borrow_mut().ensure_audio();
    let (app, engine) = (app.clone(), engine.clone());
    let _ = slint::spawn_local(async move {
        match engine.start_call(&peer, video).await {
            // (the peer may have answered before we got here: then the bar is already up)
            Ok(_) if matches!(engine.call_state(), CallState::RingingOut { .. }) => app.borrow_mut().show_call(&peer, false, video),
            Ok(_) => {}
            Err(e) => {
                let note = Line::system_note(format!("Call failed: {e}"), format_time(chrono::Local::now()));
                app.borrow_mut().add_line(ChatId::Direct(peer), note);
            }
        }
    });
}

/// Send `choice` (camera, screen or window) from now on: start it, then tell the peer our video is on.
pub(crate) fn switch_source(app: &Rc<RefCell<App>>, engine: &Engine, choice: Choice) {
    let video_was_off = app.borrow().video.capture.is_none();
    let started = app.borrow_mut().start_capture(choice);
    let (app, engine) = (app.clone(), engine.clone());
    let _ = slint::spawn_local(async move {
        match started {
            Ok(fell_back) => {
                set_video(&engine, true).await;
                engine.force_video_keyframe(); // new source: everyone gets a keyframe at once
                // any source that really started, and only from "video off"
                if video_was_off && !fell_back {
                    app.borrow().cue(Sound::CamOn);
                }
            }
            Err(e) => {
                set_video(&engine, false).await;
                app.borrow_mut().call_note(format!("Video failed: {e}"));
            }
        }
        refresh_any(&app);
    });
}

/// About once a second: a camera that died during the call (unplugged, or taken by another app) is
/// replaced by the still image, so the others do not keep looking at its last picture.
fn poll_camera(app: &Rc<RefCell<App>>, engine: &Engine) {
    let dead = matches!(&app.borrow().video.capture, Some(Capture::Camera(c)) if !c.is_running());
    if dead {
        lancer_core::debuglog::warn(format!("the camera stopped during the call; using the still image"));
        app.borrow_mut().call_note("The camera stopped; showing the still image instead.".to_string());
        app.borrow().cue(Sound::CamOff);
        switch_source(app, engine, Choice::Still);
    }
}

/// Stop sending our video (camera off / stop sharing); the peer is told.
fn stop_source(app: &Rc<RefCell<App>>, engine: &Engine) {
    let was_on = app.borrow_mut().stop_capture();
    let (app, engine) = (app.clone(), engine.clone());
    let _ = slint::spawn_local(async move {
        set_video(&engine, false).await;
        if was_on {
            app.borrow().cue(Sound::CamOff);
        }
        refresh_any(&app);
    });
}

/// Tell the others our video is on / off (group call or 1:1 call).
async fn set_video(engine: &Engine, on: bool) {
    if engine.group_call_id().is_some() {
        engine.set_group_video(on).await;
    } else {
        engine.set_call_video(on).await;
    }
}

/// Bring the video parts of the window in line with the call we are in.
fn refresh_any(app: &Rc<RefCell<App>>) {
    let mut a = app.borrow_mut();
    if a.engine.group_call_id().is_some() {
        a.refresh_group_chat_video();
    } else {
        a.refresh_video();
    }
}

/// Copies a picture of `id` into its row of the tile model (the row is found by id: the order changes).
fn tile_updater(model: Rc<VecModel<CallTile>>, order: Rc<RefCell<Vec<UserId>>>, id: UserId) -> impl Fn(Option<Image>) + 'static {
    move |image| {
        let Some(i) = order.borrow().iter().position(|u| *u == id) else { return };
        let Some(mut tile) = model.row_data(i) else { return };
        tile.has_frame = image.is_some();
        if let Some(image) = image {
            tile.frame = image;
        }
        model.set_row_data(i, tile);
    }
}

#[cfg(test)]
mod ongoing_tests {
    use super::*;

    #[test]
    fn call_time_switches_to_hours() {
        assert_eq!(call_time_text(0), "00:00");
        assert_eq!(call_time_text(59), "00:59");
        assert_eq!(call_time_text(3599), "59:59");
        assert_eq!(call_time_text(3600), "1:00:00");
        assert_eq!(call_time_text(3661), "1:01:01");
    }

    #[test]
    fn the_ribbon_shows_the_capacity() {
        assert_eq!(ongoing_call_text("Club", 1, 0), "Ongoing group call - Club - 1/8 - 00:00");
        assert_eq!(ongoing_call_text("Club", 8, 187), "Ongoing group call - Club - 8/8 - 03:07");
    }
}
