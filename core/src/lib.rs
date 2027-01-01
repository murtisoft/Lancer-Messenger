//! Lancer core: protocol, crypto, networking, storage. No UI code here.

pub mod archive;
pub mod audio;
pub mod avatar;
pub mod avatar_cache;
pub mod call;
pub mod call_event;
pub mod debuglog;
pub mod delivery;
pub mod discovery;
pub mod dirs;
pub mod engine;
pub mod file_names;
pub mod fsutil;
pub mod group_call;
pub mod call_board;
pub mod group_chats;
pub mod layout;
pub mod letter_avatar;
pub mod history;
pub mod history_image;
pub mod identity;
pub mod listing;
pub mod mesh;
pub mod model;
pub mod net;
pub mod notify;
pub mod outbox;
pub mod presence;
pub mod preview;
pub mod procstat;
pub mod protocol;
pub mod secure;
pub mod share;
pub mod transfer;
pub mod trust;
pub mod typing;
pub mod video;

pub const APP_NAME: &str = "Lancer";
pub const DISCOVERY_PORT: u16 = 47800;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constants() {
        assert_eq!(APP_NAME, "Lancer");
        assert_eq!(DISCOVERY_PORT, 47800);
    }
}
