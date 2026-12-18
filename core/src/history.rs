//! Chat history as plain, standalone HTML files (one per chat and day, `[PeerName]_[Date]_[ID].html`, see
//! `file_names`), appended message by message.
//!
//! Each message is exactly one line inside `<div id="log">` so the file stays easy to
//! append to and to parse back. The page looks like the chat in the program: a date rule
//! (`<div class="day">`, own line) at the start of every day, and the avatar and name only on
//! the first message of a run from one sender (`first`); later ones stack under it.
//!
//! ```text
//! <div class="msg in first" data-id="UUID" data-from="USERID" data-name="NAME" data-time="RFC3339"><span class="av av-STEM"></span><div class="col"><div class="head"><span class="who">NAME</span> <span class="time">HH:MM</span></div><span class="text">TEXT with &lt;br&gt; for newlines</span></div></div>
//! <div class="msg in" data-id=".." data-from=".." data-name=".." data-time=".."><div class="pad"><span class="time">HH:MM</span></div><div class="col"><span class="text">TEXT</span></div></div>
//! ```
//!
//! The picture of a sender is embedded once per file, as `<style>.av-STEM{background-image:url(data:...)}</style>`
//! on its own line before the sender's first header in that file; every header only names the class.
//! The avatar is read from the `Avatars` folder next to the history folder. Without a picture the same line
//! holds the default avatar instead: the first letter of the name on the sender's colour (`letter_rule`).
//!
//! The next message is stacked or not by comparing with the last message line of the file
//! (`data-from`, `data-name`, `data-time`), see `layout::layout_rows`.
//!
//! An event of the chat log (call started/ended, joined, left, nudge) is one line `<div class="sys" data-time="RFC3339"><span class="time">HH:MM</span>TEXT</div>`;
//! it is never read back as a message and breaks a stack of messages (the next one gets a header again).
//!
//! The file always ends with `FOOTER`; appending rewrites just that tail.

mod card;
mod rename;
mod sender;
#[cfg(test)]
mod group_tests;
#[cfg(test)]
mod name_tests;
#[cfg(test)]
mod page_tests;

use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::PathBuf,
    sync::{Arc, Mutex},
};

use anyhow::Result;
use chrono::{DateTime, Local, NaiveDate};
use uuid::Uuid;

use crate::{
    avatar_cache,
    file_names::{chat_file, direct_id, group_chat_file, group_id, group_number, parse_chat_file, safe_name},
    identity::{Identity, UserId},
    layout::{day_label, layout_rows, split_rules, Part, Row, Slot},
    model::{ChatId, Message},
};

pub const FOOTER: &str = "</div>\n</body>\n</html>\n";

/// Page style. The variables are copied from `app/ui/theme.slint` so a saved chat looks like the
/// chat in the program (keep the two in sync). Classes for the layout of 6b.5.3: `.day` (date
/// rule), `.msg` (row; `.first` starts a sender run, otherwise the row is stacked), `.av`/`.pad`
/// (avatar / blank space under it), `.col`, `.head` (`.who` + `.time`), `.text`, `hr.rule`, `.sys`.
const STYLE: &str = r#"
:root{--bg-sidebar:#36393f;--bg-chat:#40444b;--bg-input:#4a4e57;--border:#2b2e33;
--text-primary:#f2f3f5;--text-secondary:#c4c9d0;--text-muted:#959ba5;--accent:#5865f2;
--font-xs:11px;--font-sm:13px;--font-md:15px;--font-lg:18px;
--space-xs:4px;--space-sm:8px;--space-md:12px;--space-lg:16px;--space-xl:24px;--avatar:40px}
html{background:var(--bg-sidebar)}
body{background:var(--bg-chat);color:var(--text-primary);font-family:system-ui,"Segoe UI",Roboto,sans-serif;font-size:var(--font-md);max-width:50rem;min-height:100vh;margin:0 auto;padding:0 var(--space-lg)}
h1{font-size:var(--font-lg);margin:0;padding:var(--space-md) 0;border-bottom:1px solid var(--border)}
#log{padding:var(--space-sm) 0 var(--space-xl)}
.msg{display:flex;gap:var(--space-md);padding:0 var(--space-sm) 2px;overflow-wrap:anywhere}
.msg.first{padding-top:var(--space-sm)}
.av{flex:none;width:var(--avatar);height:var(--avatar);border-radius:20%;background:center/cover no-repeat}
.pad{flex:none;width:var(--avatar);text-align:center}
.col{flex:1;min-width:0}
.head{display:flex;align-items:baseline;gap:var(--space-sm)}
.who{font-weight:700;color:var(--text-primary)}
.time{color:var(--text-muted);font-size:var(--font-xs)}
.text{color:var(--text-primary)}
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
            _ => out.push(c),
        }
    }
    out
}

/// Inverse of `html_escape` (single pass, so `&amp;lt;` correctly becomes `&lt;`).
pub fn html_unescape(s: &str) -> String {
    const ENTITIES: [(&str, char); 5] =
        [("&amp;", '&'), ("&lt;", '<'), ("&gt;", '>'), ("&quot;", '"'), ("&#39;", '\'')];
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

/// A message read back from a history file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredMessage {
    pub id: Uuid,
    pub from: UserId,
    /// Display name that was shown when the message was saved.
    pub sender: String,
    pub time: DateTime<Local>,
    pub text: String,
    pub outgoing: bool,
    /// Set for a file line (`text` is then the file name).
    pub file: Option<StoredFile>,
}

