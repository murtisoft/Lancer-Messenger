//! Engine events and notifications as methods of `App`: what each `Event` does to the UI state, plus the
//! sounds, toasts and incoming messages that come with them.

use lancer_core::{
    engine::Event,
    identity::UserId,
    model::{ChatId, Message},
    notify::NotifyEvent,
    presence::PresenceEvent,
};

use crate::{
    chat_model::{format_time, Line},
    platform::NotifyChannel,
    sound, toast,
    view_data::fallback_name,
    App,
};

impl App {
    /// Sound for a notification, unless Busy or it is for the chat on screen.
    pub(crate) fn on_notify(&self, ev: &NotifyEvent) {
        self.flash_taskbar(ev);
        // a nudge also arrives through `on_nudge_received`, which notifies Android itself
        let skip = cfg!(target_os = "android") && matches!(ev, NotifyEvent::Nudge { .. });
        let who = match ev {
            NotifyEvent::IncomingCall { from } | NotifyEvent::FileOffer { from } | NotifyEvent::Nudge { from } => Some(from),
            _ => None,
        };
        if let Some((title, body)) = who.filter(|_| !skip).and_then(|id| toast::event_content(ev, &self.display_name(id))) {
            let calls = matches!(ev, NotifyEvent::IncomingCall { .. });
            let channel = if calls { NotifyChannel::Calls } else { NotifyChannel::Messages };
            // a ringing call already fills the screen when the window is visible: only the hidden rule applies
            let chat = who.map(|id| ChatId::Direct(id.clone()));
            self.toast(channel, chat.as_ref().filter(|_| !calls), chat.as_ref(), &title, &body);
        }
        if !self.sound_on || matches!(ev, NotifyEvent::IncomingCall { .. }) {
            return; // incoming calls ring in a loop from `show_call`
        }
        let Some(player) = &self.sound else { return };
        // the open chat only counts while the Chat pane is showing (not Settings / invite) in a focused window;
        // a message for any other chat sounds anyway
        let focused = if self.chat_on_screen() && self.window_focused() { self.selected.as_ref() } else { None };
        if sound::should_play(ev, self.me.status, focused) {
            let allowed = sound::for_event(ev).is_some_and(|s| self.sound_throttle.borrow_mut().allow(s, std::time::Instant::now()));
            if allowed {
                player.play(ev);
            }
        }
    }

    /// Ask the OS to draw attention to the taskbar button (Windows: it flashes until the window is focused).
    /// Not while Busy. A window hidden to the tray has no button, so nothing happens there.
    fn flash_taskbar(&self, ev: &NotifyEvent) {
        let wanted = matches!(
            ev,
            NotifyEvent::MessageReceived { .. }
                | NotifyEvent::GroupChatMessageReceived { .. }
                | NotifyEvent::FileOffer { .. }
                | NotifyEvent::Nudge { .. }
        );
        if !wanted || self.me.status == lancer_core::model::Status::Busy || self.window_focused() {
            return;
        }
        #[cfg(not(target_os = "android"))]
        if let Some(ui) = self.ui.upgrade() {
            use slint::{winit_030::{winit::window::UserAttentionType, WinitWindowAccessor}, ComponentHandle};
            ui.window().with_winit_window(|w| w.request_user_attention(Some(UserAttentionType::Informational)));
        }
    }

    /// The window has the keyboard focus (on Android a visible window always counts).
    fn window_focused(&self) -> bool {
        #[cfg(not(target_os = "android"))]
        {
            use slint::{winit_030::WinitWindowAccessor, ComponentHandle};
            self.ui.upgrade().and_then(|ui| ui.window().with_winit_window(|w| w.has_focus())).unwrap_or(false)
        }
        #[cfg(target_os = "android")]
        true
    }

