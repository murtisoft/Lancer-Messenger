//! The call bar, the video grid and the "ongoing group call" ribbon.

use std::{cell::RefCell, rc::Rc, time::Duration, time::Instant};
use slint::{ComponentHandle, Image, Model, VecModel};
use lancer_core::{identity::UserId, model::ChatId, video::slot::FrameSlot};
use crate::{i18n::tr, i18n::tr_args, capture::VideoUi, call_cues::start_cue, calls::set_video, video_view, view_data::initial_for, view_data::tint_for, App, CallTile, MainWindow};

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
    tr_args("Ongoing group call - {} - {}/{} - {}", &[name, &count.to_string(), &lancer_core::group_call::MAX_PARTICIPANTS.to_string(), &call_time_text(secs)])
}

impl App {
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
    pub(crate) fn ongoing_text(&self) -> String {
        match &self.selected {
            Some(ChatId::GroupChat(g)) if self.engine.group_call_id().is_none() => {
                let fallback = tr("group chat");
                let name = self.groups.iter().find(|x| x.id == *g).map_or(fallback.as_str(), |x| x.name.as_str());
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
        let title = tr_args("In call with {}", &[&self.display_name(peer)]);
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
            let name = if mine { tr("You") } else { self.display_name(id) };
            let live = if mine { self.me.avatar.clone() } else { self.known.get(id).and_then(|p| p.avatar.clone()) };
            let slot = match (mine, in_group) {
                (true, _) => self.capture_slot(),
                (false, true) => self.engine.group_peer_video(id),
                (false, false) => Some(self.engine.remote_video()),
            };
            // Keep the picture already shown while its slot still has one: no flash on a rebuild.
            let old = self.video.tile_ids.iter().position(|u| u == id).and_then(|i| model.row_data(i));
            let kept = old.filter(|t| t.has_frame && slot.as_ref().is_some_and(|s| s.latest().is_some()));
            rows.push(CallTile {
                initial: initial_for(&name).into(),
                tint: tint_for(&id.0),
                avatar: self.avatar_of(id, live.as_deref()),
                name: name.into(),
                has_frame: kept.is_some(),
                frame: kept.map(|t| t.frame).unwrap_or_default(),
            });
            order.borrow_mut().push(id.clone());
            if let Some(slot) = slot {
                self.video.tile_views.push(video_view::pump(slot, tile_updater(model.clone(), order.clone(), id.clone(), ui.as_weak())));
            }
        }
        // The grid only shows while somebody's camera or screen is on (the call bar alone covers audio).
        ui.set_call_grid_visible(rows.iter().any(|t| t.has_frame));
        model.set_vec(rows);
        self.video.tile_ids = ids;
    }

    /// Stop capturing and viewing, hide the video parts of the window.
    pub(crate) fn stop_video(&mut self) {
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
        let local = local || self.video.is_on(); // the engine may not know yet
        self.show_video_flags(&ui, local);
    }

    /// Camera / Share buttons and the sidebar toggle show the call's local video state.
    pub(crate) fn show_video_flags(&self, ui: &MainWindow, local: bool) {
        ui.set_call_camera_on(local && self.video.camera_on());
        ui.set_call_sharing(local && self.video.sharing());
        ui.set_camera_off(!local); // the sidebar toggle shows the call's video state
    }

    /// Where our outgoing picture goes: the group call's feed in a group chat call, else the 1:1 call's slot.
    pub(crate) fn capture_slot(&self) -> Option<FrameSlot> {
        if self.engine.group_call_id().is_some() {
            self.engine.group_video_feed()
        } else {
            Some(self.engine.video_source())
        }
    }

    /// Bar text of our group call: group name and the other participants.
    pub(crate) fn group_chat_bar_title(&self) -> String {
        let group = self.engine.group_call_id();
        let fallback = tr("group chat");
        let name = group.and_then(|g| self.groups.iter().find(|x| x.id == g)).map_or(fallback.as_str(), |g| g.name.as_str());
        let others: Vec<String> = self.engine.group_call_participants().iter().filter(|u| **u != self.me.id).map(|u| self.display_name(u)).collect();
        if others.is_empty() {
            tr_args("Group call \u{b7} {} \u{b7} waiting for others", &[name])
        } else {
            tr_args("Group call \u{b7} {} \u{b7} {} (+you)", &[name, &others.join(", ")])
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
        let local = self.video.is_on() || self.engine.group_call_members().iter().any(|m| m.video && m.id == self.me.id);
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

    pub(crate) fn start_bar(&mut self, title: String, video: bool) {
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
        if video && !self.video.is_on() {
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

    pub(crate) fn hide_bar(&mut self) {
        self.call_timer.stop();
        self.stop_video();
        self.audio = None; // closes the microphone and speaker streams (the next call reopens them)
        crate::platform::set_call_audio(false);
        crate::platform::set_keep_alive(self.keep_running, false); // Android: back to the quiet notification, or off
        self.set_call_chat(None);
        self.video.log_stats("hang-up");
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
}

/// Copies a picture of `id` into its row of the tile model (the row is found by id: the order changes).
pub(crate) fn tile_updater(model: Rc<VecModel<CallTile>>, order: Rc<RefCell<Vec<UserId>>>, id: UserId, ui: slint::Weak<MainWindow>) -> impl Fn(Option<Image>) + 'static {
    move |image| {
        let Some(i) = order.borrow().iter().position(|u| *u == id) else { return };
        let Some(mut tile) = model.row_data(i) else { return };
        tile.has_frame = image.is_some();
        if let Some(image) = image {
            tile.frame = image;
        }
        model.set_row_data(i, tile);
        if let Some(ui) = ui.upgrade() {
            ui.set_call_grid_visible(model.iter().any(|t| t.has_frame));
        }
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