/// A file as saved in the history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredFile {
    pub name: String,
    pub size: u64,
    /// The picture of the file (WebP bytes, see `history_image`), if it had one.
    pub picture: Option<Vec<u8>>,
}

/// A file line to save: a transfer that finished.
#[derive(Clone, Debug)]
pub struct FileEntry {
    pub id: Uuid,
    pub from: UserId,
    pub time: DateTime<Local>,
    pub name: String,
    pub size: u64,
    /// WebP bytes made by `history_image::from_picture`; `None` for a file without a picture.
    pub picture: Option<Vec<u8>>,
    /// The state shown on the card, as it was when saved (`Sent`, `Saved to <path>`), plain text.
    pub status: String,
}

impl StoredMessage {
    pub fn into_message(self, chat: ChatId) -> Message {
        Message { id: self.id, chat, from: self.from, text: self.text, time: self.time }
    }
}

/// Value of `name="..."` inside an opening tag.
fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let key = format!(" {name}=\"");
    let start = tag.find(&key)? + key.len();
    let end = tag[start..].find('"')?;
    Some(&tag[start..start + end])
}

/// Parse one message line; `None` for anything that is not one of ours.
fn parse_line(line: &str) -> Option<StoredMessage> {
    let line = line.trim_end();
    let tag_end = line.find('>')?;
    let tag = &line[..tag_end];
    let outgoing = if tag.starts_with("<div class=\"msg out") {
        true
    } else if tag.starts_with("<div class=\"msg in") {
        false
    } else {
        return None;
    };
    let id = attr(tag, "data-id")?.parse().ok()?;
    let from = UserId(html_unescape(attr(tag, "data-from")?));
    let sender = html_unescape(attr(tag, "data-name")?);
    let time = DateTime::parse_from_rfc3339(attr(tag, "data-time")?).ok()?.with_timezone(&Local);

    let body = &line[tag_end + 1..];
    const TEXT: &str = "<span class=\"text\">";
    let text_start = body.find(TEXT)? + TEXT.len();
    let rest = body.get(text_start..)?;
    let is_file = attr(tag, "data-file").is_some();
    // a file line holds the card after the name (`card::card_close`); the name has no `</span>` (escaped)
    let text_html = if is_file { rest.split("</span>").next()? } else { rest.strip_suffix("</span></div></div>")? };
    let file = attr(tag, "data-file").map(|name| {
        const PIC: &str = "<img class=\"pic\" src=\"";
        let picture = body[..text_start].find(PIC).and_then(|i| {
            let uri = &body[i + PIC.len()..text_start];
            crate::history_image::from_data_uri(&uri[..uri.find('"')?])
        });
        StoredFile { name: html_unescape(name), size: attr(tag, "data-size").and_then(|n| n.parse().ok()).unwrap_or(0), picture }
    });

    Some(StoredMessage { id, from, sender, time, text: text_from_html(text_html), outgoing, file })
}

/// Layout key of a message: who and under which name (a renamed sender starts a new header).
fn sender_key(from: &str, name: &str) -> String {
    format!("{from}\u{1}{name}")
}

/// Start of an event line (join, leave, call started/ended, ...): a compact centered note.
const SYS_OPEN: &str = "<div class=\"sys\"";

/// The sender/day of the last message or event line in `tail` (the end of the file before the footer).
fn last_slot(tail: &str) -> Option<Slot> {
    let line = tail.lines().rev().find(|l| l.starts_with("<div class=\"msg ") || l.starts_with(SYS_OPEN))?;
    let tag = &line[..line.find('>')?];
    if line.starts_with(SYS_OPEN) {
        let time = DateTime::parse_from_rfc3339(attr(tag, "data-time")?).ok()?.with_timezone(&Local);
        return Some(Slot { sender: String::new(), day: time.date_naive(), system: true });
    }
    let from = html_unescape(attr(tag, "data-from")?);
    let name = html_unescape(attr(tag, "data-name")?);
    let time = DateTime::parse_from_rfc3339(attr(tag, "data-time")?).ok()?.with_timezone(&Local);
    Some(Slot { sender: sender_key(&from, &name), day: time.date_naive(), system: false })
}

fn header(title: &str) -> String {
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
fn text_to_html(text: &str) -> String {
    split_rules(text)
        .into_iter()
        .map(|part| match part {
            Part::Text(s) => html_escape(&s).replace('\n', "<br>"),
            Part::Rule => RULE_HTML.to_string(),
        })
        .collect()
}

/// Inverse of `text_to_html`; every rule comes back as a `--` line.
fn text_from_html(html: &str) -> String {
    let mut out = String::new();
    for (k, piece) in html.split(RULE_HTML).enumerate() {
        if k > 0 {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str("--");
        }
        if !piece.is_empty() {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&html_unescape(&piece.replace("<br>", "\n")));
        }
    }
    out
}

/// The lines to append for `msg`, given the last message of the file (if any): a date rule when
/// the day changes, then the message with a header unless it stacks under the previous one.
fn message_html(msg: &Message, sender: &str, outgoing: bool, prev: Option<&Slot>) -> String {
    let e = Entry { id: msg.id, from: &msg.from, time: msg.time, text_html: text_to_html(&msg.text.replace('\r', "")), attrs: String::new(), pic: String::new(), after: String::new() };
    entry_html(&e, sender, outgoing, prev)
}

