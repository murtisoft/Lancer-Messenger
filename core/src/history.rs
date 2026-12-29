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
mod html;
mod lines;
mod rename;
mod sender;
mod ticks;
#[cfg(test)]
mod file_tests;
#[cfg(test)]
mod group_tests;
#[cfg(test)]
mod load_tests;
#[cfg(test)]
mod name_tests;
#[cfg(test)]
mod page_tests;

use std::{
    collections::{HashMap, HashSet},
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
    delivery::Ticks,
    file_names::{chat_file, direct_id, group_chat_file, group_id, group_number, parse_chat_file, safe_name},
    identity::{Identity, UserId},
    layout::Slot,
    model::{ChatId, Message},
};

pub use card::format_size;
pub use html::{html_escape, html_unescape};
use html::{avatar_rule, header, letter_rule, text_from_html};
use lines::{event_html, file_html, header_stems, message_html};

pub const FOOTER: &str = "</div>\n</body>\n</html>\n";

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
    /// The ticks saved with one of our lines (`None`: a received line).
    pub ticks: Option<Ticks>,
}

/// A file as saved in the history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredFile {
    pub name: String,
    pub size: u64,
    /// The picture of the file (WebP bytes, see `history_image`), if it had one.
    pub picture: Option<Vec<u8>>,
    /// The state shown on the card, plain text as it was saved (`Sent`, `Declined by them`, `Failed: ...`, `Saved to ...`).
    pub status: String,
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
    // a message line may end with its tick span (20.2.3), a file line holds the card: the text ends at the first `</span>`
    let text_html = if is_file { rest.split("</span>").next()? } else { rest.strip_suffix("</div></div>")?.split("</span>").next()? };
    let file = attr(tag, "data-file").map(|name| {
        const PIC: &str = "<img class=\"pic\" src=\"";
        let picture = body[..text_start].find(PIC).and_then(|i| {
            let uri = &body[i + PIC.len()..text_start];
            crate::history_image::from_data_uri(&uri[..uri.find('"')?])
        });
        StoredFile { name: html_unescape(name), size: attr(tag, "data-size").and_then(|n| n.parse().ok()).unwrap_or(0), picture, status: card::card_status(rest) }
    });

    Some(StoredMessage { id, from, sender, time, text: attr(tag, "data-text").map(html_unescape).unwrap_or_else(|| text_from_html(text_html)), outgoing, file, ticks: ticks::parse_ticks(line) })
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
    /// Avatar stems each page is known to hold, so it is not read again for every new header.
    avatars: Arc<Mutex<HashMap<PathBuf, HashSet<String>>>>,
}

impl History {
    pub fn new(dir: PathBuf) -> Self {
        History { dir, lock: Arc::new(Mutex::new(())), labels: Arc::default(), avatars: Arc::default() }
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
            // lossy: one damaged byte must not hide the whole chat
            match fs::read(&path) {
                Ok(raw) => msgs.extend(String::from_utf8_lossy(&raw).lines().filter_map(parse_line)),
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
    /// `ticks` are shown on the card: `Some` for a transfer of ours, `None` for a received one.
    pub fn append_file_ticks(&self, chat: &ChatId, title: &str, file: &FileEntry, sender: &str, outgoing: bool, ticks: Option<Ticks>) -> Result<()> {
        self.note_title(chat, title);
        self.append_with(chat, title, file.time.date_naive(), |prev| file_html(file, sender, outgoing, ticks, prev))
    }

    /// Append an event of the chat log (a call event, somebody joined, a nudge) as a centered line.
    pub fn append_event(&self, chat: &ChatId, title: &str, time: DateTime<Local>, text: &str) -> Result<()> {
        self.note_title(chat, title);
        self.append_with(chat, title, time.date_naive(), |prev| event_html(time, text, prev))
    }

    /// `<style>` lines for the avatars that `lines` uses and the file does not hold yet (one per sender).
    /// `f` is the open page at `path`; its position is left at the end.
    fn avatar_rules(&self, path: &std::path::Path, lines: &str, f: &mut fs::File) -> Result<String> {
        let mut cache = self.avatars.lock().unwrap();
        let known = cache.entry(path.to_path_buf()).or_default();
        let mut stems = header_stems(lines);
        stems.retain(|(stem, _, _)| !known.contains(stem));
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
            known.insert(stem.clone());
            if page.contains(&format!(".av-{stem}{{")) {
                continue;
            }
            let picture = avatars.as_ref().and_then(|a| avatar_cache::load_cached_avatar(a, &from)).and_then(|bytes| avatar_rule(&stem, &bytes));
            out.push_str(&picture.unwrap_or_else(|| letter_rule(&stem, &from, &name)));
        }
        f.seek(SeekFrom::End(0))?;
        Ok(out)
    }

    /// Append what `make` writes (given the last line of the file, for stacking) to the file of `day`.
    fn append_with(&self, chat: &ChatId, title: &str, day: NaiveDate, make: impl FnOnce(Option<&Slot>) -> String) -> Result<()> {
        let _guard = self.lock.lock().unwrap();
        fs::create_dir_all(&self.dir)?;
        let path = self.path_for_day(chat, day);
        let mut f = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&path)?;
        let len = f.metadata()?.len();
        let mut prev = None;
        let mut head = String::new();
        if len == 0 {
            // a new page, or one that was deleted: it holds no avatars
            self.avatars.lock().unwrap().remove(&path);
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
            // the last message line decides stacking / day rule; a long one needs a bigger window
            let mut window = 8192u64;
            loop {
                let from = end.saturating_sub(window);
                f.seek(SeekFrom::Start(from))?;
                let mut buf = vec![0u8; (end - from) as usize];
                f.read_exact(&mut buf)?;
                prev = last_slot(&String::from_utf8_lossy(&buf));
                if prev.is_some() || from == 0 {
                    break;
                }
                window = window.saturating_mul(2);
            }
            if at_footer {
                f.set_len(end)?;
            } else {
                // an interrupted write can leave half a line: start a new one
                let mut last = [0u8];
                f.seek(SeekFrom::Start(len - 1))?;
                f.read_exact(&mut last)?;
                if last != *b"\n" {
                    head.push('\n');
                }
            }
            f.seek(SeekFrom::Start(end))?;
        }
        let lines = make(prev.as_ref());
        let rules = self.avatar_rules(&path, &lines, &mut f)?;
        // one write, so a failure cannot leave an avatar rule without its line or a page without footer
        if let Err(e) = f.write_all(format!("{head}{rules}{lines}{FOOTER}").as_bytes()) {
            self.avatars.lock().unwrap().remove(&path);
            return Err(e.into());
        }
        f.flush()?;
        Ok(())
    }
}
