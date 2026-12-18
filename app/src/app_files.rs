//! File-transfer methods of `App`: offers we make or receive, answers to them and redrawing their cards.

use std::path::PathBuf;

use lancer_core::{identity::UserId, model::ChatId};

use crate::{chat_model::{format_time, Line}, transfers::GroupSend, App};

impl App {
    /// We offered a file: remember it and show its card in that chat.
    pub(crate) fn file_offered(&mut self, peer: UserId, id: uuid::Uuid, name: String, size: u64, path: PathBuf) {
        self.transfers.add_outgoing(peer.clone(), id, name, size, path);
        let line = Line {
            id,
            from: self.me.id.clone(),
            name: None,
            text: String::new(),
            time: format_time(chrono::Local::now()),
            day: chrono::Local::now().date_naive(),
            outgoing: true,
            file: Some(id),
            system: false,
        };
        self.add_line(ChatId::Direct(peer), line);
    }

    /// We offered one file to several group chat members (`send_file_to_many`): register the transfers and
    /// show one combined card in the group chat.
    pub(crate) fn group_file_offered(&mut self, send: GroupSend, share: uuid::Uuid) {
        let batch = uuid::Uuid::new_v4();
        for (peer, id) in send.offered() {
            self.transfers.add_outgoing(peer, id, send.name.clone(), send.size, send.path.clone());
            self.transfer_batch.insert(id, batch);
        }
        let now = chrono::Local::now();
        let line = Line {
            id: batch,
            from: self.me.id.clone(),
            name: None,
            text: String::new(),
            time: format_time(now),
            day: now.date_naive(),
            outgoing: true,
            file: Some(batch),
            system: false,
        };
        let chat = ChatId::GroupChat(send.group);
        self.group_shares.insert(batch, share);
        self.group_sends.insert(batch, send);
        self.add_line(chat, line);
    }

    /// A peer offered us a file (`transfers` already knows it): put its card in their chat. It counts
    /// as unread like a message when that chat is not open and visible.
    pub(crate) fn file_offer_received(&mut self, from: UserId, id: uuid::Uuid) {
        let now = chrono::Local::now();
        let line = Line {
            id,
            from: from.clone(),
            name: None,
            text: String::new(),
            time: format_time(now),
            day: now.date_naive(),
            outgoing: false,
            file: Some(id),
            system: false,
        };
        let chat = self.file_chats.get(&id).cloned().unwrap_or(ChatId::Direct(from));
        self.add_line(chat, line);
    }

    /// The next offer `id` from `from` was shared with a group chat: remember where its card goes (only if
    /// we know the group chat and the sender is a member of it, otherwise it stays in the direct chat).
    pub(crate) fn file_group_hint(&mut self, from: &UserId, id: uuid::Uuid, group: uuid::Uuid) {
        if self.groups.iter().any(|g| g.id == group && g.members.contains(from)) {
            self.file_chats.insert(id, ChatId::GroupChat(group));
        }
    }

    /// Local answer to an offer: update the card at once, undo with a failure if sending the answer fails.
    pub(crate) fn answer_offer(&mut self, peer: &UserId, id: uuid::Uuid, accept: bool) {
        if accept {
            self.transfers.mark_accepted(peer, id);
        } else {
            self.transfers.mark_declined(peer, id);
        }
        self.refresh_file(peer, id);
    }

    pub(crate) fn offer_error(&mut self, peer: &UserId, id: uuid::Uuid, reason: String) {
        self.transfers.mark_failed(peer, id, reason);
        self.refresh_file(peer, id);
    }

    /// A transfer changed: redraw its card if that chat is open.
    pub(crate) fn refresh_file(&self, peer: &UserId, id: uuid::Uuid) {
        let chat = self.file_chats.get(&id).cloned().unwrap_or_else(|| ChatId::Direct(peer.clone()));
        self.refresh_line(&chat, |l| l.file == Some(id));
    }
}