    /// Close the open direct chat once its peer is offline. Also polled by `tick`, because a stealth peer
    /// that disconnects raises no presence event.
    pub(crate) fn close_left_chat(&mut self) {
        // revealed stealth peers leave the list once they disconnect
        let before = self.online.len();
        let engine = &self.engine;
        self.online.retain(|id, p| p.status != lancer_core::model::Status::Stealth || engine.is_connected(id));
        if self.online.len() != before {
            self.rebuild();
        }
        if !crate::chat_model::peer_left(self.selected.as_ref(), |id| self.engine.is_connected(id) && self.online.contains_key(id)) {
            return;
        }
        self.selected = None;
        self.log.replace(Vec::new());
        if let Some(ui) = self.ui.upgrade() {
            ui.set_show_chat(false); // narrow screen: back to the list
            ui.set_draft_reset(ui.get_draft_reset().wrapping_add(1)); // never send it to the next chat
        }
        self.rebuild(); // opens the first chat in the list, if there is one
        self.refresh_nudge_button();
        self.refresh_call_here();
        self.refresh_typing();
    }

    pub(crate) fn display_name(&self, id: &UserId) -> String {
        fallback_name(self.known.get(id), &id.0)
    }

    /// Desktop toast or Android notification under the toast rules. `chat` is the chat it is about:
    /// Android also skips the open chat while the window is visible; `None` uses the hidden-only rule.
    /// `target` is the chat a tap on the notification opens.
    pub(crate) fn toast(&self, channel: NotifyChannel, chat: Option<&ChatId>, target: Option<&ChatId>, title: &str, body: &str) {
        let visible = self.window_visible();
        let show = match chat {
            Some(c) if cfg!(target_os = "android") => toast::should_notify(self.me.status, visible, self.selected.as_ref(), c),
            _ => toast::should_toast(self.me.status, visible),
        };
        if show {
            toast::show(channel, target, title, body);
        }
    }

    pub(crate) fn on_message(&mut self, m: Message) {
        let outgoing = m.from == self.me.id;
        if !outgoing {
            let group = match &m.chat {
                ChatId::GroupChat(g) => self.groups.iter().find(|x| x.id == *g).map(|x| x.name.as_str()),
                ChatId::Direct(_) => None,
            };
            let (title, body) = toast::message_content(&self.display_name(&m.from), group, &m.text);
            self.toast(NotifyChannel::Messages, Some(&m.chat), Some(&m.chat), &title, &body);
        }
        self.add_line(m.chat, Line { id: m.id, from: m.from, name: None, text: m.text, time: format_time(m.time), day: m.time.date_naive(), outgoing, file: None, system: false });
    }

