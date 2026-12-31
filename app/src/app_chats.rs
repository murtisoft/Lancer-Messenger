//! Opening chats, their saved history, new lines and unread counts.

use super::*;

impl App {
    pub(crate) fn select(&mut self, i: usize) {
        let Some(chat) = self.entries.get(i).and_then(chat_of) else { return };
        if self.window_visible() {
            self.unread.remove(&chat); // an automatic selection while hidden must not mark messages read
            platform::clear_notification(&toast::target_key(&chat));
        }
        if !self.loaded.contains(&chat) && self.read_history(&chat) {
            self.loaded.insert(chat.clone()); // a failed read is tried again the next time
        }
        let msgs: Vec<ChatMessage> = self.chats.get(&chat).map(|ls| self.rows_for(ls, 0)).unwrap_or_default();
        self.log.replace(msgs);
        if self.selected.as_ref() != Some(&chat) {
            // another chat: unsent text must not follow, and the old one hears we stopped typing
            if let Some(old) = self.selected.take() {
                let engine = self.engine.clone();
                let _ = slint::spawn_local(async move { engine.typing_stop(old).await });
            }
            if let Some(ui) = self.ui.upgrade() {
                ui.set_draft_reset(ui.get_draft_reset().wrapping_add(1));
            }
        }
        self.selected = Some(chat);
        self.rebuild();
        self.refresh_nudge_button();
        self.refresh_call_here();
        self.refresh_typing();
    }

    /// A clicked notification: bring the window up and show the chat it was about. A chat that is not listed
    /// (peer gone, group chat left) is ignored.
    pub(crate) fn open_target(&mut self, key: &str) {
        #[cfg(not(target_os = "android"))]
        if let Some(ui) = self.ui.upgrade() {
            tray::show_window(&ui);
        }
        let Some(chat) = toast::parse_target(key) else { return };
        let Some(i) = self.unfold_and_find(&chat) else { return };
        if let Some(ui) = self.ui.upgrade() {
            ui.set_pane(Pane::Chat);
            ui.set_show_chat(true);
        }
        self.select(i);
    }

    /// The row of `chat`, unfolding its category first if needed; `None` when it is not listed at all.
    pub(crate) fn unfold_and_find(&mut self, chat: &ChatId) -> Option<usize> {
        let row = |entries: &[Entry]| entries.iter().position(|e| chat_of(e).as_ref() == Some(chat));
        if let Some(i) = row(&self.entries) {
            return Some(i);
        }
        let peers: Vec<Profile> = self.online.values().cloned().collect();
        let all = build_entries(&peers, &self.groups, &HashSet::new());
        let key = all[..row(&all)?].iter().rev().find_map(|e| match e {
            Entry::Header { key, .. } => Some(key.clone()),
            _ => None,
        })?;
        self.collapsed.remove(&key);
        self.rebuild();
        row(&self.entries)
    }

    /// Open the chat of the current call (accepting a call from another chat switches to it).
    pub(crate) fn open_call_chat(&mut self) {
        let Some(chat) = self.call_chat.clone() else { return };
        let Some(i) = self.unfold_and_find(&chat) else { return };
        if let Some(ui) = self.ui.upgrade() {
            ui.set_pane(Pane::Chat);
            ui.set_show_chat(true);
        }
        self.select(i);
    }

