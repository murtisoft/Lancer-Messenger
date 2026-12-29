//! The lines of a history page: messages, file cards, events and the day rules between them.

use super::{html::text_to_html, *};
use crate::layout::{day_label, layout_rows, Row};

/// The lines to append for `msg`, given the last message of the file (if any): a date rule when
/// the day changes, then the message with a header unless it stacks under the previous one.
pub(super) fn message_html(msg: &Message, sender: &str, outgoing: bool, prev: Option<&Slot>) -> String {
    let text = msg.text.replace('\r', "");
    let text_html = text_to_html(&text);
    // rule lines cannot be read back from the HTML: keep the original text beside it
    let attrs = if text_html.contains("<hr ") { format!(" data-text=\"{}\"", html_escape(&text)) } else { String::new() };
    let e = Entry { id: msg.id, from: &msg.from, time: msg.time, text_html, attrs, pic: String::new(), after: if outgoing { ticks::tick_span(Ticks::default()) } else { String::new() } };
    entry_html(&e, sender, outgoing, prev)
}

/// A file line: stacks like a message; the name is its text, the picture comes before it.
pub(super) fn file_html(f: &FileEntry, sender: &str, outgoing: bool, ticks: Option<Ticks>, prev: Option<&Slot>) -> String {
    let e = Entry {
        id: f.id,
        from: &f.from,
        time: f.time,
        text_html: html_escape(&f.name),
        attrs: format!(" data-file=\"{}\" data-size=\"{}\"", html_escape(&f.name), f.size),
        pic: card::card_open(&f.picture.as_deref().map(|p| format!("<img class=\"pic\" src=\"{}\" alt=\"\">", crate::history_image::data_uri(p))).unwrap_or_default()),
        after: card::card_close(f.size, &html_escape(&f.status), ticks),
    };
    entry_html(&e, sender, outgoing, prev)
}

/// One line of a history page before it is turned into HTML: a message or a file.
struct Entry<'a> {
    id: Uuid,
    from: &'a UserId,
    time: DateTime<Local>,
    /// Already escaped.
    text_html: String,
    /// Extra attributes of the opening tag (leading space), already escaped.
    attrs: String,
    /// Before the text: the `<img>` of a file, inside its card (`card::card_open`), or empty.
    pic: String,
    /// After the text: the rest of the card (`card::card_close`), or empty.
    after: String,
}

/// The day rule when the day changes, then the line with a header unless it stacks under the previous one.
fn entry_html(e: &Entry, sender: &str, outgoing: bool, prev: Option<&Slot>) -> String {
    let this = Slot { sender: sender_key(&e.from.0, sender), day: e.time.date_naive(), system: false };
    with_day_rule(this, prev, |header| entry_line(e, sender, outgoing, header))
}

/// The HTML that adds `this` after `prev`: the day rule when the day changes, then `line` (told whether
/// the line starts with a header; an event line never does).
fn with_day_rule(this: Slot, prev: Option<&Slot>, line: impl Fn(bool) -> String) -> String {
    let mut slots: Vec<Slot> = prev.cloned().into_iter().collect();
    let before = layout_rows(&slots).len();
    slots.push(this);
    let mut out = String::new();
    for row in layout_rows(&slots).into_iter().skip(before) {
        match row {
            Row::DayRule(day) => out.push_str(&format!("<div class=\"day\" data-day=\"{day}\"><span>{}</span></div>\n", day_label(day))),
            Row::Message { header, .. } => out.push_str(&line(header)),
            Row::System { .. } => out.push_str(&line(false)),
        }
    }
    out
}

/// An event line: the day rule when the day changes, then the centered note (it breaks a stack of messages).
pub(super) fn event_html(time: DateTime<Local>, text: &str, prev: Option<&Slot>) -> String {
    let this = Slot { sender: String::new(), day: time.date_naive(), system: true };
    with_day_rule(this, prev, |_| format!("{SYS_OPEN} data-time=\"{}\"><span class=\"time\">{}</span>{}</div>\n", time.to_rfc3339(), time.format("%H:%M"), html_escape(&text.replace(['\r', '\n'], " "))))
}

fn entry_line(e: &Entry, sender: &str, outgoing: bool, header: bool) -> String {
    let who = html_escape(sender);
    let lead = if header {
        format!(
            "<span class=\"av av-{stem}\"></span><div class=\"col\"><div class=\"head\"><span class=\"who\">{who}</span> <span class=\"time\">{time}</span></div>",
            stem = avatar_cache::file_stem(e.from),
            time = e.time.format("%H:%M"),
        )
    } else {
        format!("<div class=\"pad\"><span class=\"time\">{}</span></div><div class=\"col\">", e.time.format("%H:%M"))
    };
    format!(
        "<div class=\"msg {dir}{first}\" data-id=\"{id}\" data-from=\"{from}\" data-name=\"{who}\" data-time=\"{rfc}\"{attrs}>{lead}{pic}<span class=\"text\">{text}</span>{after}</div></div>\n",
        dir = if outgoing { "out" } else { "in" },
        first = if header { " first" } else { "" },
        id = e.id,
        from = html_escape(&e.from.0),
        rfc = e.time.to_rfc3339(),
        attrs = e.attrs,
        pic = e.pic,
        after = e.after,
        text = e.text_html,
    )
}

/// `(stem, sender, name)` of every header line in `lines` (each stem once).
pub(super) fn header_stems(lines: &str) -> Vec<(String, UserId, String)> {
    let mut out: Vec<(String, UserId, String)> = Vec::new();
    for line in lines.lines().filter(|l| l.starts_with("<div class=\"msg ")) {
        let Some(at) = line.find("class=\"av av-") else { continue };
        let tag = &line[..line.find('>').unwrap_or(line.len())];
        let Some(from) = attr(tag, "data-from") else { continue };
        let stem: String = line[at + 13..].chars().take_while(|c| *c != '"').collect();
        if !out.iter().any(|(s, _, _)| *s == stem) {
            out.push((stem, UserId(html_unescape(from)), html_unescape(attr(tag, "data-name").unwrap_or_default())));
        }
    }
    out
}
