//! System lines and small state changes of `App` that report something that happened in a chat: calls,
//! members joining or leaving, a changed key, leaving a group chat.

use lancer_core::{identity::UserId, model::ChatId};

use crate::{
    chat_model::{format_time, key_changed_note, member_note, quit_note, Line},
    i18n::tr,
    platform::NotifyChannel,
    view_data::fallback_name,
    App, Pane,
};

impl App {
    /// A call event as a system line in the chat log. A call request from somebody else also counts as
    /// unread (like a message), so an incoming call is not counted anywhere else.
    pub(crate) fn on_call_event(&mut self, chat: ChatId, event: lancer_core::call_event::CallEvent) {
        let text = event.text(&self.me.id, |id| self.display_name(id));
        let unread = event.counts_as_unread(&self.me.id);
        self.add_line(chat.clone(), Line::system_note(text, format_time(chrono::Local::now())));
        if unread {
            self.mark_unread(&chat);
        }
    }

    /// "A connected to the group chat" / "A disconnected from the group chat" as a system line.
    pub(crate) fn group_chat_member_note(&mut self, group: uuid::Uuid, member: &UserId, joined: bool) {
        let name = fallback_name(self.known.get(member), &member.0);
        let line = Line::system_note(member_note(&name, joined), format_time(chrono::Local::now()));
        self.add_line(ChatId::GroupChat(group), line);
    }

    /// "A left the group chat" as a system line.
    pub(crate) fn group_chat_quit_note(&mut self, group: uuid::Uuid, member: &UserId) {
        let name = fallback_name(self.known.get(member), &member.0);
        let line = Line::system_note(quit_note(&name), format_time(chrono::Local::now()));
        self.add_line(ChatId::GroupChat(group), line);
    }

    /// A peer's key changed and was accepted automatically: note it in its chat (saved to the history
    /// like other system lines) and show a toast while the window is hidden.
    pub(crate) fn key_changed(&mut self, peer: &UserId) {
        let chat = ChatId::Direct(peer.clone());
        let text = key_changed_note(&self.display_name(peer));
        self.add_line(chat.clone(), Line::system_note(text.clone(), format_time(chrono::Local::now())));
        self.toast(NotifyChannel::Messages, Some(&chat), Some(&chat), &tr("Security warning"), &text);
    }

    /// We left a group chat: drop it from the list and show the empty chat area.
    pub(crate) fn group_chat_left(&mut self, id: uuid::Uuid) {
        self.groups.retain(|g| g.id != id);
        if let Some(ui) = self.ui.upgrade() {
            ui.set_pane(Pane::Chat);
        }
        if self.selected == Some(ChatId::GroupChat(id)) {
            self.close_open_chat();
        } else {
            self.rebuild();
        }
    }

    pub(crate) fn chat_name(&self, chat: &ChatId) -> String {
        match chat {
            ChatId::Direct(id) => self.display_name(id),
            ChatId::GroupChat(g) => self.groups.iter().find(|x| x.id == *g).map(|x| x.name.clone()).unwrap_or_else(|| tr("the group chat")),
        }
    }
}
