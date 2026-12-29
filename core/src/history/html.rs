//! The fixed parts of a history page: style, page head, escaping, message text and avatar rules.

use super::card;
use crate::{
    identity::UserId,
    layout::{split_rules, Part},
};

/// Page style. The variables are copied from `app/ui/theme.slint` so a saved chat looks like the
/// chat in the program (keep the two in sync). Classes for the layout of 6b.5.3: `.day` (date
/// rule), `.msg` (row; `.first` starts a sender run, otherwise the row is stacked), `.av`/`.pad`
/// (avatar / blank space under it), `.col`, `.head` (`.who` + `.time`), `.text`, `hr.rule`, `.sys`.
pub(super) const STYLE: &str = r#"
:root{--bg-sidebar:#36393f;--bg-chat:#40444b;--bg-input:#4a4e57;--border:#2b2e33;
--text-primary:#f2f3f5;--text-secondary:#c4c9d0;--text-muted:#959ba5;--accent:#5865f2;
--font-xs:11px;--font-sm:13px;--font-md:15px;--font-lg:18px;
--space-xs:4px;--space-sm:8px;--space-md:12px;--space-lg:16px;--space-xl:24px;--avatar:40px}
html{background:var(--bg-sidebar)}
body{background:var(--bg-chat);color:var(--text-primary);font-family:system-ui,"Segoe UI",Roboto,sans-serif;font-size:var(--font-md);max-width:50rem;min-height:100vh;margin:0 auto;padding:0 var(--space-lg)}
h1{font-size:var(--font-lg);margin:0;padding:var(--space-md) 0;border-bottom:1px solid var(--border)}
#log{padding:var(--space-sm) 0 var(--space-xl)}
.msg{position:relative;display:flex;gap:var(--space-md);padding:0 var(--space-sm) 2px;overflow-wrap:anywhere}
.msg.out .col{padding-right:24px}
.msg.first{padding-top:var(--space-sm)}
.av{flex:none;width:var(--avatar);height:var(--avatar);border-radius:20%;background:center/cover no-repeat}
.pad{flex:none;width:var(--avatar);text-align:center}
.col{flex:1;min-width:0}
.head{display:flex;align-items:baseline;gap:var(--space-sm)}
.who{font-weight:700;color:var(--text-primary)}
.time{color:var(--text-muted);font-size:var(--font-xs)}
.text{color:var(--text-primary)}
.tk{position:absolute;right:var(--space-sm);bottom:2px;color:var(--text-muted);font-size:var(--font-xs);line-height:1}
.day{display:flex;align-items:center;gap:var(--space-md);margin:var(--space-md) 0 var(--space-xs);color:var(--text-muted);font-size:var(--font-xs);font-weight:700}
.day::before,.day::after{content:"";flex:1;border-top:1px solid var(--border)}
hr.rule{border:0;border-top:1px solid rgba(149,155,165,.5);margin:4px 0}
.sys{position:relative;text-align:center;color:var(--text-muted);font-size:var(--font-sm);padding:2px var(--space-sm)}
.sys .time{position:absolute;left:var(--space-sm);top:3px;width:var(--avatar);text-align:center}
.pic{display:block;max-width:100px;max-height:100px;margin:2px 0}
"#;

/// Escape text for HTML content and attribute values.
pub fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            // a line of the page is one record: newlines must not split it
            '\n' => out.push_str("&#10;"),
            '\r' => out.push_str("&#13;"),
            _ => out.push(c),
        }
    }
    out
}

/// Inverse of `html_escape` (single pass, so `&amp;lt;` correctly becomes `&lt;`).
pub fn html_unescape(s: &str) -> String {
    const ENTITIES: [(&str, char); 7] =
        [("&amp;", '&'), ("&lt;", '<'), ("&gt;", '>'), ("&quot;", '"'), ("&#39;", '\''), ("&#10;", '\n'), ("&#13;", '\r')];
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(c) = rest.chars().next() {
        if c == '&' {
            if let Some((ent, ch)) = ENTITIES.iter().find(|(e, _)| rest.starts_with(e)) {
                out.push(*ch);
                rest = &rest[ent.len()..];
                continue;
            }
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    out
}

pub(super) fn header(title: &str) -> String {
    let t = html_escape(title);
    let card_style = card::CARD_STYLE;
    format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
<meta name=\"color-scheme\" content=\"dark\">\n\
<title>{t}</title>\n<style>{STYLE}{card_style}</style>\n</head>\n<body>\n<h1>{t}</h1>\n<div id=\"log\">\n"
    )
}

/// Where a rule line (`--`, `==`, `__`) sits in a message.
const RULE_HTML: &str = "<hr class=\"rule\">";

/// Message text as HTML: escaped, newlines as `<br>`, rule lines as `<hr class="rule">`.
pub(super) fn text_to_html(text: &str) -> String {
    split_rules(text)
        .into_iter()
        .map(|part| match part {
            Part::Text(s) => s.split('\n').map(html_escape).collect::<Vec<_>>().join("<br>"),
            Part::Rule => RULE_HTML.to_string(),
        })
        .collect()
}

/// Inverse of `text_to_html` for text without rule lines (with them, the line keeps it in `data-text`).
pub(super) fn text_from_html(html: &str) -> String {
    html_unescape(&html.replace("<br>", "\n"))
}

/// The style line of a sender without a picture: the first letter of the name on the sender's colour,
/// like the default avatar in the chat (`letter_avatar`). It starts like `avatar_rule`, so a picture
/// that arrives later replaces it (`sender::rewrite_sender`).
pub(super) fn letter_rule(stem: &str, from: &UserId, name: &str) -> String {
    let (r, g, b) = crate::letter_avatar::tint_rgb(&from.0);
    let letter = crate::letter_avatar::initial_for(name).replace('\\', "\\\\").replace('"', "\\\"");
    format!(
        "<style>.av-{stem}{{background-color:#{r:02x}{g:02x}{b:02x};display:flex;align-items:center;justify-content:center;color:#fff;font-weight:700;font-size:18px}}.av-{stem}::after{{content:\"{letter}\"}}</style>\n"
    )
}

/// The style line that embeds an avatar for class `av-<stem>`: re-encoded like every history picture
/// (`history_image`, 1% quality, small); `None` when the bytes cannot be decoded.
pub(super) fn avatar_rule(stem: &str, bytes: &[u8]) -> Option<String> {
    let uri = crate::history_image::data_uri(&crate::history_image::from_picture(bytes)?);
    Some(format!("<style>.av-{stem}{{background-image:url({uri})}}</style>\n"))
}
