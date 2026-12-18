//! The default avatar of someone without a picture: the first letter of the name on a colour that
//! depends on the user (or chat) key. Shared by the app (`view_data`) and the history pages.

/// Fixed palette for avatar backgrounds.
pub const PALETTE: [(u8, u8, u8); 8] = [
    (0x58, 0x65, 0xf2),
    (0xeb, 0x45, 0x9e),
    (0xf0, 0xb2, 0x32),
    (0x3b, 0xa5, 0x5d),
    (0xa0, 0x6c, 0xd5),
    (0x2e, 0xa6, 0xa6),
    (0xe8, 0x74, 0x3b),
    (0x4a, 0xa3, 0xdf),
];

/// FNV-1a: stable across Rust versions and platforms (unlike `DefaultHasher`).
fn fnv1a(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3))
}

/// Same key always gives the same colour (red, green, blue).
pub fn tint_rgb(key: &str) -> (u8, u8, u8) {
    PALETTE[(fnv1a(key) % PALETTE.len() as u64) as usize]
}

/// First character of the name, upper-cased; `?` for an empty name. Emoji work too.
pub fn initial_for(name: &str) -> String {
    name.trim().chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_else(|| "?".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tint_is_stable_and_in_palette() {
        assert_eq!(tint_rgb("AA:BB@amy"), tint_rgb("AA:BB@amy"));
        assert!(PALETTE.contains(&tint_rgb("whoever")));
    }

    #[test]
    fn initials() {
        assert_eq!(initial_for(" amy"), "A");
        assert_eq!(initial_for("😀 joe"), "😀");
        assert_eq!(initial_for("  "), "?");
    }
}
