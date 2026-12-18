//! The message list shown in the chat view: a Slint `VecModel<ChatMessage>` plus helpers.

use std::rc::Rc;

use std::collections::HashSet;

use chrono::{DateTime, Local};
use lancer_core::{identity::UserId, layout::Slot, model::ChatId};
use slint::{ModelRc, VecModel};

use crate::ChatMessage;

/// One chat line kept in memory.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub id: uuid::Uuid,
    pub from: UserId,
    /// Name saved with a history entry; used when we have no profile for the sender.
    pub name: Option<String>,
    pub text: String,
    pub time: String,
    /// Local calendar day it was sent (for the day rules).
    pub day: chrono::NaiveDate,
    pub outgoing: bool,
    /// Set for a file-transfer card; the id of the transfer shown (text is empty).
    pub file: Option<uuid::Uuid>,
    /// A note from the program ("A connected to the group chat"), not a message: only `text` is used.
    pub system: bool,
}

impl Line {
    /// What `layout_rows` needs to know about this line.
    pub fn slot(&self) -> Slot {
        Slot { sender: self.from.0.clone(), day: self.day, system: self.system }
    }

    /// A system note (shown centered and grey, see `ChatMessage.is-system`).
    pub fn system_note(text: String, time: String) -> Line {
        Line { id: uuid::Uuid::new_v4(), from: UserId(String::new()), name: None, text, time, day: Local::now().date_naive(), outgoing: false, file: None, system: true }
    }
}

/// Saved history first, then this session's lines that history does not already contain
/// (messages are saved when they arrive, so most of them are in both).
pub fn merge_history(history: Vec<Line>, session: Vec<Line>) -> Vec<Line> {
    let seen: HashSet<uuid::Uuid> = history.iter().map(|l| l.id).collect();
    let mut all = history;
    all.extend(session.into_iter().filter(|l| !seen.contains(&l.id)));
    all
}

pub struct ChatLog {
    model: Rc<VecModel<ChatMessage>>,
    /// Told after every change of the rows (`chat_text/bridge.rs` lays them out again); true when
    /// the whole list was replaced.
    changed: std::cell::RefCell<Option<Box<dyn Fn(bool)>>>,
}

/// "14:05" in the local time zone.
pub fn format_time(t: DateTime<Local>) -> String {
    t.format("%H:%M").to_string()
}

pub use lancer_core::layout::{split_rules, Part};

/// System line when a group member connects or disconnects.
pub fn member_note(name: &str, joined: bool) -> String {
    if joined {
        format!("{name} connected to the group chat")
    } else {
        format!("{name} went offline and was removed from the group chat")
    }
}

/// System line when a member leaves the group chat on purpose.
pub fn quit_note(name: &str) -> String {
    format!("{name} left the group chat")
}

/// System line when a peer's security key changed (it was accepted automatically).
pub fn key_changed_note(name: &str) -> String {
    format!("{name}'s security key changed and was accepted automatically (normal after a reinstall)")
}

/// Message text as it should be sent: trimmed; `None` when nothing is left.
pub fn clean_text(raw: &str) -> Option<String> {
    let t = raw.trim();
    (!t.is_empty()).then(|| t.to_string())
}

impl ChatLog {
    pub fn new() -> Self {
        ChatLog { model: Rc::new(VecModel::default()), changed: Default::default() }
    }

    /// The model to hand to the UI (`ui.set_messages(log.model())`).
    pub fn model(&self) -> ModelRc<ChatMessage> {
        ModelRc::from(self.model.clone())
    }

    /// The rows themselves, to read them.
    pub fn rows(&self) -> Rc<VecModel<ChatMessage>> {
        self.model.clone()
    }

    pub fn on_change(&self, f: impl Fn(bool) + 'static) {
        *self.changed.borrow_mut() = Some(Box::new(f));
    }

    fn notify(&self, replaced: bool) {
        if let Some(f) = self.changed.borrow().as_ref() {
            f(replaced);
        }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        slint::Model::row_count(&*self.model)
    }

    /// Replace the whole list (used when switching chats).
    pub fn replace(&self, msgs: Vec<ChatMessage>) {
        self.model.set_vec(msgs);
        self.notify(true);
    }

    pub fn push(&self, msg: ChatMessage) {
        self.model.push(msg);
        self.notify(false);
    }

    /// Replace one row (a transfer card changed).
    pub fn set(&self, row: usize, msg: ChatMessage) {
        slint::Model::set_row_data(&*self.model, row, msg);
        self.notify(false);
    }
}

/// Is something arriving in `chat` already read? Only when that chat is open AND on screen: the window
/// is not hidden to the tray and the chat page is showing (not the settings or another page).
/// Messages, nudges and incoming calls follow the same rule.
pub fn read_on_arrival(open: Option<&ChatId>, chat: &ChatId, on_screen: bool) -> bool {
    on_screen && open == Some(chat)
}