/// A file line: stacks like a message; the name is its text, the picture comes before it.
fn file_html(f: &FileEntry, sender: &str, outgoing: bool, prev: Option<&Slot>) -> String {
    let e = Entry {
        id: f.id,
        from: &f.from,
        time: f.time,
        text_html: html_escape(&f.name),
        attrs: format!(" data-file=\"{}\" data-size=\"{}\"", html_escape(&f.name), f.size),
        pic: card::card_open(&f.picture.as_deref().map(|p| format!("<img class=\"pic\" src=\"{}\" alt=\"\">", crate::history_image::data_uri(p))).unwrap_or_default()),
        after: card::card_close(f.size, &html_escape(&f.status), outgoing && f.status == "Sent"),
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
    let mut slots: Vec<Slot> = prev.cloned().into_iter().collect();
    let before = layout_rows(&slots).len();
    slots.push(this);
    let mut out = String::new();
    for row in layout_rows(&slots).into_iter().skip(before) {
        match row {
            Row::DayRule(day) => out.push_str(&format!("<div class=\"day\" data-day=\"{day}\"><span>{}</span></div>\n", day_label(day))),
            Row::Message { header, .. } => out.push_str(&entry_line(e, sender, outgoing, header)),
            Row::System { .. } => {}
        }
    }
    out
}

/// An event line: the day rule when the day changes, then the centered note (it breaks a stack of messages).
fn event_html(time: DateTime<Local>, text: &str, prev: Option<&Slot>) -> String {
    let this = Slot { sender: String::new(), day: time.date_naive(), system: true };
    let mut slots: Vec<Slot> = prev.cloned().into_iter().collect();
    let before = layout_rows(&slots).len();
    slots.push(this);
    let mut out = String::new();
    for row in layout_rows(&slots).into_iter().skip(before) {
        match row {
            Row::DayRule(day) => out.push_str(&format!("<div class=\"day\" data-day=\"{day}\"><span>{}</span></div>\n", day_label(day))),
            Row::System { .. } => out.push_str(&format!("{SYS_OPEN} data-time=\"{}\"><span class=\"time\">{}</span>{}</div>\n", time.to_rfc3339(), time.format("%H:%M"), html_escape(&text.replace(['\r', '\n'], " ")))),
            Row::Message { .. } => {}
        }
    }
    out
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
fn header_stems(lines: &str) -> Vec<(String, UserId, String)> {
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

/// The style line of a sender without a picture: the first letter of the name on the sender's colour,
/// like the default avatar in the chat (`letter_avatar`). It starts like `avatar_rule`, so a picture
/// that arrives later replaces it (`sender::rewrite_sender`).
fn letter_rule(stem: &str, from: &UserId, name: &str) -> String {
    let (r, g, b) = crate::letter_avatar::tint_rgb(&from.0);
    let letter = crate::letter_avatar::initial_for(name).replace('\\', "\\\\").replace('"', "\\\"");
    format!(
        "<style>.av-{stem}{{background-color:#{r:02x}{g:02x}{b:02x};display:flex;align-items:center;justify-content:center;color:#fff;font-weight:700;font-size:18px}}.av-{stem}::after{{content:\"{letter}\"}}</style>\n"
    )
}

/// The style line that embeds an avatar for class `av-<stem>`: re-encoded like every history picture
/// (`history_image`, 1% quality, small); bytes that cannot be decoded are embedded as they are.
fn avatar_rule(stem: &str, bytes: &[u8]) -> String {
    let uri = match crate::history_image::from_picture(bytes) {
        Some(small) => crate::history_image::data_uri(&small),
        None => {
            let mime = if bytes.starts_with(b"RIFF") { "webp" } else { "png" };
            crate::history_image::data_uri(bytes).replacen("image/webp", &format!("image/{mime}"), 1)
        }
    };
    format!("<style>.av-{stem}{{background-image:url({uri})}}</style>\n")
}

/// How many days the chat shows when it is opened: today and yesterday, so a talk over midnight stays
/// together. Older day files are left alone (10.8.3 moves them into the yearly archive).
pub const SHOWN_DAYS: u64 = 2;

/// The ID part of a chat's file names, and whether it is a group chat (`Grp<N>` in the name).
fn chat_key(chat: &ChatId) -> (String, bool) {
    match chat {
        ChatId::Direct(id) => (direct_id(&id.0), false),
        ChatId::GroupChat(g) => (group_id(g), true),
    }
}

/// The name part of a chat's file names, as far as this run knows it.
#[derive(Clone, Debug, Default)]
struct Label {
    /// The peer's name; for a group chat the name of its host.
    name: Option<String>,
    /// Group chat number.
    number: Option<u32>,
}

/// Host name in the file name of a group chat whose host is not known (yet).
const UNKNOWN_HOST: &str = "Group";

/// Cheap to clone; all clones serialize their writes.
#[derive(Clone)]
pub struct History {
    dir: PathBuf,
    lock: Arc<Mutex<()>>,
    /// What the name part of a chat's new day files says (this run only). Files already on disk are found by
    /// their ID, so this only decides how a new day file is called.
    labels: Arc<Mutex<HashMap<ChatId, Label>>>,
}

impl History {
    pub fn new(dir: PathBuf) -> Self {
        History { dir, lock: Arc::new(Mutex::new(())), labels: Arc::default() }
    }

    /// Tell the history the automatic name of group chat `group` (`Amy's Group Chat 3`); its number is the
    /// `Grp<N>` of the file name.
    pub fn set_group_name(&self, group: Uuid, name: &str) {
        let mut labels = self.labels.lock().unwrap();
        let label = labels.entry(ChatId::GroupChat(group)).or_default();
        if let Some(n) = group_number(name) {
            label.number = Some(n);
        }
    }

    /// Tell the history who hosts group chat `group`; the host's name is the name part of its file names.
    /// Without it the files say `Group`.
    pub fn set_group_host(&self, group: Uuid, host_name: &str) {
        self.labels.lock().unwrap().entry(ChatId::GroupChat(group)).or_default().name = Some(host_name.to_string());
    }

    /// A direct chat's new day files carry the peer's current name (`title`).
    fn note_title(&self, chat: &ChatId, title: &str) {
        if matches!(chat, ChatId::Direct(_)) {
            self.labels.lock().unwrap().entry(chat.clone()).or_default().name = Some(title.to_string());
        }
    }

    /// The highest group chat number of the group chat files hosted by `host_name` on `day` (0 when none).
    pub fn max_group_number(&self, host_name: &str, day: NaiveDate) -> u32 {
        let host = safe_name(host_name);
        fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| parse_chat_file(&e.file_name().into_string().ok()?))
            .filter(|f| f.date == day && f.name == host)
            .filter_map(|f| f.group)
            .max()
            .unwrap_or(0)
    }

    /// The name a new day file of `chat` gets. A group chat whose number is not known (its name has none) takes
    /// the next free number of its host for `day`, and keeps it.
    fn new_file_name(&self, chat: &ChatId, day: NaiveDate) -> String {
        let (id, _) = chat_key(chat);
        let mut labels = self.labels.lock().unwrap();
        let label = labels.entry(chat.clone()).or_default();
        match chat {
            ChatId::Direct(_) => chat_file(label.name.as_deref().unwrap_or(&id), day, &id),
            ChatId::GroupChat(_) => {
                let host = label.name.clone().unwrap_or_else(|| UNKNOWN_HOST.to_string());
                let number = *label.number.get_or_insert_with(|| self.max_group_number(&host, day) + 1);
                group_chat_file(&host, number, day, &id)
            }
        }
    }

    /// `<config dir>/history`
    pub fn default_dir() -> Result<PathBuf> {
        Ok(Identity::default_dir()?.join("history"))
    }

    pub fn dir(&self) -> &PathBuf {
        &self.dir
    }

    /// The file of `chat` for `day`: the one that exists (found by the chat's ID, whatever name it has), else the
    /// file a new one would get, e.g. `Amy_2026-11-10_4CCC6AF6B59A.html`.
    pub fn path_for_day(&self, chat: &ChatId, day: NaiveDate) -> PathBuf {
        match self.day_files(chat).into_iter().find(|(d, _)| *d == day) {
            Some((_, path)) => path,
            None => self.dir.join(self.new_file_name(chat, day)),
        }
    }

    /// Today's file of `chat`.
    pub fn path_for(&self, chat: &ChatId) -> PathBuf {
        self.path_for_day(chat, Local::now().date_naive())
    }

    /// The day files of `chat` that exist, oldest first, found by the ID in their names.
    fn day_files(&self, chat: &ChatId) -> Vec<(NaiveDate, PathBuf)> {
        let (id, group) = chat_key(chat);
        let mut days: Vec<(NaiveDate, PathBuf)> = fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let file = parse_chat_file(&e.file_name().into_string().ok()?)?;
                (file.id == id && file.group.is_some() == group).then(|| (file.date, e.path()))
            })
            .collect();
        days.sort();
        days
    }

    /// Read a chat's saved messages of today and yesterday, oldest first (older days are not shown, see
    /// `SHOWN_DAYS`). No file = empty; lines that are not valid messages (hand edits, corruption) are
    /// skipped. `limit` keeps only the newest N.
    pub fn load(&self, chat: &ChatId, limit: Option<usize>) -> Result<Vec<StoredMessage>> {
        self.load_from(chat, limit, Local::now().date_naive())
    }

    /// `load` as seen on day `today`.
    pub fn load_from(&self, chat: &ChatId, limit: Option<usize>, today: NaiveDate) -> Result<Vec<StoredMessage>> {
        let _guard = self.lock.lock().unwrap();
        let mut msgs: Vec<StoredMessage> = Vec::new();
        let first = today - chrono::Days::new(SHOWN_DAYS - 1);
        for (_, path) in self.day_files(chat).into_iter().filter(|(d, _)| *d >= first) {
            match fs::read_to_string(&path) {
                Ok(html) => msgs.extend(html.lines().filter_map(parse_line)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        if let Some(n) = limit {
            if msgs.len() > n {
                msgs.drain(..msgs.len() - n);
            }
        }
        Ok(msgs)
    }

    /// Append one message to the chat's file of the message's day (created with `title` as heading if new).
    /// `sender` is the display name to show; `outgoing` marks our own messages.
    pub fn append(&self, chat: &ChatId, title: &str, msg: &Message, sender: &str, outgoing: bool) -> Result<()> {
        self.note_title(chat, title);
        self.append_with(chat, title, msg.time.date_naive(), |prev| message_html(msg, sender, outgoing, prev))
    }

    /// Append the line of a finished file transfer to the chat's file of the day it finished.
    pub fn append_file(&self, chat: &ChatId, title: &str, file: &FileEntry, sender: &str, outgoing: bool) -> Result<()> {
        self.note_title(chat, title);
        self.append_with(chat, title, file.time.date_naive(), |prev| file_html(file, sender, outgoing, prev))
    }

    /// Append an event of the chat log (a call event, somebody joined, a nudge) as a centered line.
    pub fn append_event(&self, chat: &ChatId, title: &str, time: DateTime<Local>, text: &str) -> Result<()> {
        self.note_title(chat, title);
        self.append_with(chat, title, time.date_naive(), |prev| event_html(time, text, prev))
    }

    /// `<style>` lines for the avatars that `lines` uses and the file does not hold yet (one per sender).
    /// `f` is the open page; its position is left at the end.
    fn avatar_rules(&self, lines: &str, f: &mut fs::File) -> Result<String> {
        let stems = header_stems(lines);
        if stems.is_empty() {
            return Ok(String::new());
        }
        let avatars = self.dir.parent().map(|p| p.join(crate::dirs::AVATARS));
        let mut page = String::new();
        f.seek(SeekFrom::Start(0))?;
        let mut raw = Vec::new();
        f.read_to_end(&mut raw)?;
        page.push_str(&String::from_utf8_lossy(&raw));
        let mut out = String::new();
        for (stem, from, name) in stems {
            if page.contains(&format!(".av-{stem}{{")) {
                continue;
            }
            match avatars.as_ref().and_then(|a| avatar_cache::load_cached_avatar(a, &from)) {
                Some(bytes) => out.push_str(&avatar_rule(&stem, &bytes)),
                None => out.push_str(&letter_rule(&stem, &from, &name)),
            }
        }
        f.seek(SeekFrom::End(0))?;
        Ok(out)
    }

    /// Append what `make` writes (given the last line of the file, for stacking) to the file of `day`.
    fn append_with(&self, chat: &ChatId, title: &str, day: NaiveDate, make: impl FnOnce(Option<&Slot>) -> String) -> Result<()> {
        let _guard = self.lock.lock().unwrap();
        fs::create_dir_all(&self.dir)?;
        let mut f = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(self.path_for_day(chat, day))?;
        let len = f.metadata()?.len();
        let mut prev = None;
        let mut head = String::new();
        if len == 0 {
            head = header(title);
        } else {
            let flen = FOOTER.len() as u64;
            let mut at_footer = false;
            if len >= flen {
                f.seek(SeekFrom::Start(len - flen))?;
                let mut tail = vec![0u8; FOOTER.len()];
                f.read_exact(&mut tail)?;
                at_footer = tail == FOOTER.as_bytes();
            }
            // damaged/edited file (no footer): just keep appending at the end
            let end = if at_footer { len - flen } else { len };
            // the last message line decides stacking / day rule (it is within the last 8 KB unless huge)
            let from = end.saturating_sub(8192);
            f.seek(SeekFrom::Start(from))?;
            let mut buf = vec![0u8; (end - from) as usize];
            f.read_exact(&mut buf)?;
            prev = last_slot(&String::from_utf8_lossy(&buf));
            if at_footer {
                f.set_len(end)?;
            }
            f.seek(SeekFrom::Start(end))?;
        }
        let lines = make(prev.as_ref());
        let rules = self.avatar_rules(&lines, &mut f)?;
        // one write, so a failure cannot leave an avatar rule without its line or a page without footer
        f.write_all(format!("{head}{rules}{lines}{FOOTER}").as_bytes())?;
        f.flush()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::UserId;
    use chrono::TimeZone;
    use uuid::Uuid;

    fn hist() -> History {
        History::new(std::env::temp_dir().join(format!("lancer-hist-{}", Uuid::new_v4())))
    }

    fn msg(chat: &ChatId, from: &str, text: &str) -> Message {
        Message::new(Uuid::new_v4(), chat.clone(), UserId(from.into()), text.into())
    }

    fn dm() -> ChatId {
        ChatId::Direct(UserId("AA:BB:CC:DD:EE:FF@bob".into()))
    }

    fn read(h: &History, chat: &ChatId) -> String {
        fs::read_to_string(h.path_for(chat)).unwrap()
    }

    fn oct(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 10, day).unwrap()
    }

    fn read_day(h: &History, chat: &ChatId, day: u32) -> String {
        fs::read_to_string(h.path_for_day(chat, oct(day))).unwrap()
    }

    #[test]
    fn creates_valid_standalone_file_and_appends() {
        let h = hist();
        let chat = dm();
        for i in 0..3 {
            h.append(&chat, "Bob", &msg(&chat, "AA:BB:CC:DD:EE:FF@bob", &format!("m{i}")), "Bob", false).unwrap();
            let html = read(&h, &chat);
            assert!(html.starts_with("<!DOCTYPE html>"));
            assert!(html.ends_with(FOOTER), "footer after append {i}");
            assert_eq!(html.matches("</html>").count(), 1);
            assert_eq!(html.matches("<head>").count(), 1);
            assert_eq!(html.matches("class=\"msg ").count(), i + 1);
        }
        let html = read(&h, &chat);
        let (p0, p1, p2) = (html.find(">m0<").unwrap(), html.find(">m1<").unwrap(), html.find(">m2<").unwrap());
        assert!(p0 < p1 && p1 < p2, "order preserved");
        fs::remove_dir_all(h.dir()).ok();
    }

    #[test]
    fn hostile_text_is_escaped() {
        let h = hist();
        let chat = dm();
        let evil = "<script>alert(\"x\")</script> & 'q' <img src=x onerror=1>";
        h.append(&chat, "<b>Title</b>", &msg(&chat, "x\"><script>@y", evil), "<i>Eve</i>", false).unwrap();
        let html = read(&h, &chat);
        assert!(!html.contains("<script>"));
        assert!(!html.contains("<img src=x"));
        assert!(!html.contains("<b>Title"));
        assert!(!html.contains("<i>Eve"));
        assert!(html.contains("&lt;script&gt;alert(&quot;x&quot;)&lt;/script&gt; &amp; &#39;q&#39;"));
        fs::remove_dir_all(h.dir()).ok();
    }

    #[test]
    fn multiline_stays_on_one_line_and_unicode_survives() {
        let h = hist();
        let chat = dm();
        h.append(&chat, "Bob", &msg(&chat, "b@x", "line1\r\nline2\nline3 👋 ünï"), "Bob", true).unwrap();
        let html = read(&h, &chat);
        assert!(html.contains("line1<br>line2<br>line3 👋 ünï"));
        let line = html.lines().find(|l| l.contains("class=\"msg out")).unwrap();
        assert!(line.ends_with("</div>"));
        fs::remove_dir_all(h.dir()).ok();
    }

    #[test]
    fn file_names_are_safe_and_distinct() {
        let h = hist();
        let a = h.path_for(&ChatId::Direct(UserId("AA:BB:CC@bob".into())));
        let b = h.path_for(&ChatId::Direct(UserId("AA:BB:DD@bob".into())));
        assert_ne!(a, b, "different ids, different files");
        let name = a.file_name().unwrap().to_str().unwrap();
        assert!(name.ends_with(".html"));
        assert!(!name.contains([':', '@', '/', '\\']));
        let g = Uuid::new_v4();
        assert!(h.path_for(&ChatId::GroupChat(g)).to_str().unwrap().contains(&group_id(&g)));
    }

    #[test]
    fn missing_footer_is_tolerated() {
        let h = hist();
        let chat = dm();
        h.append(&chat, "Bob", &msg(&chat, "b@x", "first"), "Bob", false).unwrap();
        // simulate a crash / manual edit that cut the footer
        let path = h.path_for(&chat);
        let html = fs::read_to_string(&path).unwrap();
        fs::write(&path, html.strip_suffix(FOOTER).unwrap()).unwrap();
        h.append(&chat, "Bob", &msg(&chat, "b@x", "second"), "Bob", false).unwrap();
        let html = read(&h, &chat);
        assert!(html.ends_with(FOOTER));
        assert!(html.contains(">first<") && html.contains(">second<"));
        fs::remove_dir_all(h.dir()).ok();
    }

    #[test]
    fn concurrent_appends_are_all_kept() {
        let h = hist();
        let chat = dm();
        let threads: Vec<_> = (0..8)
            .map(|t| {
                let (h, chat) = (h.clone(), chat.clone());
                std::thread::spawn(move || {
                    for i in 0..25 {
                        h.append(&chat, "Bob", &msg(&chat, "b@x", &format!("t{t}-{i}")), "Bob", false).unwrap();
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let html = read(&h, &chat);
        assert_eq!(html.matches("class=\"msg ").count(), 200);
        assert!(html.ends_with(FOOTER));
        fs::remove_dir_all(h.dir()).ok();
    }

    #[test]
    fn load_round_trips_everything() {
        let h = hist();
        let chat = dm();
        let texts = [
            "plain",
            "multi\nline\r\nwith crlf",
            "literal <br> and &lt; and &amp;lt; and \"quotes\" 'single'",
            "</span></div> <div class=\"msg out\" data-id=\"x\">",
            "emoji 👋🏽 ünï 日本語",
            "",
            "  spaces  ",
        ];
        let mut sent = Vec::new();
        for (i, t) in texts.iter().enumerate() {
            let m = msg(&chat, "AA:BB:CC:DD:EE:FF@bob", t);
            let out = i % 2 == 0;
            h.append(&chat, "Bob", &m, if out { "Me <3" } else { "Bob & co" }, out).unwrap();
            sent.push((m, out));
        }
        let loaded = h.load(&chat, None).unwrap();
        assert_eq!(loaded.len(), texts.len());
        for ((m, out), l) in sent.iter().zip(&loaded) {
            let expect_text = m.text.replace('\r', "");
            assert_eq!(l.id, m.id);
            assert_eq!(l.from, m.from);
            assert_eq!(l.time, m.time);
            assert_eq!(l.text, expect_text);
            assert_eq!(l.outgoing, *out);
            assert_eq!(l.sender, if *out { "Me <3" } else { "Bob & co" });
            assert_eq!(l.clone().into_message(chat.clone()).text, expect_text);
        }
        fs::remove_dir_all(h.dir()).ok();
    }

    #[test]
    fn rule_lines_become_hr_and_come_back_as_dashes() {
        let h = hist();
        let chat = dm();
        for t in ["a\n--\nb", "==\nb", "a\n___", "x\n--\n==\ny"] {
            h.append(&chat, "Bob", &msg(&chat, "b@x", t), "Bob", false).unwrap();
        }
        let html = read(&h, &chat);
        assert_eq!(html.matches("<hr class=\"rule\">").count(), 5);
        assert!(html.contains("a<hr class=\"rule\">b"));
        let texts: Vec<_> = h.load(&chat, None).unwrap().into_iter().map(|m| m.text).collect();
        assert_eq!(texts, ["a\n--\nb", "--\nb", "a\n--", "x\n--\n--\ny"]);
        fs::remove_dir_all(h.dir()).ok();
    }

    fn at(mut m: Message, day: u32, hour: u32, min: u32) -> Message {
        m.time = Local.with_ymd_and_hms(2026, 10, day, hour, min, 0).unwrap();
        m
    }

    #[test]
    fn direct_chat_file_is_named_after_the_peer_the_date_and_the_id() {
        let h = hist();
        let chat = ChatId::Direct(UserId("4C:CC:6A:F6:B5:9A@Kiosk".into()));
        // the peer's name is not known yet: the name part is the ID
        let today = Local::now().date_naive().format("%Y-%m-%d").to_string();
        let p = h.path_for(&chat);
        assert_eq!(p.file_name().unwrap().to_str().unwrap(), format!("4CCC6AF6B59A_{today}_4CCC6AF6B59A.html"));
        assert_eq!(p.parent().unwrap(), h.dir());
        h.append(&chat, "Kiosk", &at(msg(&chat, "4C:CC:6A:F6:B5:9A@Kiosk", "hi"), 7, 9, 0), "Kiosk", false).unwrap();
        assert_eq!(h.path_for_day(&chat, oct(7)).file_name().unwrap(), "Kiosk_2026-10-07_4CCC6AF6B59A.html");
        assert_eq!(h.path_for_day(&chat, oct(8)).file_name().unwrap(), "Kiosk_2026-10-08_4CCC6AF6B59A.html", "the next day uses the name too");
    }

    #[test]
    fn same_sender_stacks_and_a_new_day_adds_a_rule() {
        let h = hist();
        let chat = dm();
        let bob = "AA:BB:CC:DD:EE:FF@bob";
        h.append(&chat, "Bob", &at(msg(&chat, bob, "one"), 25, 18, 2), "Bob", false).unwrap();
        h.append(&chat, "Bob", &at(msg(&chat, bob, "two"), 25, 18, 3), "Bob", false).unwrap();
        h.append(&chat, "Me", &at(msg(&chat, "me@x", "three"), 25, 18, 4), "Me", true).unwrap();
        h.append(&chat, "Me", &at(msg(&chat, "me@x", "four"), 26, 9, 0), "Me", true).unwrap();
        let (day25, day26) = (read_day(&h, &chat, 25), read_day(&h, &chat, 26));
        let html = format!("{day25}{day26}");
        let line = |text: &str| html.lines().find(|l| l.contains(&format!(">{text}</span>"))).unwrap().to_string();

        let one = line("one");
        assert!(one.contains("msg in first") && one.contains("class=\"av av-") && one.contains("class=\"who\""));
        let two = line("two");
        assert!(!two.contains("first") && two.contains("class=\"pad\"") && !two.contains("class=\"who\""));
        assert!(line("three").contains("msg out first"), "sender changed");
        assert!(line("four").contains("msg out first"), "new day repeats the header");

        // one file per day, each starting with its own date rule
        assert_eq!(day25.matches("class=\"day\"").count(), 1);
        assert_eq!(day26.matches("class=\"day\"").count(), 1);
        assert!(day25.contains("25 Oct 2026") && day25.contains(">three<") && !day25.contains(">four<"));
        assert!(day26.contains("26 Oct 2026") && day26.contains(">four<") && !day26.contains(">one<"));
        assert!(day25.ends_with(FOOTER) && day26.ends_with(FOOTER));

        let loaded = h.load_from(&chat, None, oct(26)).unwrap();
        let names: Vec<_> = loaded.iter().map(|m| m.sender.as_str()).collect();
        assert_eq!(names, ["Bob", "Bob", "Me", "Me"], "stacked lines keep their sender name");
        fs::remove_dir_all(h.dir()).ok();
    }

    #[test]
    fn a_renamed_sender_gets_a_new_header() {
        let h = hist();
        let chat = dm();
        h.append(&chat, "Bob", &at(msg(&chat, "b@x", "old"), 25, 10, 0), "Bob", false).unwrap();
        h.append(&chat, "Robert", &at(msg(&chat, "b@x", "new"), 25, 10, 1), "Robert", false).unwrap();
        let html = read_day(&h, &chat, 25);
        let new = html.lines().find(|l| l.contains(">new</span>")).unwrap();
        assert!(new.contains("msg in first") && new.contains("Robert"));
        fs::remove_dir_all(h.dir()).ok();
    }

    #[test]
    fn load_missing_file_is_empty_and_limit_keeps_newest() {
        let h = hist();
        let chat = dm();
        assert!(h.load(&chat, None).unwrap().is_empty());
        for i in 0..10 {
            h.append(&chat, "Bob", &msg(&chat, "b@x", &format!("m{i}")), "Bob", false).unwrap();
        }
        let last3: Vec<_> = h.load(&chat, Some(3)).unwrap().into_iter().map(|m| m.text).collect();
        assert_eq!(last3, ["m7", "m8", "m9"]);
        assert_eq!(h.load(&chat, Some(100)).unwrap().len(), 10);
        fs::remove_dir_all(h.dir()).ok();
    }

    #[test]
    fn load_skips_garbage_lines() {
        let h = hist();
        let chat = dm();
        h.append(&chat, "Bob", &msg(&chat, "b@x", "good1"), "Bob", false).unwrap();
        let path = h.path_for(&chat);
        let html = fs::read_to_string(&path).unwrap();
        let broken = format!(
            "{}this line is hand-written junk\n<div class=\"msg in\" data-id=\"not-a-uuid\">oops</div>\n<div class=\"msg in\" data-id=\"{}\" data-from=\"b@x\" data-time=\"yesterday\"></div>\n{}",
            html.strip_suffix(FOOTER).unwrap(),
            Uuid::new_v4(),
            FOOTER
        );
        fs::write(&path, broken).unwrap();
        h.append(&chat, "Bob", &msg(&chat, "b@x", "good2"), "Bob", false).unwrap();
        let texts: Vec<_> = h.load(&chat, None).unwrap().into_iter().map(|m| m.text).collect();
        assert_eq!(texts, ["good1", "good2"]);
        fs::remove_dir_all(h.dir()).ok();
    }

    #[test]
    fn unescape_is_inverse_of_escape() {
        for s in ["a&b", "&amp;", "&lt;script&gt;", "<>\"'&", "&", "&unknown;", "ünï&amp"] {
            assert_eq!(html_unescape(&html_escape(s)), s);
        }
    }

    #[test]
    fn load_shows_only_today_and_yesterday() {
        let h = hist();
        let chat = dm();
        let bob = "AA:BB:CC:DD:EE:FF@bob";
        // written out of order, and one other chat in the same folder
        h.append(&chat, "Bob", &at(msg(&chat, bob, "day26"), 26, 9, 0), "Bob", false).unwrap();
        h.append(&chat, "Bob", &at(msg(&chat, bob, "day25"), 25, 9, 0), "Bob", false).unwrap();
        h.append(&chat, "Bob", &at(msg(&chat, bob, "day24"), 24, 9, 0), "Bob", false).unwrap();
        let other = ChatId::Direct(UserId("11:22:33:44:55:66@amy".into()));
        h.append(&other, "Amy", &at(msg(&other, "x@y", "not mine"), 25, 9, 0), "Amy", false).unwrap();
        // a file from before there was one file per day is never read
        let old = h.dir().join("AABBCCDDEEFF_bob.html");
        fs::write(&old, format!("{}{}{FOOTER}", header("Bob"), message_html(&at(msg(&chat, bob, "legacy"), 26, 9, 0), "Bob", false, None))).unwrap();
        let texts = |today| h.load_from(&chat, None, oct(today)).unwrap().into_iter().map(|m| m.text).collect::<Vec<_>>();
        assert_eq!(texts(26), ["day25", "day26"], "a talk over midnight stays together");
        assert_eq!(texts(27), ["day26"]);
        assert!(texts(28).is_empty(), "an empty chat is fine");
        assert_eq!(texts(24), ["day24", "day25", "day26"], "days after `today` are not hidden");
        assert_eq!(h.load_from(&chat, Some(1), oct(26)).unwrap().len(), 1);
        fs::remove_dir_all(h.dir()).ok();
    }

    #[test]
    fn file_lines_round_trip_with_and_without_a_picture() {
        let h = hist();
        let chat = dm();
        let bob = UserId("AA:BB:CC:DD:EE:FF@bob".into());
        let webp = crate::history_image::from_picture(&{
            let img = image::DynamicImage::ImageRgb8(image::ImageBuffer::from_pixel(30, 20, image::Rgb([200, 30, 30])));
            let mut out = Vec::new();
            img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
            out
        })
        .unwrap();
        h.append(&chat, "Bob", &msg(&chat, &bob.0, "before"), "Bob", false).unwrap();
        let entry = |name: &str, size, picture| FileEntry { id: Uuid::new_v4(), from: bob.clone(), time: Local::now(), name: name.into(), size, picture, status: "Sent".into() };
        let with = entry("holiday <1>.png", 123_456, Some(webp.clone()));
        let without = entry("data \"x\" & y.zip", 7, None);
        h.append_file(&chat, "Bob", &with, "Bob", false).unwrap();
        h.append_file(&chat, "Bob", &without, "Me", true).unwrap();
        h.append(&chat, "Bob", &msg(&chat, &bob.0, "after"), "Bob", false).unwrap();

        let loaded = h.load(&chat, None).unwrap();
        assert_eq!(loaded.len(), 4);
        assert_eq!(loaded[0].file, None);
        assert_eq!(loaded[1].file, Some(StoredFile { name: "holiday <1>.png".into(), size: 123_456, picture: Some(webp) }));
        assert_eq!((loaded[1].id, loaded[1].text.as_str(), loaded[1].outgoing), (with.id, "holiday <1>.png", false));
        assert_eq!(loaded[2].file, Some(StoredFile { name: "data \"x\" & y.zip".into(), size: 7, picture: None }));
        assert!(loaded[2].outgoing && loaded[2].sender == "Me");
        assert_eq!((loaded[3].text.as_str(), loaded[3].file.clone()), ("after", None));
        let html = read(&h, &chat);
        assert!(html.ends_with(FOOTER));
        assert_eq!(html.matches("class=\"pic\"").count(), 1);
        assert!(!html.contains("holiday <1>"), "the name is escaped");
        fs::remove_dir_all(h.dir()).ok();
    }

    #[test]
    fn a_file_line_stacks_under_the_same_sender() {
        let h = hist();
        let chat = dm();
        let bob = UserId("AA:BB:CC:DD:EE:FF@bob".into());
        h.append(&chat, "Bob", &msg(&chat, &bob.0, "look"), "Bob", false).unwrap();
        let f = FileEntry { id: Uuid::new_v4(), from: bob, time: Local::now(), name: "a.txt".into(), size: 1, picture: None, status: "Received".into() };
        h.append_file(&chat, "Bob", &f, "Bob", false).unwrap();
        let html = read(&h, &chat);
        let line = html.lines().find(|l| l.contains("data-file=")).unwrap();
        assert!(line.contains("class=\"pad\"") && !line.contains("msg in first"));
        assert_eq!(html.matches("class=\"day\"").count(), 1);
        fs::remove_dir_all(h.dir()).ok();
    }
}

#[cfg(test)]
mod pic_style_tests {
    #[test]
    fn history_pictures_are_capped_at_100_px_in_any_direction() {
        assert!(super::STYLE.contains(".pic{display:block;max-width:100px;max-height:100px"));
        assert_eq!(crate::history_image::MAX_SIDE, 100);
    }
}
