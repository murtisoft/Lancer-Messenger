//! Readable file names for chat logs and avatars (17.3). Pure functions, no file access.
//!
//! - chat day file: `[PeerName]_[YYYY-MM-DD]_[ID].html`
//! - group chat day file: `[PeerName]_Grp[Number]_[YYYY-MM-DD]_[ID].html`
//! - avatar: `[PeerName]_[ID].webp`
//!
//! The ID comes last and is what identifies a file; the name part is cosmetic and can change when a peer
//! renames. `_` only separates the parts: a name never contains one (see `safe_name`), so a file name is
//! parsed from the right and a peer called `Bob Grp3` cannot pass for group chat 3.

use chrono::NaiveDate;
use uuid::Uuid;

/// Longest name part of a file name, in characters.
pub const MAX_NAME_CHARS: usize = 60;
/// Longest ID part of a file name, in characters.
const MAX_ID_CHARS: usize = 24;

const HTML: &str = ".html";
const WEBP: &str = ".webp";
const DATE_FORMAT: &str = "%Y-%m-%d";

/// What a chat day file name says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatFileName {
    /// File-safe peer name (for a group chat: the host's).
    pub name: String,
    /// Group chat number (`Grp<N>`), `None` for a direct chat.
    pub group: Option<u32>,
    pub date: NaiveDate,
    pub id: String,
}

/// What an avatar file name says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AvatarFileName {
    pub name: String,
    pub id: String,
}

/// A name as part of a file name: letters and digits (any script), `.` and `-` stay, everything else
/// (spaces, `_`, `'`, characters Windows does not allow) becomes `-`; at most `MAX_NAME_CHARS`
/// characters. `Amy's group` gives `Amy-s-group`, a blank name gives `-`.
pub fn safe_name(name: &str) -> String {
    let stem: String = name.trim().chars().map(|c| if c.is_alphanumeric() || matches!(c, '.' | '-') { c } else { '-' }).take(MAX_NAME_CHARS).collect();
    if stem.is_empty() {
        "-".into()
    } else {
        stem
    }
}

/// The ID part for a direct chat: the random host part of the user id before the `@`
/// (`4cc16af6b59a@Kiosk` gives `4cc16af6b59a`), kept to letters and digits.
pub fn direct_id(user_id: &str) -> String {
    let host = user_id.split('@').next().unwrap_or("");
    let id: String = host.chars().filter(|c| c.is_ascii_alphanumeric()).take(MAX_ID_CHARS).collect();
    if id.is_empty() {
        "-".into()
    } else {
        id
    }
}

/// The ID part for a group chat: the first 12 hex digits of its UUID.
pub fn group_id(group: &Uuid) -> String {
    group.simple().to_string()[..12].to_string()
}

/// `[PeerName]_[Date]_[ID].html`
pub fn chat_file(name: &str, date: NaiveDate, id: &str) -> String {
    format!("{}_{}_{id}{HTML}", safe_name(name), date.format(DATE_FORMAT))
}

/// `[PeerName]_Grp[Number]_[Date]_[ID].html`
pub fn group_chat_file(host_name: &str, number: u32, date: NaiveDate, id: &str) -> String {
    format!("{}_Grp{number}_{}_{id}{HTML}", safe_name(host_name), date.format(DATE_FORMAT))
}

/// `[PeerName]_[ID].webp`
pub fn avatar_file(name: &str, id: &str) -> String {
    format!("{}_{id}{WEBP}", safe_name(name))
}

/// Read a chat day file name; `None` when it is not one (wrong ending, no valid date, no ID, no name).
pub fn parse_chat_file(file_name: &str) -> Option<ChatFileName> {
    let stem = file_name.strip_suffix(HTML)?;
    let mut parts = stem.rsplit('_');
    let id = parts.next().filter(|p| !p.is_empty())?;
    let date_text = parts.next().filter(|p| p.len() == 10)?;
    let date = NaiveDate::parse_from_str(date_text, DATE_FORMAT).ok()?;
    let mut rest: Vec<&str> = parts.collect();
    rest.reverse();
    // `Grp<N>` counts only with a name before it.
    let group = if rest.len() >= 2 { rest.last().and_then(|p| grp_number(p)) } else { None };
    if group.is_some() {
        rest.pop();
    }
    let name = rest.join("_");
    if name.is_empty() {
        return None;
    }
    Some(ChatFileName { name, group, date, id: id.to_string() })
}

/// Read an avatar file name; `None` when it is not one.
pub fn parse_avatar_file(file_name: &str) -> Option<AvatarFileName> {
    let stem = file_name.strip_suffix(WEBP)?;
    let (name, id) = stem.rsplit_once('_')?;
    if name.is_empty() || id.is_empty() {
        return None;
    }
    Some(AvatarFileName { name: name.to_string(), id: id.to_string() })
}

/// `true` when `file_name` is a chat day file (direct or group chat) with this ID. This is how a file is found.
pub fn chat_file_has_id(file_name: &str, id: &str) -> bool {
    parse_chat_file(file_name).is_some_and(|f| f.id == id)
}

