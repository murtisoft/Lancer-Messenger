//! How text with emoji is set up for `cosmic-text`: plain runs use the sans-serif font, emoji runs
//! the system emoji font, `EMOJI_FACTOR` times the text size.

use cosmic_text::{Attrs, Family, Metrics};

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

/// The runs of a text as rich-text spans: plain runs in `base`, emoji runs in `emoji`.
pub(super) fn spans<'a>(runs: &[Run<'a>], base: &Attrs<'static>, emoji: &Attrs<'static>) -> Vec<(&'a str, Attrs<'static>)> {
    runs.iter()
        .map(|run| match *run {
            Run::Text(t) => (t, base.clone()),
            Run::Emoji(e) => (e, emoji.clone()),
        })
        .collect()
}
