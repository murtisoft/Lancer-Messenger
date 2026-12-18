//! A peer (or the host of a group chat) changed their name: rename the chat's day files to match, best effort.
//! Only the files the chat still shows (today and yesterday, see `SHOWN_DAYS`) are renamed; archived days are
//! never touched. A file is found by its ID, so a file that could not be renamed keeps working.

use std::fs;

use chrono::{Local, NaiveDate};

use super::{chat_key, html_escape, sender::retitle, History, SHOWN_DAYS};
use crate::{
    file_names::{chat_file, group_chat_file, parse_chat_file},
    model::ChatId,
};

impl History {
    /// Make the shown day files of `chat` carry `name` (the peer's name; for a group chat the host's) and use it
    /// for new day files. A direct chat's page title follows too. Returns how many files changed.
    pub fn sync_file_names(&self, chat: &ChatId, name: &str) -> usize {
        self.sync_file_names_on(chat, name, Local::now().date_naive())
    }

    pub fn sync_file_names_on(&self, chat: &ChatId, name: &str, today: NaiveDate) -> usize {
        self.labels.lock().unwrap().entry(chat.clone()).or_default().name = Some(name.to_string());
        let _guard = self.lock.lock().unwrap();
        let first = today - chrono::Days::new(SHOWN_DAYS - 1);
        let (id, _) = chat_key(chat);
        let mut changed = 0;
        for (day, path) in self.day_files(chat).into_iter().filter(|(d, _)| *d >= first) {
            let Some(current) = path.file_name().and_then(|n| n.to_str()).map(str::to_string) else { continue };
            let Some(parsed) = parse_chat_file(&current) else { continue };
            let wanted = match parsed.group {
                Some(n) => group_chat_file(name, n, day, &id),
                None => chat_file(name, day, &id),
            };
            let mut path = path;
            let mut touched = false;
            if wanted != current {
                let target = self.dir.join(&wanted);
                // a file of that name that is another file is never overwritten (a case-only change is the same file)
                if target.exists() && !wanted.eq_ignore_ascii_case(&current) {
                    crate::debuglog::warn(format!("not renaming {current}: {wanted} exists"));
                    continue;
                }
                match fs::rename(&path, &target) {
                    Ok(()) => {
                        path = target;
                        touched = true;
                    }
                    Err(e) => {
                        crate::debuglog::warn(format!("renaming {current} failed: {e}"));
                        continue;
                    }
                }
            }
            if parsed.group.is_none() {
                if let Ok(html) = fs::read_to_string(&path) {
                    let new = retitle(&html, &html_escape(name));
                    if new != html {
                        match crate::fsutil::atomic_write(&path, new.as_bytes()) {
                            Ok(()) => touched = true,
                            Err(e) => crate::debuglog::warn(format!("retitling {wanted} failed: {e:#}")),
                        }
                    }
                }
            }
            if touched {
                changed += 1;
            }
        }
        changed
    }
}
