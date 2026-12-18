//! The one place that defines every emoji and symbol glyph used as an icon. Use the namespaces (`icons::toggle::MIC`,
//! `icons::button::ATTACH`, ...) instead of writing emoji literals elsewhere in the code.

/// Sidebar toggles (drawn lightly blue when on, grey with a red slash when off).
pub mod toggle {
    pub const MIC: &str = "🎤";
    pub const SPEAKER: &str = "🎧";
    pub const CAMERA: &str = "📽️";
}

/// Buttons in the sidebar and the chat header/input bar.
pub mod button {
    pub const SETTINGS: &str = "⚙️";
    pub const NUDGE: &str = "🛎";
    pub const CALL_VOICE: &str = "📞";
    pub const CALL_VIDEO: &str = "📺";
    pub const ATTACH: &str = "📄️";
    pub const DRAWER: &str = "🤪️";
    /// Marks the start point of middle-click autoscroll in the chat log.
    pub const AUTOSCROLL: &str = "↕️";
}

/// Tab icons of the emoji picker, one per Unicode group.
pub mod category {
    pub const SMILEYS: &str = "😀";
    pub const PEOPLE: &str = "👍";
    pub const NATURE: &str = "🐶";
    pub const FOOD: &str = "🍕";
    pub const TRAVEL: &str = "🚀";
    pub const ACTIVITIES: &str = "⚽";
    pub const OBJECTS: &str = "💻";
    pub const SYMBOLS: &str = "❤";
    pub const FLAGS: &str = "🏁";
    pub const OTHER: &str = "✨";
}

/// Message delivery marks in the chat log.
pub mod status {
    pub const DELIVERED: &str = "✓";
    pub const READ: &str = "✓✓";
    pub const FAILED: &str = "✗";
    pub const UNKNOWN: &str = "?";
}

/// Plain symbols used by controls and lists (not emoji, but icons all the same).
pub mod symbol {
    pub const CHECK: &str = "✓";
    pub const MIXED: &str = "–";
    pub const CLOSE: &str = "✕";
    pub const SEND: &str = "➤";
    pub const EXPANDED: &str = "▾";
    pub const COLLAPSED: &str = "▸";
}

/// The small built-in emoji grid shown when the system has no emoji font for the full picker.
pub const QUICK: [&str; 64] = [
    "😀", "😁", "😂", "🤣", "😊", "😍", "😘", "😎",
    "🤔", "😅", "😢", "😭", "😡", "😴", "🤗", "🙄",
    "😉", "🙂", "😇", "🥰", "😋", "😜", "🤩", "😏",
    "😬", "😱", "🥳", "😮", "😐", "😑", "😌", "😔",
    "👍", "👎", "👏", "🙌", "🙏", "💪", "👋", "🤝",
    "💙", "💚", "💛", "💜", "💯", "🔥", "✨", "🎉",
    "☕", "🍕", "🍔", "🍺", "🎂", "🎵", "🚀", "🌈",
    "🐶", "🐱", "🌞", "🌙", "⚽", "🎮", "💻", "📞",
];

/// Everything else.
pub mod misc {
    pub const FILE: &str = "📄";
    /// Drawn once to find out whether the system has a usable emoji font.
    pub const PROBE: &str = "😀";
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_attach_button_shows_the_page_icon() {
        assert!(button::ATTACH.starts_with('\u{1F4C4}'));
        assert!(!button::ATTACH.contains('\u{1F4CE}'), "no paperclip");
    }

    #[test]
    fn quick_emoji_are_single_clusters_without_duplicates() {
        for e in QUICK {
            assert!(super::super::segment::is_emoji_cluster(e), "{e} is not one emoji");
        }
        let mut sorted = QUICK.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), QUICK.len());
    }
}
