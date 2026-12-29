//! How text with emoji is set up for `cosmic-text`: plain runs use the sans-serif font, emoji runs
//! the system emoji font, `EMOJI_FACTOR` times the text size.

use cosmic_text::{Attrs, Color, Family, Metrics};

use super::multiline::Tint;
use super::segment::Run;

/// Emoji are drawn this many times larger than the surrounding text.
const EMOJI_FACTOR: f32 = 1.5;
/// Line height of an emoji, as a multiple of its own size.
const EMOJI_LINE: f32 = 1.1;

/// The attributes of plain text (sans-serif) and of emoji runs (the emoji font at `EMOJI_FACTOR` times
/// `size`, never a shorter line than `line_h`; the plain font when there is no emoji font).
pub(super) fn faces(family: Option<&'static str>, size: f32, line_h: f32) -> (Attrs<'static>, Attrs<'static>) {
    let base = Attrs::new().family(Family::SansSerif);
    let emoji_px = size * EMOJI_FACTOR;
    let metrics = Metrics::new(emoji_px, (emoji_px * EMOJI_LINE).max(line_h));
    let emoji = match family {
        Some(f) => Attrs::new().family(Family::Name(f)),
        None => base.clone(),
    };
    (base.clone(), emoji.metrics(metrics))
}

/// The runs of a text as rich-text spans: plain runs in `base`, emoji runs in `emoji`. A plain run is cut at
/// the edges of `tints` and the parts inside one get its colour.
pub(super) fn spans<'a>(runs: &[Run<'a>], base: &Attrs<'static>, emoji: &Attrs<'static>, tints: &[Tint]) -> Vec<(&'a str, Attrs<'static>)> {
    let mut out = Vec::with_capacity(runs.len());
    let mut at = 0; // byte offset of the run in the whole text
    for run in runs {
        let (t, attrs) = match *run {
            Run::Text(t) => (t, base),
            Run::Emoji(e) => (e, emoji),
        };
        let plain = matches!(run, Run::Text(_));
        let mut from = 0;
        while plain && from < t.len() && !tints.is_empty() {
            let abs = at + from;
            let inside = tints.iter().find(|&&(s, e, _)| s <= abs && abs < e);
            // the next edge after `abs`, inside this run
            let edge = tints.iter().flat_map(|&(s, e, _)| [s, e]).filter(|&b| b > abs).min().map_or(t.len(), |b| (b - at).min(t.len()));
            let to = if t.is_char_boundary(edge) && edge > from { edge } else { t.len() };
            let attrs = match inside {
                Some(&(_, _, c)) => attrs.clone().color(Color::rgb(c[0], c[1], c[2])),
                None => attrs.clone(),
            };
            out.push((&t[from..to], attrs));
            from = to;
        }
        if from == 0 {
            out.push((t, attrs.clone())); // no tints, an emoji run or an empty run
        }
        at += t.len();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emoji::segment::segment;

    fn coloured(text: &str, tints: &[Tint]) -> (String, Vec<String>) {
        let (base, emoji) = faces(None, 15.0, 20.0);
        let out = spans(&segment(text), &base, &emoji, tints);
        let joined = out.iter().map(|(t, _)| *t).collect();
        (joined, out.iter().filter(|(_, a)| a.color_opt.is_some()).map(|(t, _)| t.to_string()).collect())
    }

    #[test]
    fn a_tint_colours_only_its_range_and_the_text_stays_whole() {
        let text = "see https://a.com \u{1F600} now";
        let (joined, tinted) = coloured(text, &[(4, 17, [1, 2, 3])]);
        assert_eq!(joined, text);
        assert_eq!(tinted, ["https://a.com"]);
    }

    #[test]
    fn several_tints_and_no_tints() {
        let (joined, tinted) = coloured("ab cd", &[(0, 2, [1, 2, 3]), (3, 5, [1, 2, 3])]);
        assert_eq!((joined.as_str(), tinted), ("ab cd", vec!["ab".to_string(), "cd".to_string()]));
        let (_, none) = coloured("ab cd", &[]);
        assert!(none.is_empty());
    }
}
