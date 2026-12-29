//! A sender changed their name or avatar: rewrite the lines of that sender in the day files the chat
//! still shows (today and yesterday, see `SHOWN_DAYS`). Archived days are never touched.

use std::fs;

use anyhow::Result;
use chrono::{Local, NaiveDate};

use super::{attr, avatar_cache, avatar_rule, html_escape, html_unescape, letter_rule, History, SHOWN_DAYS};
use crate::{
    file_names::{direct_id, parse_chat_file},
    identity::UserId,
};

impl History {
    /// Show `name` (and `avatar`, when given) on every saved line of `from` in the shown days, in all chats.
    /// In the chat with `from` the page title changes too. Returns how many files were rewritten.
    pub fn update_sender(&self, from: &UserId, name: &str, avatar: Option<&[u8]>) -> Result<usize> {
        self.update_sender_on(from, name, avatar, Local::now().date_naive())
    }

    pub fn update_sender_on(&self, from: &UserId, name: &str, avatar: Option<&[u8]>, today: NaiveDate) -> Result<usize> {
        let _guard = self.lock.lock().unwrap();
        let first = today - chrono::Days::new(SHOWN_DAYS - 1);
        let own_id = direct_id(&from.0);
        let mut changed = 0;
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            // nothing saved yet
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(e.into()),
        };
        for entry in entries.flatten() {
            let Ok(file) = entry.file_name().into_string() else { continue };
            let Some(parsed) = parse_chat_file(&file) else { continue };
            if parsed.date < first {
                continue;
            }
            let Ok(html) = fs::read_to_string(entry.path()) else { continue };
            let title = (parsed.group.is_none() && parsed.id == own_id).then_some(name);
            if let Some(new) = rewrite_sender(&html, from, name, avatar, title) {
                match crate::fsutil::atomic_write(&entry.path(), new.as_bytes()) {
                    Ok(()) => changed += 1,
                    // the other files can still be updated
                    Err(e) => crate::debuglog::warn(format!("updating {file} failed: {e:#}")),
                }
            }
        }
        Ok(changed)
    }
}

/// `html` with the lines of `from` showing `name` and `avatar`; `None` when nothing changes.
/// `title`: the new page title, for the chat with that sender.
pub fn rewrite_sender(html: &str, from: &UserId, name: &str, avatar: Option<&[u8]>, title: Option<&str>) -> Option<String> {
    let name_esc = html_escape(name);
    let stem = avatar_cache::file_stem(from);
    let (rule_start, class) = (format!("<style>.av-{stem}{{"), format!("class=\"av av-{stem}\""));
    let letter_start = format!("{rule_start}background-color");
    // an avatar that cannot be decoded changes nothing: the page keeps what it has
    let picture = avatar.and_then(|bytes| avatar_rule(&stem, bytes));
    let mut out: Vec<String> = Vec::new();
    let mut has_header = false;
    for line in html.split_inclusive('\n') {
        if picture.is_some() && line.starts_with(&rule_start) {
            continue; // replaced below
        }
        if picture.is_none() && line.starts_with(&letter_start) {
            out.push(letter_rule(&stem, from, name)); // the letter follows a rename
            continue;
        }
        out.push(if is_line_of(line, &from.0) { rename_line(line, &name_esc) } else { line.to_string() });
        has_header |= out.last().is_some_and(|l| l.starts_with("<div class=\"msg ") && is_line_of(l, &from.0) && l.contains(&class));
    }
    if let (Some(rule), true) = (picture, has_header) {
        let at = out.iter().position(|l| l.starts_with("<div class=\"msg ") && l.contains(&class))?;
        out.insert(at, rule);
    }
    let mut new = out.concat();
    if let Some(t) = title {
        new = retitle(&new, &html_escape(t));
    }
    (new != html).then_some(new)
}

fn is_line_of(line: &str, from: &str) -> bool {
    let Some(end) = line.find('>').filter(|_| line.starts_with("<div class=\"msg ")) else { return false };
    attr(&line[..end], "data-from").is_some_and(|f| html_unescape(f) == from)
}

fn rename_line(line: &str, name_esc: &str) -> String {
    let mut l = replace_between(line, "data-name=\"", "\"", name_esc);
    if l.contains("<span class=\"who\">") {
        l = replace_between(&l, "<span class=\"who\">", "</span>", name_esc);
    }
    l
}

pub(super) fn retitle(html: &str, title_esc: &str) -> String {
    let h = replace_between(html, "<title>", "</title>", title_esc);
    replace_between(&h, "<h1>", "</h1>", title_esc)
}

/// Replace the text between the first `open` and the next `close` after it.
fn replace_between(s: &str, open: &str, close: &str, with: &str) -> String {
    let Some(a) = s.find(open).map(|i| i + open.len()) else { return s.to_string() };
    let Some(b) = s[a..].find(close).map(|i| a + i) else { return s.to_string() };
    format!("{}{}{}", &s[..a], with, &s[b..])
}