    /// First time a chat is opened: read its saved messages and merge in this session's.
    pub(crate) fn read_history(&mut self, chat: &ChatId) -> bool {
        let failed = crate::i18n::tr("Could not load the chat history. Open the chat again to retry.");
        match self.engine.load_history(chat, Some(HISTORY_LIMIT)) {
            Ok(stored) => {
                let mut saved = Vec::new();
                for m in stored {
                    let mut file = None;
                    let mut text = m.text;
                    // a card of a group chat belongs to its sender (ours: the combined card of a group send)
                    let owner = match chat {
                        ChatId::Direct(peer) => peer.clone(),
                        ChatId::GroupChat(_) if m.outgoing => self.me.id.clone(),
                        ChatId::GroupChat(_) => m.from.clone(),
                    };
                    if let Some(f) = m.file {
                        self.transfers.add_restored(owner, m.id, f.name, f.size, !m.outgoing, f.picture, &f.status, m.ticks);
                        file = Some(m.id);
                        text = String::new();
                    }
                    if let (Some(ticks), None) = (m.ticks, file) {
                        self.status.entry(m.id).or_insert(ticks); // what the page shows
                    }
                    saved.push(Line { id: m.id, from: m.from, name: Some(m.sender), text, time: format_time(m.time), day: m.time.date_naive(), outgoing: m.outgoing, file, system: false });
                }
                let mut session = self.chats.remove(chat).unwrap_or_default();
                session.retain(|l| !(l.system && l.text == failed)); // the note of an earlier try
                self.chats.insert(chat.clone(), merge_history(saved, session));
                true
            }
            Err(e) => {
                lancer_core::debuglog::warn(format!("could not read history: {e:#}"));
                let lines = self.chats.entry(chat.clone()).or_default();
                if !lines.iter().any(|l| l.system && l.text == failed) {
                    lines.push(Line::system_note(failed, format_time(chrono::Local::now())));
                }
                false
            }
        }
    }

    pub(crate) fn window_visible(&self) -> bool {
        self.ui.upgrade().is_some_and(|ui| ui.window().is_visible() && platform::app_in_foreground(&ui))
    }

    /// The file of transfer `id` (its text form): received = the saved copy, sent = the source file.
    pub(crate) fn transfer_path(&self, id: &str) -> Option<PathBuf> {
        let id = uuid::Uuid::parse_str(id).ok()?;
        if let Some(g) = self.group_sends.get(&id) {
            return Some(g.path.clone()); // a group card: the file we sent
        }
        self.transfers.find(id)?.path.clone()
    }

    /// The open chat can be seen: the window is not hidden to the tray and the chat page is showing.
    pub(crate) fn chat_on_screen(&self) -> bool {
        self.ui.upgrade().is_some_and(|ui| ui.get_pane() == Pane::Chat && self.window_visible())
    }

    pub(crate) fn add_line(&mut self, chat: ChatId, line: Line) {
        if line.system {
            self.engine.save_event(&chat, &line.text); // events are in the history page too
        }
        self.push_line(chat, line);
    }

    /// A note for the person in `chat` that is not saved to the history (a send that failed).
    pub(crate) fn note_local(&mut self, chat: ChatId, text: String) {
        self.push_line(chat, Line::system_note(text, format_time(chrono::Local::now())));
    }

    pub(crate) fn push_line(&mut self, chat: ChatId, line: Line) {
        let is_open = self.selected.as_ref() == Some(&chat);
        let incoming = !line.outgoing && !line.system;
        self.chats.entry(chat.clone()).or_default().push(line);
        if is_open {
            let lines = &self.chats[&chat];
            for m in self.rows_for(lines, lines.len() - 1) {
                self.log.push(m);
            }
        }
        if incoming {
            self.mark_unread(&chat);
        }
    }

    /// Count one more unread item in `chat` unless it is open AND on screen (not hidden to the tray, not
    /// covered by the settings page); the sidebar badge, the window title and the tray follow `unread`.
    pub(crate) fn mark_unread(&mut self, chat: &ChatId) {
        if chat_model::read_on_arrival(self.selected.as_ref(), chat, self.chat_on_screen()) {
            return;
        }
        *self.unread.entry(chat.clone()).or_insert(0) += 1;
        self.rebuild();
    }

    /// Periodic: once the open chat can be seen again (window back, settings closed), it counts as read.
    pub(crate) fn tick(&mut self) {
        self.close_left_chat();
        self.refresh_nudge_button();
        self.refresh_ongoing();
        if !self.chat_on_screen() {
            return;
        }
        if let Some(open) = self.selected.clone() {
            if self.unread.remove(&open).is_some() {
                platform::clear_notification(&toast::target_key(&open));
                self.rebuild();
            }
        }
    }

    /// The open chat (direct or group chat) shows lines of `who`: draw them again with the current name and avatar.
    pub(crate) fn redraw_open_for(&self, who: &UserId) {
        let Some(chat) = &self.selected else { return };
        let Some(lines) = self.chats.get(chat).filter(|ls| ls.iter().any(|l| l.from == *who)) else { return };
        self.log.replace(self.rows_for(lines, 0));
    }
}
