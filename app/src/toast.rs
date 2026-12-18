//! Desktop toast notifications (not built for Android, which uses system notifications).
//! Shown only while the window is hidden and never when we are Busy.

use lancer_core::{
    model::{ChatId, Status},
    notify::NotifyEvent,
};

use crate::platform::NotifyChannel;

const MAX_BODY_CHARS: usize = 120;

/// Toast at all? Only when the user cannot already see the app, and is not Busy.
pub fn should_toast(status: Status, window_visible: bool) -> bool {
    status != Status::Busy && !window_visible
}

/// Text form of a chat for a notification tap: `d:<user id>` or `g:<group chat id>`.
pub fn target_key(chat: &ChatId) -> String {
    match chat {
        ChatId::Direct(id) => format!("d:{}", id.0),
        ChatId::GroupChat(g) => format!("g:{g}"),
    }
}

/// Inverse of `target_key`; `None` for anything else (empty, damaged).
pub fn parse_target(key: &str) -> Option<ChatId> {
    match key.split_once(':')? {
        ("d", id) if !id.is_empty() => Some(ChatId::Direct(lancer_core::identity::UserId(id.to_string()))),
        ("g", id) => uuid::Uuid::parse_str(id).ok().map(ChatId::GroupChat),
        _ => None,
    }
}

/// Android: notify unless Busy, and not for the chat that is open while the window is visible.
pub fn should_notify(status: Status, window_visible: bool, open: Option<&ChatId>, chat: &ChatId) -> bool {
    status != Status::Busy && !(window_visible && open == Some(chat))
}

/// Shorten to `max` characters (not bytes), adding an ellipsis when cut.
pub fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut t: String = s.chars().take(max.saturating_sub(1)).collect();
    t.push('…');
    t
}

/// (title, body) for a received message. Groups show "Sender in Group chat".
pub fn message_content(sender: &str, group: Option<&str>, text: &str) -> (String, String) {
    let title = match group {
        Some(g) => format!("{sender} in {g}"),
        None => sender.to_string(),
    };
    (title, truncate_chars(text.trim(), MAX_BODY_CHARS))
}

/// (title, body) for call/file events that deserve a toast; `None` for everything else.
/// Messages are handled separately because the text is not part of `NotifyEvent`.
pub fn event_content(ev: &NotifyEvent, name: &str) -> Option<(String, String)> {
    match ev {
        NotifyEvent::IncomingCall { .. } => Some(("Incoming call".into(), format!("{name} is calling you"))),
        NotifyEvent::FileOffer { .. } => Some(("File offer".into(), format!("{name} wants to send you a file"))),
        NotifyEvent::Nudge { .. } => Some(("Nudge".into(), format!("{name} nudged you"))),
        _ => None,
    }
}

/// Show a toast without blocking the UI. Failures are logged only (see `platform::notify_for`).
pub fn show(channel: NotifyChannel, target: Option<&ChatId>, title: &str, body: &str) {
    crate::platform::notify_for(channel, title, body, &target.map(target_key).unwrap_or_default());
}

#[cfg(test)]
mod tests {
    use super::*;
    use lancer_core::identity::UserId;

    #[test]
    fn only_when_hidden_and_not_busy() {
        assert!(should_toast(Status::Online, false));
        assert!(should_toast(Status::Away, false));
        assert!(!should_toast(Status::Online, true));
        assert!(!should_toast(Status::Busy, false));
    }

    #[test]
    fn message_titles_and_truncation() {
        assert_eq!(message_content("Amy", None, " hi \n"), ("Amy".to_string(), "hi".to_string()));
        assert_eq!(message_content("Amy", Some("Family"), "x").0, "Amy in Family");
        let long = "é".repeat(300);
        let body = message_content("Amy", None, &long).1;
        assert_eq!(body.chars().count(), MAX_BODY_CHARS);
        assert!(body.ends_with('…'));
        assert_eq!(truncate_chars("abc", 3), "abc");
    }

    #[test]
    fn only_calls_and_file_offers_get_event_toasts() {
        let u = UserId("a@b".into());
        assert!(event_content(&NotifyEvent::IncomingCall { from: u.clone() }, "Amy").is_some());
        assert!(event_content(&NotifyEvent::FileOffer { from: u.clone() }, "Amy").is_some());
        assert!(event_content(&NotifyEvent::Nudge { from: u.clone() }, "Amy").is_some());
        for ev in [
            NotifyEvent::MessageReceived { from: u.clone() },
            NotifyEvent::PeerOnline { peer: u.clone() },
            NotifyEvent::CallEnded { peer: u.clone() },
            NotifyEvent::FileComplete { peer: u.clone() },
            NotifyEvent::FileFailed { peer: u },
        ] {
            assert!(event_content(&ev, "Amy").is_none());
        }
    }
}
