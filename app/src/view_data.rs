//! Pure conversions from core data to what the UI shows (no UI state here).

use lancer_core::{group_chats::GroupChat, identity::UserId, model::{Profile, Status}};
use slint::{Color, Image, Rgba8Pixel, SharedPixelBuffer};

use crate::{
    i18n::{tr, tr_args},
    UserStatus,
};

pub use lancer_core::letter_avatar::initial_for;

/// Same key always gives the same colour (`core::letter_avatar`).
pub fn tint_for(key: &str) -> Color {
    let (r, g, b) = lancer_core::letter_avatar::tint_rgb(key);
    Color::from_rgb_u8(r, g, b)
}

pub fn ui_status(s: Status) -> UserStatus {
    match s {
        Status::Online => UserStatus::Online,
        Status::Busy => UserStatus::Busy,
        Status::Away => UserStatus::Away,
        Status::Stealth => UserStatus::Stealth,
    }
}

pub fn core_status(s: UserStatus) -> Status {
    match s {
        UserStatus::Online => Status::Online,
        UserStatus::Busy => Status::Busy,
        UserStatus::Away => Status::Away,
        UserStatus::Stealth => Status::Stealth,
    }
}

/// App version shown in the window title: year.counter. It comes from `[workspace.package] version` in the root
/// `Cargo.toml` (`year.counter.0`, Cargo needs three parts): the trailing `.0` is cut off here.
pub const VERSION: &str = {
    let full = env!("CARGO_PKG_VERSION").as_bytes();
    match std::str::from_utf8(full.split_at(full.len() - 2).0) {
        Ok(s) => s,
        Err(_) => "",
    }
};

/// Window title with the total unread count: `Lancer 2026.40`, `(3) Lancer 2026.40`, `(99+) Lancer 2026.40`.
pub fn window_title(unread: i32) -> String {
    match unread {
        i32::MIN..=0 => format!("Lancer {VERSION}"),
        1..=99 => format!("({unread}) Lancer {VERSION}"),
        _ => format!("(99+) Lancer {VERSION}"),
    }
}

pub fn status_text(s: Status) -> String {
    match s {
        Status::Online => tr("Online"),
        Status::Busy => tr("Busy"),
        Status::Away => tr("Away"),
        Status::Stealth => tr("Stealth"),
    }
}

/// The typing row above the message box: nobody = empty, one = "Amy is typing…", more = "Multiple people are typing…".
pub fn typing_label(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => tr_args("{} is typing…", &[one]),
        _ => tr("Multiple people are typing…"),
    }
}

/// Members as a comma list for the list row and the top bar: other members A-Z, then "You"
/// ("Amy, Bob, You"). `name_of` gives a member's display name.
pub fn group_chat_detail(g: &GroupChat, me: &UserId, name_of: impl Fn(&UserId) -> String) -> String {
    let mut names: Vec<String> = g.members.iter().filter(|m| *m != me).map(|m| name_of(m)).collect();
    names.sort_by_key(|n| n.to_lowercase());
    if g.members.contains(me) {
        names.push(tr("You"));
    }
    names.join(", ")
}

/// Decode PNG/JPEG bytes; empty image when there are none or they cannot be read.
pub fn avatar_image(bytes: Option<&[u8]>) -> Image {
    let Some(bytes) = bytes else { return Image::default() };
    match image::load_from_memory(bytes) {
        Ok(img) => {
            let rgba = img.to_rgba8();
            let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(rgba.as_raw(), rgba.width(), rgba.height());
            Image::from_rgba8(buf)
        }
        Err(e) => {
            tracing::warn!("bad avatar image: {e}");
            Image::default()
        }
    }
}

/// Name to show for a peer we have no profile for: the OS-account part of `id@user`.
pub fn fallback_name(profile: Option<&Profile>, id: &str) -> String {
    match profile {
        Some(p) => p.shown_name().to_string(),
        None => id.rsplit('@').next().unwrap_or(id).to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tint_is_the_core_colour() {
        let (c, (r, g, b)) = (tint_for("whoever"), lancer_core::letter_avatar::tint_rgb("whoever"));
        assert_eq!((c.red(), c.green(), c.blue()), (r, g, b));
    }

    #[test]
    fn title_shows_unread_total() {
        assert_eq!(window_title(0), format!("Lancer {VERSION}"));
        assert_eq!(window_title(-1), format!("Lancer {VERSION}"));
        assert_eq!(window_title(3), format!("(3) Lancer {VERSION}"));
        assert_eq!(window_title(99), format!("(99) Lancer {VERSION}"));
        assert_eq!(window_title(100), format!("(99+) Lancer {VERSION}"));
    }

    #[test]
    fn typing_label_by_count() {
        let n = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(typing_label(&[]), "");
        assert_eq!(typing_label(&n(&["Amy"])), "Amy is typing…");
        assert_eq!(typing_label(&n(&["Amy", "Bob"])), "Multiple people are typing…");
        assert_eq!(typing_label(&n(&["Amy", "Bob", "Cy"])), "Multiple people are typing…");
    }

    #[test]
    fn bad_avatar_bytes_give_empty_image() {
        assert_eq!(avatar_image(Some(&[1, 2, 3])).size().width, 0);
        assert_eq!(avatar_image(None).size().width, 0);
    }

    #[test]
    fn fallback_name_uses_account_part() {
        assert_eq!(fallback_name(None, "AA:BB@amy"), "amy");
    }

    #[test]
    fn group_chat_detail_lists_names_a_to_z_with_you_last() {
        let u = |n: &str| UserId(format!("{n}@t"));
        let g = GroupChat { id: uuid::Uuid::nil(), name: "G".into(), version: 1, members: vec![u("bob"), u("me"), u("Amy")] };
        let name_of = |id: &UserId| id.0.split('@').next().unwrap().to_string();
        assert_eq!(group_chat_detail(&g, &u("me"), name_of), "Amy, bob, You");
        // not a member (should not happen): no "You"
        assert_eq!(group_chat_detail(&g, &u("zed"), name_of), "Amy, bob, me");
    }
}