/// Must the open chat close? Only a direct chat whose peer has truly gone: a stealth peer is still connected.
pub fn peer_left(open: Option<&ChatId>, connected: impl Fn(&UserId) -> bool) -> bool {
    matches!(open, Some(ChatId::Direct(id)) if !connected(id))
}

/// The system line for a nudge we received.
pub fn nudge_note(sender: &str, chat: &ChatId) -> String {
    match chat {
        ChatId::Direct(_) => format!("{sender} nudged you"),
        ChatId::GroupChat(_) => format!("{sender} nudged the group chat"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::Model;

    fn msg(text: &str, outgoing: bool) -> ChatMessage {
        ChatMessage { text: text.into(), outgoing, ..Default::default() }
    }

    #[test]
    fn blank_text_is_ignored() {
        assert_eq!(clean_text("   \n "), None);
        assert_eq!(clean_text("  hi 👋 "), Some("hi 👋".to_string()));
    }

    fn line(id: u128, text: &str) -> Line {
        Line { id: uuid::Uuid::from_u128(id), from: UserId("a@b".into()), name: None, text: text.into(), time: "10:00".into(), day: Local::now().date_naive(), outgoing: false, file: None, system: false }
    }

    #[test]
    fn merge_drops_session_duplicates_and_keeps_order() {
        let merged = merge_history(vec![line(1, "old"), line(2, "saved")], vec![line(2, "saved"), line(3, "new")]);
        let texts: Vec<&str> = merged.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, ["old", "saved", "new"]);
        assert_eq!(merge_history(Vec::new(), vec![line(9, "x")]).len(), 1);
    }

    #[test]
    fn push_and_replace() {
        let log = ChatLog::new();
        log.push(msg("one", true));
        log.push(msg("two", false));
        assert_eq!(log.len(), 2);
        assert_eq!(log.model.row_data(1).unwrap().text, "two");
        log.replace(vec![msg("x", true)]);
        assert_eq!(log.len(), 1);
        assert_eq!(format_time(Local::now()).len(), 5);
    }

    #[test]
    fn member_note_and_system_line() {
        assert_eq!(member_note("Amy", true), "Amy connected to the group chat");
        assert_eq!(member_note("Amy", false), "Amy went offline and was removed from the group chat");
        assert_eq!(quit_note("Amy"), "Amy left the group chat");
        let l = Line::system_note("hello".into(), "10:00".into());
        assert!(l.system && !l.outgoing && l.file.is_none() && l.text == "hello");
    }

    #[test]
    fn plain_text_is_one_untouched_part() {
        assert_eq!(split_rules("hello\nworld"), vec![Part::Text("hello\nworld".into())]);
        assert_eq!(split_rules(""), vec![Part::Text(String::new())]);
        assert_eq!(split_rules("a -- b"), vec![Part::Text("a -- b".into())]);
    }

    #[test]
    fn rule_lines_are_two_or_more_of_one_char() {
        for s in ["--", "==", "__", "-----", " -- ", "=====\r"] {
            assert_eq!(split_rules(s), vec![Part::Rule], "{s:?}");
        }
        for s in ["-", "=", "_", "-=", "--x", "- -"] {
            assert_eq!(split_rules(s), vec![Part::Text(s.into())], "{s:?}");
        }
    }

    #[test]
    fn rules_split_the_text_around_them() {
        assert_eq!(split_rules("a\n--\nb"), vec![Part::Text("a".into()), Part::Rule, Part::Text("b".into())]);
        assert_eq!(split_rules("a\n--\n==\nb"), vec![Part::Text("a".into()), Part::Rule, Part::Rule, Part::Text("b".into())]);
        assert_eq!(split_rules("--\nb"), vec![Part::Rule, Part::Text("b".into())]);
        assert_eq!(split_rules("a\n__"), vec![Part::Text("a".into()), Part::Rule]);
    }

    #[test]
    fn unread_counting_is_the_same_for_messages_and_nudges() {
        let (amy, bob) = (ChatId::Direct(UserId("amy@t".into())), ChatId::Direct(UserId("bob@t".into())));
        assert!(read_on_arrival(Some(&amy), &amy, true), "open and visible: read");
        assert!(!read_on_arrival(Some(&amy), &amy, false), "open but hidden to the tray: unread");
        assert!(!read_on_arrival(Some(&amy), &bob, true), "another chat is open: unread");
        assert!(!read_on_arrival(None, &amy, true), "nothing open: unread");
    }

    #[test]
    fn nudge_lines_name_the_sender_and_the_place() {
        let direct = ChatId::Direct(UserId("amy@t".into()));
        let room = ChatId::GroupChat(uuid::Uuid::nil());
        assert_eq!(nudge_note("Amy", &direct), "Amy nudged you");
        assert_eq!(nudge_note("Amy", &room), "Amy nudged the group chat");
    }
}

