//! The file card of a history page: the same look as the card in the chat log (picture or file icon,
//! name, `size  ·  status`), frozen as it was when the line was saved.

use super::ticks::tick_span;
use crate::delivery::Ticks;

/// Card style (colours from the page variables, which copy `app/ui/theme.slint`).
pub const CARD_STYLE: &str = r#".card{display:flex;gap:var(--space-md);align-items:flex-start;max-width:360px;box-sizing:border-box;padding:var(--space-md);background:var(--bg-input);border:1px solid var(--border);border-radius:8px}
.card .cm{min-width:0}
.card .text{display:block;font-weight:700}
.card .meta{display:block;margin-top:var(--space-xs);color:var(--text-secondary);font-size:var(--font-sm)}
.card .ficon{flex:none;font-size:28px;line-height:34px}"#;

/// 1024-based, one decimal from KB up: `0 B`, `512 B`, `1.5 KB`, `3.2 MB` (same as the card in the app).
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// What comes before the name inside the line: the card frame, then the picture of the file (`<img>`)
/// or the file icon.
pub fn card_open(pic_html: &str) -> String {
    let pic = if pic_html.is_empty() { "<span class=\"ficon\">\u{1F4C4}</span>" } else { pic_html };
    format!("<div class=\"card\">{pic}<div class=\"cm\">")
}

/// What comes after the name: `size  ·  status`, the ticks of our own sends (`None` for a received file,
/// see `ticks::tick_span`) and the end of the card. `status` is already escaped.
pub fn card_close(size: u64, status_html: &str, ticks: Option<Ticks>) -> String {
    let ticks = ticks.map(tick_span).unwrap_or_default();
    format!("<span class=\"meta\">{}  ·  {status_html}{ticks}</span></div></div>", format_size(size))
}

/// The status of a saved card, read back: the text between `  ·  ` and the tick span (or the end of the card)
/// in `rest`, the line from the end of the name. Empty if the line has no such card.
pub fn card_status(rest: &str) -> String {
    const META: &str = "<span class=\"meta\">";
    const DOT: &str = "  ·  ";
    let Some(meta) = rest.find(META).map(|i| &rest[i + META.len()..]) else { return String::new() };
    let Some(from) = meta.find(DOT).map(|i| &meta[i + DOT.len()..]) else { return String::new() };
    super::html_unescape(&from[..from.find('<').unwrap_or(from.len())])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delivery::Tick;

    #[test]
    fn sizes_are_formatted_1024_based() {
        assert_eq!((format_size(0).as_str(), format_size(1536).as_str()), ("0 B", "1.5 KB"));
        assert_eq!(format_size(3 * 1024 * 1024 + 200_000), "3.2 MB");
    }

    #[test]
    fn card_has_icon_without_a_picture_and_ticks_only_when_sent() {
        assert!(card_open("").contains("ficon") && card_open("<img>").contains("<img>"));
        let both = Ticks { sent: Tick::Ok, delivered: Tick::Ok };
        assert!(card_close(10, "Sent", Some(both)).contains("10 B  ·  Sent<span class=\"tk\">\u{2713}\u{2713}</span>"));
        assert!(!card_close(10, "Received", None).contains('\u{2713}'));
    }
}
