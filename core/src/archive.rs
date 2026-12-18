//! Old chat history moves into yearly zip archives: every day file older than the days the chat shows
//! (`history::SHOWN_DAYS`) is added to `Chatlogs_<year>.zip` in the history folder and then deleted.
//! Archived days are never read back. A day file is `[PeerName]_[Date]_[ID].html` (see `file_names`) and goes into the
//! archive under that name. Files without a date in the name (old single files, the old `DDMMYY_<chat>.html` days)
//! are archived by the day of their last message. Anything else in the folder is left alone.

use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::Path,
    time::Duration,
};

use anyhow::{Context, Result};
use chrono::{DateTime, Datelike, Days, Local, NaiveDate, NaiveDateTime};
use zip::{write::SimpleFileOptions, CompressionMethod, ZipArchive, ZipWriter};

use crate::{file_names::parse_chat_file, history::SHOWN_DAYS};

/// Is a file of `day` too old to be shown on `today` (so it belongs in the archive)?
pub fn is_old(day: NaiveDate, today: NaiveDate) -> bool {
    day < today - Days::new(SHOWN_DAYS - 1)
}

/// `Chatlogs_2026.zip`
pub fn archive_name(year: i32) -> String {
    format!("Chatlogs_{year}.zip")
}

/// How long from `now` (local time) until a few seconds after the next midnight, when the rollover runs again.
pub fn until_next_day(now: NaiveDateTime) -> Duration {
    let next = (now.date() + Days::new(1)).and_hms_opt(0, 0, 5).expect("valid time");
    (next - now).to_std().unwrap_or(Duration::from_secs(3600))
}

/// The day of a day file name `[PeerName]_[Date]_[ID].html` (or with `Grp<N>`); `None` for any other name.
fn day_of(name: &str) -> Option<NaiveDate> {
    parse_chat_file(name).map(|f| f.date)
}

/// The day of the last message line of a history page (`data-time="RFC3339"`).
fn last_message_day(html: &str) -> Option<NaiveDate> {
    const KEY: &str = "data-time=\"";
    let rest = &html[html.rfind(KEY)? + KEY.len()..];
    let time = DateTime::parse_from_rfc3339(&rest[..rest.find('"')?]).ok()?;
    Some(time.with_timezone(&Local).date_naive())
}

