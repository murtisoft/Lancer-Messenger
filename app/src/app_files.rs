//! File-transfer methods of `App`: offers we make or receive, answers to them and redrawing their cards.

use std::path::PathBuf;

use lancer_core::{identity::UserId, model::ChatId};

use crate::{chat_model::{format_time, Line}, group_send::GroupSend, transfers::offer_ticks, App};

/// The chat line of a file card: `id` is the transfer, the group send or the `Preparing...` token.
fn card_line(from: UserId, id: uuid::Uuid, outgoing: bool) -> Line {
    let now = chrono::Local::now();
    Line { id, from, name: None, text: String::new(), time: format_time(now), day: now.date_naive(), outgoing, file: Some(id), system: false }
}

impl App {
    /// A file is about to be sent (a snippet is being saved, the file hashed): show its card at once with
    /// `Preparing...`. Returns the card's token for `file_offered` / `group_file_offered` / `preparing_failed`.
    pub(crate) fn file_preparing(&mut self, chat: ChatId, name: String) -> uuid::Uuid {
        let token = uuid::Uuid::new_v4();
        let line = card_line(self.me.id.clone(), token, true);
        self.preparing.insert(token, (name, None));
        self.add_line(chat, line);
        token
    }

    /// Preparing the file failed: the card stays and says why.
    pub(crate) fn preparing_failed(&mut self, chat: &ChatId, token: uuid::Uuid, reason: String) {
        if let Some(p) = self.preparing.get_mut(&token) {
            p.1 = Some(reason);
        }
        self.refresh_line(chat, |l| l.id == token);
    }

    /// The offer is made: the real card takes the place of the `Preparing...` card `token` (at the end of the
    /// chat when that card is gone).
    fn place_card(&mut self, chat: ChatId, token: uuid::Uuid, line: Line) {
        self.preparing.remove(&token);
        let id = line.id;
        let at = self.chats.get(&chat).and_then(|ls| ls.iter().position(|l| l.id == token));
        match at {
            Some(i) => {
                if let Some(ls) = self.chats.get_mut(&chat) {
                    ls[i] = line;
                }
                self.refresh_line(&chat, |l| l.id == id);
            }
            None => self.add_line(chat, line),
        }
    }

    /// We offered a file: remember it and show its card in that chat (in place of the `Preparing...` card `token`).
    pub(crate) fn file_offered(&mut self, peer: UserId, id: uuid::Uuid, name: String, size: u64, path: PathBuf, token: uuid::Uuid) {
        self.transfers.add_outgoing(peer.clone(), id, name, size, path);
        let line = card_line(self.me.id.clone(), id, true);
        self.place_card(ChatId::Direct(peer), token, line);
    }

    /// We offered one file to several group chat members (`send_file_to_many`): register the transfers and
    /// show one combined card in the group chat.
    pub(crate) fn group_file_offered(&mut self, send: GroupSend, share: uuid::Uuid, token: uuid::Uuid) {
        let batch = uuid::Uuid::new_v4();
        for (peer, id) in send.offered() {
            self.transfers.add_outgoing(peer, id, send.name.clone(), send.size, send.path.clone());
            self.transfer_batch.insert(id, batch);
        }
        let line = card_line(self.me.id.clone(), batch, true);
        let chat = ChatId::GroupChat(send.group);
        self.group_shares.insert(batch, share);
        self.group_sends.insert(batch, send);
        self.place_card(chat, token, line);
        self.save_group_card_if_done(batch); // every offer may have failed already
    }

    /// When every transfer of the group send `batch` has ended, save its card in the group chat's history (once).
    pub(crate) fn save_group_card_if_done(&self, batch: uuid::Uuid) {
        let Some(g) = self.group_sends.get(&batch) else { return };
        let s = g.summary(&self.transfers);
        if !s.finished || !g.mark_saved() {
            return;
        }
        let ticks = offer_ticks(s.peers.iter().map(|p| (p.state, p.offer_acked)));
        self.engine.save_group_card(g.group, batch, g.name.clone(), g.size, g.path.clone(), s.saved_status(), ticks);
    }

    /// A peer offered us a file (`transfers` already knows it): put its card in their chat. It counts
    /// as unread like a message when that chat is not open and visible.
    pub(crate) fn file_offer_received(&mut self, from: UserId, id: uuid::Uuid) {
        let line = card_line(from.clone(), id, false);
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
        // a group send: its combined card in the group chat shows this transfer too
        if let Some(batch) = self.transfer_batch.get(&id).copied() {
            if let Some(group) = self.group_sends.get(&batch).map(|g| g.group) {
                self.refresh_line(&ChatId::GroupChat(group), |l| l.file == Some(batch));
            }
            self.save_group_card_if_done(batch);
        }
    }
}