/// The number in an automatic group chat name: the last word when it is a number and a name comes before
/// it (`Amy's Group Chat 3` gives 3); `None` for `Group chat`.
pub fn group_number(group_name: &str) -> Option<u32> {
    let mut words = group_name.split_whitespace().rev();
    let last = words.next()?;
    words.next()?;
    last.parse().ok()
}

/// `Grp3` gives 3 (digits only).
fn grp_number(part: &str) -> Option<u32> {
    let digits = part.strip_prefix("Grp")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    #[test]
    fn safe_names_never_hold_an_underscore() {
        assert_eq!(safe_name("Amy"), "Amy");
        assert_eq!(safe_name("Amy's group"), "Amy-s-group");
        assert_eq!(safe_name("Bob_Grp3"), "Bob-Grp3");
        assert_eq!(safe_name("a/b:c*d?"), "a-b-c-d-");
        assert_eq!(safe_name("  "), "-");
        assert_eq!(safe_name(""), "-");
        assert_eq!(safe_name("Ayşe Çelik"), "Ayşe-Çelik");
        assert_eq!(safe_name("v1.2-x"), "v1.2-x");
        assert_eq!(safe_name(&"x".repeat(100)).chars().count(), MAX_NAME_CHARS);
    }

    #[test]
    fn ids() {
        assert_eq!(direct_id("4cc16af6b59a@Kiosk"), "4cc16af6b59a");
        assert_eq!(direct_id("odd_id!@x"), "oddid");
        assert_eq!(direct_id("@x"), "-");
        let g = Uuid::parse_str("0123456789ab4def8123456789abcdef").unwrap();
        assert_eq!(group_id(&g), "0123456789ab");
    }

    #[test]
    fn direct_chat_file_round_trips() {
        let f = chat_file("Amy", day(2026, 12, 15), "4cc16af6b59a");
        assert_eq!(f, "Amy_2026-12-15_4cc16af6b59a.html");
        let p = parse_chat_file(&f).unwrap();
        assert_eq!(p, ChatFileName { name: "Amy".into(), group: None, date: day(2026, 12, 15), id: "4cc16af6b59a".into() });
    }

    #[test]
    fn group_chat_file_round_trips() {
        let f = group_chat_file("Amy's", 1, day(2026, 1, 2), "0123456789ab");
        assert_eq!(f, "Amy-s_Grp1_2026-01-02_0123456789ab.html");
        let p = parse_chat_file(&f).unwrap();
        assert_eq!((p.name.as_str(), p.group, p.date, p.id.as_str()), ("Amy-s", Some(1), day(2026, 1, 2), "0123456789ab"));
        assert_eq!(parse_chat_file(&group_chat_file("Amy", 12, day(2026, 1, 2), "x")).unwrap().group, Some(12));
    }

    #[test]
    fn a_peer_called_grp3_is_not_a_group_chat() {
        for name in ["Bob_Grp3", "Bob Grp3", "Grp3"] {
            let f = chat_file(name, day(2026, 5, 6), "abc");
            let p = parse_chat_file(&f).unwrap();
            assert_eq!(p.group, None, "{f}");
            assert_eq!(p.name, safe_name(name));
        }
    }

    #[test]
    fn same_name_peers_are_told_apart_by_the_id() {
        let a = chat_file("Amy", day(2026, 5, 6), "aaa");
        let b = chat_file("Amy", day(2026, 5, 6), "bbb");
        assert_ne!(a, b);
        assert!(chat_file_has_id(&a, "aaa") && !chat_file_has_id(&a, "bbb"));
        assert!(chat_file_has_id(&group_chat_file("Amy", 2, day(2026, 5, 6), "ccc"), "ccc"));
        assert!(!chat_file_has_id("nonsense.html", "nonsense"));
    }

    #[test]
    fn bad_chat_file_names_are_rejected() {
        for f in [
            "Amy_2026-12-15_abc.txt",
            "Amy_2026-13-15_abc.html",
            "Amy_2026-1-5_abc.html",
            "Amy_abc.html",
            "_2026-12-15_abc.html",
            "Amy_2026-12-15_.html",
            "2026-12-15_abc.html",
            "Grp1_2026-12-15_abc.html.bak",
            "",
        ] {
            assert_eq!(parse_chat_file(f), None, "{f}");
        }
    }

    #[test]
    fn avatars_round_trip() {
        let f = avatar_file("Amy B", "4cc16af6b59a");
        assert_eq!(f, "Amy-B_4cc16af6b59a.webp");
        assert_eq!(parse_avatar_file(&f), Some(AvatarFileName { name: "Amy-B".into(), id: "4cc16af6b59a".into() }));
        for bad in ["Amy.webp", "_abc.webp", "Amy_.webp", "Amy_abc.png"] {
            assert_eq!(parse_avatar_file(bad), None, "{bad}");
        }
    }

    #[test]
    fn group_number_comes_from_the_automatic_name() {
        assert_eq!(group_number("Amy's Group Chat 1"), Some(1));
        assert_eq!(group_number("Amy's Group Chat 12"), Some(12));
        assert_eq!(group_number("Group chat"), None);
        assert_eq!(group_number("7"), None);
        assert_eq!(group_number(""), None);
        assert_eq!(group_number("Family 99999999999"), None);
        assert_eq!(group_number("Family  4 "), Some(4));
    }
}
