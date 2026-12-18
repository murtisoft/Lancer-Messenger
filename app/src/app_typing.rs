//! The typing row above the message box: who is typing in each chat (`Event::Typing`), shown for the open chat.

use lancer_core::{identity::UserId, model::ChatId};

use crate::{view_data::typing_label, App};

impl App {
    /// `Event::Typing`: remember who is typing in `chat` (an empty list = nobody) and redraw the row.
    pub(crate) fn on_typing_event(&mut self, chat: ChatId, peers: Vec<UserId>) {
        if peers.is_empty() {
            self.typing.remove(&chat);
        } else {
            self.typing.insert(chat, peers);
        }
        self.refresh_typing();
    }

    /// Set the row for the open chat; also called when the open chat changes.
    pub(crate) fn refresh_typing(&self) {
        let names: Vec<String> = self
            .selected
            .as_ref()
            .and_then(|c| self.typing.get(c))
            .map(|ids| ids.iter().map(|id| self.display_name(id)).collect())
            .unwrap_or_default();
        if let Some(ui) = self.ui.upgrade() {
            ui.set_typing_text(typing_label(&names).into());
        }
    }
}
