//! Pure: split text into plain-text and emoji runs. Grapheme clusters (UAX #29) already keep ZWJ
//! sequences, skin tones, flags and keycaps together; each cluster is then classified without any
//! emoji table crate, from a small set of ranges (an approximation of Emoji_Presentation).

use unicode_segmentation::UnicodeSegmentation;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Run<'a> {
    Text(&'a str),
    Emoji(&'a str),
}

const VS16: char = '\u{FE0F}';
const KEYCAP: char = '\u{20E3}';

/// Splits `text` into runs that concatenate back to `text`; neighbouring plain clusters are merged
/// into one `Text` run, every emoji cluster is its own `Emoji` run.
pub fn segment(text: &str) -> Vec<Run<'_>> {
    let mut runs = Vec::new();
    let mut text_start: Option<usize> = None;
    for (i, g) in text.grapheme_indices(true) {
        if is_emoji_cluster(g) {
            if let Some(s) = text_start.take() {
                runs.push(Run::Text(&text[s..i]));
            }
            runs.push(Run::Emoji(g));
        } else if text_start.is_none() {
            text_start = Some(i);
        }
    }
    if let Some(s) = text_start {
        runs.push(Run::Text(&text[s..]));
    }
    runs
}

/// True when one grapheme cluster should be drawn from the emoji font.
pub fn is_emoji_cluster(g: &str) -> bool {
    let Some(first) = g.chars().next() else { return false };
    if g.chars().filter(|c| is_regional_indicator(*c)).count() >= 2 {
        return true; // flag
    }
    if g.contains(KEYCAP) {
        return matches!(first, '0'..='9' | '#' | '*');
    }
    if g.contains(VS16) {
        return !first.is_ascii(); // "1\u{FE0F}" alone stays text
    }
    !is_regional_indicator(first) && is_emoji_presentation(first)
}

fn is_regional_indicator(c: char) -> bool {
    ('\u{1F1E6}'..='\u{1F1FF}').contains(&c)
}

/// Code points drawn as emoji without a variation selector.
fn is_emoji_presentation(c: char) -> bool {
    let u = c as u32;
    matches!(u,
        0x1F000..=0x1FAFF
        | 0x231A..=0x231B | 0x23E9..=0x23EC | 0x23F0 | 0x23F3 | 0x25FD..=0x25FE
        | 0x2614..=0x2615 | 0x2648..=0x2653 | 0x267F | 0x2693 | 0x26A1 | 0x26AA..=0x26AB
        | 0x26BD..=0x26BE | 0x26C4..=0x26C5 | 0x26CE | 0x26D4 | 0x26EA | 0x26F2..=0x26F3
        | 0x26F5 | 0x26FA | 0x26FD | 0x2705 | 0x270A..=0x270B | 0x2728 | 0x274C | 0x274E
        | 0x2753..=0x2755 | 0x2757 | 0x2795..=0x2797 | 0x27B0 | 0x27BF | 0x2B1B..=0x2B1C
        | 0x2B50 | 0x2B55)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAMILY: &str = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";

    #[test]
    fn plain_text_is_one_text_run() {
        assert_eq!(segment("hello, world 1 2 3 (c)"), vec![Run::Text("hello, world 1 2 3 (c)")]);
        assert!(segment("").is_empty());
    }

    #[test]
    fn emoji_splits_the_text_around_it() {
        assert_eq!(segment("hi \u{1F600}!"), vec![Run::Text("hi "), Run::Emoji("\u{1F600}"), Run::Text("!")]);
        assert_eq!(segment("\u{1F600}\u{1F355}"), vec![Run::Emoji("\u{1F600}"), Run::Emoji("\u{1F355}")]);
    }

    #[test]
    fn sequences_stay_one_emoji() {
        for seq in [FAMILY, "\u{1F1F9}\u{1F1F7}", "\u{1F44D}\u{1F3FD}", "1\u{FE0F}\u{20E3}", "\u{2764}\u{FE0F}"] {
            assert_eq!(segment(seq), vec![Run::Emoji(seq)], "{seq:?}");
        }
    }

    #[test]
    fn digits_and_symbols_without_emoji_form_stay_text() {
        for t in ["1", "#", "*", "1\u{FE0F}", "\u{2764}", "\u{a9}"] {
            assert_eq!(segment(t), vec![Run::Text(t)], "{t:?}");
        }
    }

    #[test]
    fn runs_always_concatenate_back_to_the_text() {
        let text = format!("a{FAMILY}b \u{1F1F9}\u{1F1F7}\u{1F1E9}\u{1F1EA} 1\u{FE0F}\u{20E3} end \u{1F44D}\u{1F3FD}");
        let back: String = segment(&text).iter().map(|r| match r { Run::Text(t) | Run::Emoji(t) => *t }).collect();
        assert_eq!(back, text);
    }
}

