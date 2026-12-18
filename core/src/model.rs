//! Plain data types shared by core and UI.

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::identity::UserId;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Status {
    Online,
    Busy,
    Away,
    /// Appears offline to others; still receives messages.
    Stealth,
}

impl Status {
    /// Busy mutes notification sounds.
    pub fn mutes_sounds(self) -> bool {
        self == Status::Busy
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    pub id: UserId,
    /// Account name: the OS account name, fixed (the id others know us by). Duplicates allowed.
    pub name: String,
    /// Small encoded image (PNG/JPEG). `None` = UI shows initial/emoji.
    pub avatar: Option<Vec<u8>>,
    pub status: Status,
    /// Self-chosen role label (Family, Work, ...) the user is listed under.
    pub role: Option<String>,
    /// Optional name the user chose to be shown instead of the account name (empty = none).
    /// Last field: it goes over the wire after the others. The internal `UserId` never changes.
    pub display_name: String,
}

impl Profile {
    /// The name to show: the display name when one is set, else the account name.
    pub fn shown_name(&self) -> &str {
        let d = self.display_name.trim();
        if d.is_empty() {
            &self.name
        } else {
            d
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ChatId {
    /// 1:1 chat, keyed by the other peer.
    Direct(UserId),
    GroupChat(Uuid),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub id: Uuid,
    pub chat: ChatId,
    pub from: UserId,
    pub text: String,
    /// Stamped by THIS machine when the message is received (or sent).
    pub time: DateTime<Local>,
}

impl Message {
    /// Create a message stamped with the local clock now.
    pub fn new(id: Uuid, chat: ChatId, from: UserId, text: String) -> Self {
        Message { id, chat, from, text, time: Local::now() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uid(s: &str) -> UserId {
        UserId(s.to_string())
    }

    #[test]
    fn profile_roundtrip() {
        let p = Profile {
            id: uid("AA:BB:CC:DD:EE:FF@bob"),
            name: "Bob".into(),
            avatar: Some(vec![1, 2, 3]),
            status: Status::Stealth,
            role: Some("Kids".into()),
            display_name: "Bobby".into(),
        };
        let bytes = postcard::to_stdvec(&p).unwrap();
        assert_eq!(p, postcard::from_bytes::<Profile>(&bytes).unwrap());
    }

    #[test]
    fn message_roundtrip() {
        for chat in [ChatId::Direct(uid("x@y")), ChatId::GroupChat(Uuid::new_v4())] {
            let m = Message::new(Uuid::new_v4(), chat, uid("a@b"), "hi 👋".into());
            let bytes = postcard::to_stdvec(&m).unwrap();
            assert_eq!(m, postcard::from_bytes::<Message>(&bytes).unwrap());
        }
    }

    #[test]
    fn only_busy_mutes() {
        assert!(Status::Busy.mutes_sounds());
        assert!(!Status::Stealth.mutes_sounds());
    }

    #[test]
    fn shown_name_prefers_the_display_name() {
        let mut p = Profile { id: uid("amy@t"), name: "amy".into(), avatar: None, status: Status::Online, role: None, display_name: String::new() };
        assert_eq!(p.shown_name(), "amy", "no display name: the account name");
        p.display_name = "   ".into();
        assert_eq!(p.shown_name(), "amy", "blank counts as none");
        p.display_name = "  Amy B  ".into();
        assert_eq!(p.shown_name(), "Amy B");
        assert_eq!(p.id, uid("amy@t"), "the id never changes");
    }
}