    pub(crate) fn on_event(&mut self, ev: Event) {
        if let Some(peer) = self.transfers.apply(&ev) {
            if let Some(id) = file_event_id(&ev) {
                self.refresh_file(&peer, id);
                if let Some(batch) = self.transfer_batch.get(&id).copied() {
                    if let Some(g) = self.group_sends.get(&batch).map(|g| g.group) {
                        self.refresh_line(&ChatId::GroupChat(g), |l| l.file == Some(batch));
                    }
                }
            }
        }
        match ev {
            Event::Presence(PresenceEvent::Online(p) | PresenceEvent::Updated(p)) => {
                let looks_changed = self.known.get(&p.id).is_some_and(|o| o.shown_name() != p.shown_name() || o.avatar != p.avatar);
                let id = p.id.clone();
                self.known.insert(id.clone(), p.clone());
                self.online.insert(id.clone(), p);
                self.rebuild();
                if looks_changed {
                    self.redraw_open_for(&id);
                }
            }
            Event::Presence(PresenceEvent::Offline(id)) => {
                // gone stealth while we are in their chat: stays listed, shown as stealth
                use lancer_core::model::Status;
                let was_listed_normally = self.online.get(&id).is_some_and(|p| p.status != Status::Stealth);
                if was_listed_normally && self.selected == Some(ChatId::Direct(id.clone())) && self.engine.is_connected(&id) {
                    if let Some(p) = self.online.get_mut(&id) {
                        p.status = Status::Stealth;
                    }
                } else {
                    self.online.remove(&id);
                }
                self.close_left_chat();
                self.rebuild();
            }
            Event::Message(m) => self.on_message(m),
            Event::GroupChatCreated(g) | Event::GroupChatUpdated(g) => {
                self.groups.retain(|x| x.id != g.id);
                self.groups.push(g);
                self.rebuild();
            }
            Event::GroupChatRemoved(id) => {
                self.groups.retain(|g| g.id != id);
                if self.selected == Some(ChatId::GroupChat(id)) {
                    self.selected = None;
                    self.log.replace(Vec::new());
                    if let Some(ui) = self.ui.upgrade() {
                        ui.set_draft_reset(ui.get_draft_reset().wrapping_add(1));
                    }
                }
                self.rebuild();
            }
            Event::Delivered { .. } => {}
            Event::KeyChanged { peer } => self.key_changed(&peer),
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
            Event::CallStarted { peer, .. } => {
                lancer_core::debuglog::info(format!("call started with {peer}"));
                self.hide_call();
                self.show_bar(&peer);
                if self.engine.call_video().0 {
                    self.start_default_camera(); // we rang with video
                }
            }
            Event::CallPeerVideo { .. } => self.refresh_video(),
            Event::CallEnded { peer, reason, .. } => {
                lancer_core::debuglog::info(format!("call ended with {peer}"));
                // the other side hung up or the connection dropped during an active call: the same one
                // sound as our own hang-up (which plays in `calls::hang_up`); a ring that ends is silent
                let was_active = self.ui.upgrade().is_some_and(|ui| ui.get_call_active());
                if was_active && matches!(reason, lancer_core::call::EndReason::RemoteHangup | lancer_core::call::EndReason::ConnectionLost) {
                    self.play_hangup_cue();
                }
                self.hide_call();
                self.hide_bar();
            }
            Event::Nudge { chat, from } => self.on_nudge_received(chat, &from),
            Event::MessageStatus { chat, id, state } => self.set_status(chat, id, state),
            Event::GroupChatMemberJoined { group, member } => self.group_chat_member_note(group, &member, true),
            Event::GroupChatMemberLeft { group, member } => self.group_chat_member_note(group, &member, false),
            Event::GroupChatMemberQuit { group, member } => self.group_chat_quit_note(group, &member),
            Event::FileGroup { from, id, group } => self.file_group_hint(&from, id, group),
            Event::FileOffered { from, id, .. } => self.file_offer_received(from, id),
            Event::Typing { chat, peers } => self.on_typing_event(chat, peers),
            Event::FileProgress { .. } | Event::FileCompleted { .. } | Event::FileRejected { .. } | Event::FileFailed { .. } | Event::KeyframeRequested { .. } | Event::FilePreview { .. } | Event::FileQueued { .. } => {} // the card is redrawn above (`file_event_id`) or needs nothing
        }
    }
}

fn file_event_id(ev: &Event) -> Option<uuid::Uuid> {
    match ev {
        Event::FileOffered { id, .. }
        | Event::FilePreview { id, .. }
        | Event::FileQueued { id, .. }
        | Event::FileProgress { id, .. }
        | Event::FileCompleted { id, .. }
        | Event::FileRejected { id, .. }
        | Event::FileFailed { id, .. } => Some(*id),
        _ => None,
    }
}

#[cfg(test)]
mod file_event_tests {
    use super::*;

    #[test]
    fn a_preview_refreshes_its_file_card() {
        let id = uuid::Uuid::from_u128(7);
        let ev = Event::FilePreview { from: UserId("amy@t".into()), id, webp: vec![1] };
        assert_eq!(file_event_id(&ev), Some(id), "the card must be redrawn when the preview arrives");
        assert_eq!(file_event_id(&Event::FileOffered { from: UserId("amy@t".into()), id, name: "a".into(), size: 1 }), Some(id));
    }
}