/// Add the file `path` to the archive of `year` as `name`. Already in there with the same content (a
/// crash after adding but before deleting) counts as done; a same-named entry with other content makes
/// the new one `<name>_2.html`, `_3`... The archive is rebuilt in a temp copy and renamed over the old
/// one, so a crash never leaves it damaged.
fn archive_file(dir: &Path, path: &Path, name: &str, year: i32) -> Result<()> {
    let zip_path = dir.join(archive_name(year));
    let data = fs::read(path)?;
    let mut entry = name.to_string();
    if let Some(mut a) = File::open(&zip_path).ok().and_then(|f| ZipArchive::new(f).ok()) {
        for n in 2.. {
            let Ok(mut e) = a.by_name(&entry) else { break };
            let mut old = Vec::new();
            if e.read_to_end(&mut old).is_ok() && old == data {
                return Ok(());
            }
            entry = format!("{}_{n}.html", name.strip_suffix(".html").unwrap_or(name));
        }
    }
    let tmp = zip_path.with_extension("zip.tmp");
    let written = (|| -> Result<()> {
        let mut w = if zip_path.exists() {
            fs::copy(&zip_path, &tmp)?;
            let f = OpenOptions::new().read(true).write(true).open(&tmp)?;
            ZipWriter::new_append(f).context("the archive is damaged")?
        } else {
            ZipWriter::new(File::create(&tmp)?)
        };
        w.start_file(entry.as_str(), SimpleFileOptions::default().compression_method(CompressionMethod::Deflated))?;
        w.write_all(&data)?;
        w.finish()?.sync_all()?;
        fs::rename(&tmp, &zip_path)?;
        Ok(())
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

/// Move every history file in `dir` that is too old on `today` into its yearly archive, deleting it
/// only after it was added. A file that cannot be archived stays (logged). Returns how many moved.
pub fn roll_over(dir: &Path, today: NaiveDate) -> usize {
    let Ok(entries) = fs::read_dir(dir) else { return 0 };
    let mut moved = 0;
    for e in entries.flatten() {
        let Ok(name) = e.file_name().into_string() else { continue };
        if !name.ends_with(".html") {
            continue;
        }
        let path = e.path();
        let day = day_of(&name).or_else(|| last_message_day(&fs::read_to_string(&path).ok()?));
        let Some(day) = day.filter(|d| is_old(*d, today)) else { continue };
        let done = archive_file(dir, &path, &name, day.year()).and_then(|()| Ok(fs::remove_file(&path)?));
        match done {
            Ok(()) => moved += 1,
            Err(err) => crate::debuglog::warn(format!("archiving {name} failed: {err:#}")),
        }
    }
    moved
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    fn temp() -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("lancer-arch-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&p).unwrap();
        p
    }

    fn page(time: &str) -> String {
        format!("<div class=\"msg in first\" data-id=\"x\" data-from=\"a\" data-name=\"A\" data-time=\"{time}\">hi</div>\n")
    }

    fn names(zip: &Path) -> Vec<String> {
        let mut a = ZipArchive::new(File::open(zip).unwrap()).unwrap();
        let mut n: Vec<String> = (0..a.len()).map(|i| a.by_index(i).unwrap().name().to_string()).collect();
        n.sort();
        n
    }

    #[test]
    fn only_days_before_yesterday_are_old() {
        let today = day(2026, 10, 11);
        assert!(is_old(day(2026, 10, 9), today));
        assert!(!is_old(day(2026, 10, 10), today), "yesterday stays");
        assert!(!is_old(today, today));
        assert!(!is_old(day(2025, 12, 31), day(2026, 1, 1)), "over New Year");
        assert!(is_old(day(2025, 12, 30), day(2026, 1, 1)));
    }

    #[test]
    fn the_rollover_waits_for_the_next_midnight() {
        let at = |h, m, s| day(2026, 10, 11).and_hms_opt(h, m, s).unwrap();
        assert_eq!(until_next_day(at(23, 59, 0)), Duration::from_secs(65));
        assert_eq!(until_next_day(at(0, 0, 0)), Duration::from_secs(24 * 3600 + 5));
        assert_eq!(until_next_day(at(12, 0, 0)), Duration::from_secs(12 * 3600 + 5));
    }

    #[test]
    fn day_file_names_are_read() {
        assert_eq!(day_of("Amy_2026-10-09_4cc16af6b59a.html"), Some(day(2026, 10, 9)));
        assert_eq!(day_of("Amy_Grp2_2026-10-09_0123456789ab.html"), Some(day(2026, 10, 9)));
        assert_eq!(day_of("091026_4CCC6AF6B59A_Kiosk.html"), None, "the old format has no date to read");
        assert_eq!(day_of("Amy_2026-13-09_x.html"), None, "not a date");
        assert_eq!(day_of("Amy_2026-10-09_x.txt"), None);
        assert_eq!(day_of("Amy_x.html"), None);
    }

    #[test]
    fn the_last_message_decides_the_day_of_an_old_file() {
        let html = format!("{}{}", page("2026-10-02T09:00:00+00:00"), page("2026-10-04T12:00:00+00:00"));
        let d = last_message_day(&html).unwrap();
        assert!((day(2026, 10, 4)..=day(2026, 10, 5)).contains(&d), "{d}"); // local time zone may shift it
        assert_eq!(last_message_day("no messages"), None);
    }

    #[test]
    fn old_files_move_into_the_yearly_archive_and_the_rest_stays() {
        let dir = temp();
        let today = day(2026, 10, 11);
        let w = |name: &str, body: &str| fs::write(dir.join(name), body).unwrap();
        w("Amy_2026-10-09_aaa.html", "nine");
        w("Bob_2026-10-08_bbb.html", "eight");
        w("Amy_Grp2_2026-10-09_ccc.html", "group");
        w("Amy_2025-12-31_aaa.html", "last year");
        w("Amy_2026-10-10_aaa.html", "yesterday");
        w("Amy_2026-10-11_aaa.html", "today");
        w("091026_old.html", &page("2026-09-02T10:00:00+00:00"));
        w("old_single.html", &page("2026-09-01T10:00:00+00:00"));
        w("notes.html", "not a history page");
        w("readme.txt", "not html");
        assert_eq!(roll_over(&dir, today), 6);
        assert_eq!(
            names(&dir.join("Chatlogs_2026.zip")),
            ["091026_old.html", "Amy_2026-10-09_aaa.html", "Amy_Grp2_2026-10-09_ccc.html", "Bob_2026-10-08_bbb.html", "old_single.html"]
        );
        assert_eq!(names(&dir.join("Chatlogs_2025.zip")), ["Amy_2025-12-31_aaa.html"]);
        let mut left: Vec<_> = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, ["Amy_2026-10-10_aaa.html", "Amy_2026-10-11_aaa.html", "Chatlogs_2025.zip", "Chatlogs_2026.zip", "notes.html", "readme.txt"]);
        let mut a = ZipArchive::new(File::open(dir.join("Chatlogs_2026.zip")).unwrap()).unwrap();
        let mut text = String::new();
        std::io::Read::read_to_string(&mut a.by_name("Amy_2026-10-09_aaa.html").unwrap(), &mut text).unwrap();
        assert_eq!(text, "nine");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn rolling_over_again_is_harmless_even_after_a_crash_before_the_delete() {
        let dir = temp();
        let today = day(2026, 10, 11);
        fs::write(dir.join("Amy_2026-10-09_aaa.html"), "nine").unwrap();
        assert_eq!(roll_over(&dir, today), 1);
        assert_eq!(roll_over(&dir, today), 0);
        // the file came back (crash after adding, before deleting): deleted again, not added twice
        fs::write(dir.join("Amy_2026-10-09_aaa.html"), "nine").unwrap();
        assert_eq!(roll_over(&dir, today), 1);
        assert_eq!(names(&dir.join("Chatlogs_2026.zip")), ["Amy_2026-10-09_aaa.html"]);
        assert!(!dir.join("Amy_2026-10-09_aaa.html").exists());
        assert_eq!(roll_over(&dir.join("missing"), today), 0);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_same_named_entry_with_other_content_is_kept_and_nothing_is_left_over() {
        let dir = temp();
        let (name, path) = ("091026_a.html", dir.join("091026_a.html"));
        fs::write(&path, "one").unwrap();
        archive_file(&dir, &path, name, 2026).unwrap();
        fs::write(&path, "two").unwrap();
        archive_file(&dir, &path, name, 2026).unwrap();
        let zip = dir.join(archive_name(2026));
        assert_eq!(names(&zip), ["091026_a.html", "091026_a_2.html"]);
        archive_file(&dir, &path, name, 2026).unwrap(); // same content again: done, no third entry
        fs::write(&path, "one").unwrap();
        archive_file(&dir, &path, name, 2026).unwrap();
        assert_eq!(names(&zip).len(), 2);
        let mut a = ZipArchive::new(File::open(&zip).unwrap()).unwrap();
        let mut text = String::new();
        std::io::Read::read_to_string(&mut a.by_name("091026_a_2.html").unwrap(), &mut text).unwrap();
        assert_eq!(text, "two");
        let left: Vec<_> = fs::read_dir(&dir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().ends_with(".tmp")).collect();
        assert!(left.is_empty());
        fs::remove_dir_all(&dir).ok();
    }
}
