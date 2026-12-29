//! The delivery ticks of a saved line (20.2.3): a `<span class="tk">` at the end of an outgoing line,
//! rewritten in place when the delivery state of the message changes (the pages are append-only
//! otherwise). Pure text work; `History::update_ticks` reads and writes the page.

use std::fs;

use anyhow::Result;
use chrono::NaiveDate;
use uuid::Uuid;

use super::{attr, History};
use crate::{
    delivery::{Tick, Ticks},
    model::ChatId,
};

const TICK_OPEN: &str = "<span class=\"tk\">";
const SPAN_CLOSE: &str = "</span>";

fn glyph(tick: Tick) -> &'static str {
    match tick {
        Tick::Pending => "",
        Tick::Ok => "\u{2713}",
        Tick::Cross => "\u{2717}",
        Tick::Question => "?",
    }
}

/// The ticks as the span at the end of a line: `✓✓`, `✓✗`, `✓?`, `✓` (a pending tick is left out).
pub fn tick_span(ticks: Ticks) -> String {
    format!("{TICK_OPEN}{}{}{SPAN_CLOSE}", glyph(ticks.sent), glyph(ticks.delivered))
}

/// The ticks saved on one line: `None` when it has no tick span (a received line). The span holds one glyph per tick, a pending tick has none.
pub fn parse_ticks(line: &str) -> Option<Ticks> {
    let from = line.find(TICK_OPEN)? + TICK_OPEN.len();
    let glyphs = &line[from..from + line[from..].find(SPAN_CLOSE)?];
    let tick = |c: Option<char>| match c {
        Some('\u{2713}') => Tick::Ok,
        Some('\u{2717}') => Tick::Cross,
        Some('?') => Tick::Question,
        _ => Tick::Pending,
    };
    let mut chars = glyphs.chars();
    Some(Ticks { sent: tick(chars.next()), delivered: tick(chars.next()) })
}

/// `page` with the tick span of line `id` replaced by `ticks`. `None` when nothing changes: the page has
/// no such line, the line has no tick span, or it already shows these ticks.
pub fn rewrite_ticks(page: &str, id: Uuid, ticks: Ticks) -> Option<String> {
    let want = id.to_string();
    let new = tick_span(ticks);
    let mut out = String::with_capacity(page.len() + 16);
    let mut done = false;
    for line in page.split_inclusive('\n') {
        if !done && line.starts_with("<div class=\"msg ") {
            let tag = &line[..line.find('>').unwrap_or(line.len())];
            if attr(tag, "data-id") == Some(want.as_str()) {
                let from = line.find(TICK_OPEN)?;
                let to = from + line[from..].find(SPAN_CLOSE)? + SPAN_CLOSE.len();
                if line[from..to] == new {
                    return None;
                }
                out.push_str(&line[..from]);
                out.push_str(&new);
                out.push_str(&line[to..]);
                done = true;
                continue;
            }
        }
        out.push_str(line);
    }
    done.then_some(out)
}

impl History {
    /// Show `ticks` on our line `id` saved on `day` in `chat`. `Ok(false)`: nothing changed (no such page or
    /// line, a received line, or the same ticks).
    pub fn update_ticks(&self, chat: &ChatId, day: NaiveDate, id: Uuid, ticks: Ticks) -> Result<bool> {
        let _guard = self.lock.lock().unwrap();
        // only a file that exists: `path_for_day` would reserve a group chat number for a missing one
        let Some((_, path)) = self.day_files(chat).into_iter().find(|(d, _)| *d == day) else { return Ok(false) };
        let Ok(html) = fs::read_to_string(&path) else { return Ok(false) };
        let Some(new) = rewrite_ticks(&html, id, ticks) else { return Ok(false) };
        crate::fsutil::atomic_write(&path, new.as_bytes())?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Tick; 4] = [Tick::Pending, Tick::Ok, Tick::Cross, Tick::Question];

    fn line(id: Uuid, ticks: &str) -> String {
        format!("<div class=\"msg out first\" data-id=\"{id}\" data-from=\"ME\" data-name=\"Me\" data-time=\"t\"><div class=\"co\"><span class=\"text\">hi</span>{ticks}</div></div>\n")
    }

    #[test]
    fn the_span_shows_a_glyph_per_tick() {
        let t = |sent, delivered| tick_span(Ticks { sent, delivered });
        assert_eq!(t(Tick::Ok, Tick::Ok), "<span class=\"tk\">\u{2713}\u{2713}</span>");
        assert_eq!(t(Tick::Ok, Tick::Cross), "<span class=\"tk\">\u{2713}\u{2717}</span>");
        assert_eq!(t(Tick::Ok, Tick::Pending), "<span class=\"tk\">\u{2713}</span>");
        assert_eq!(t(Tick::Question, Tick::Pending), "<span class=\"tk\">?</span>");
        assert_eq!(tick_span(Ticks::default()), "<span class=\"tk\"></span>");
    }

    #[test]
    fn every_pair_of_ticks_reads_back() {
        for sent in ALL {
            for delivered in ALL {
                // a second tick without a first one is never saved (a pending first tick shows nothing)
                if sent == Tick::Pending && delivered != Tick::Pending {
                    continue;
                }
                let ticks = Ticks { sent, delivered };
                assert_eq!(parse_ticks(&line(Uuid::nil(), &tick_span(ticks))), Some(ticks), "{ticks:?}");
            }
        }
        assert_eq!(parse_ticks(&line(Uuid::nil(), "")), None, "a line without the span");
    }

    #[test]
    fn only_the_line_of_that_id_is_rewritten() {
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let page = format!("<body>\n{}{}</body>\n", line(a, &tick_span(Ticks::default())), line(b, &tick_span(Ticks::default())));
        let ok = Ticks { sent: Tick::Ok, delivered: Tick::Ok };
        let new = rewrite_ticks(&page, b, ok).unwrap();
        assert_eq!(new, format!("<body>\n{}{}</body>\n", line(a, &tick_span(Ticks::default())), line(b, &tick_span(ok))));
        assert_eq!(rewrite_ticks(&new, b, ok), None, "same ticks again");
        assert_eq!(rewrite_ticks(&page, Uuid::new_v4(), ok), None, "no such line");
        let received = line(a, "");
        assert_eq!(rewrite_ticks(&received, a, ok), None, "a line without the span");
    }
}
