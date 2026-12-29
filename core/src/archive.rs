//! Old chat history moves into yearly zip archives: every day file older than the days the chat shows
//! (`history::SHOWN_DAYS`) is added to `Chatlogs_<year>.zip` in the history folder and then deleted.
//! Archived days are never read back. A day file is `[PeerName]_[Date]_[ID].html` (see `file_names`) and goes into the
//! archive under that name. Anything else in the folder is left alone.

use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result};
use chrono::{Datelike, Days, NaiveDate, NaiveDateTime};
use zip::{result::ZipError, write::SimpleFileOptions, CompressionMethod, ZipArchive, ZipWriter};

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

/// Rename a damaged archive to a free `.damaged.zip` name next to it, so it is kept.
fn set_aside(zip: &Path) -> Result<()> {
    let free = (1..)
        .map(|n| zip.with_extension(if n == 1 { "damaged.zip".to_string() } else { format!("damaged_{n}.zip") }))
        .find(|p| !p.exists())
        .context("no free name")?;
    fs::rename(zip, free)?;
    crate::debuglog::warn("a damaged history archive was set aside".to_string());
    Ok(())
}

/// The archive at `path`; `None` when there is none (a damaged one is set aside first). Other failures,
/// such as a file that cannot be read, are errors and leave it where it is.
fn open_archive(path: &Path) -> Result<Option<ZipArchive<File>>> {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    match ZipArchive::new(file) {
        Ok(a) => return Ok(Some(a)),
        Err(ZipError::InvalidArchive(_)) => {}
        Err(ZipError::Io(e)) if e.kind() == ErrorKind::UnexpectedEof => {}
        Err(e) => return Err(e.into()),
    }
    set_aside(path)?;
    Ok(None)
}

/// The entry to add `data` as: `name`, or `<name>_2.html`, `_3`... when that holds other content. `None`
/// when it is in the archive already (a crash after adding but before deleting).
fn free_entry(archive: &mut ZipArchive<File>, name: &str, data: &[u8]) -> Option<String> {
    let mut entry = name.to_string();
    for n in 2.. {
        let Ok(mut e) = archive.by_name(&entry) else { break };
        let mut old = Vec::new();
        if e.read_to_end(&mut old).is_ok() && old == data {
            return None;
        }
        entry = format!("{}_{n}.html", name.strip_suffix(".html").unwrap_or(name));
    }
    Some(entry)
}

/// Append `entries` (name, content) to the archive at `zip_path`. It is rebuilt in a temp copy and renamed
/// over the old one, so a crash never leaves it damaged.
fn append(zip_path: &Path, entries: &[(String, Vec<u8>)]) -> Result<()> {
    let tmp = zip_path.with_extension("zip.tmp");
    let written = (|| -> Result<()> {
        let mut w = if zip_path.exists() {
            fs::copy(zip_path, &tmp)?;
            let f = OpenOptions::new().read(true).write(true).open(&tmp)?;
            ZipWriter::new_append(f).context("the archive is damaged")?
        } else {
            ZipWriter::new(File::create(&tmp)?)
        };
        for (name, data) in entries {
            w.start_file(name.as_str(), SimpleFileOptions::default().compression_method(CompressionMethod::Deflated))?;
            w.write_all(data)?;
        }
        w.finish()?.sync_all()?;
        fs::rename(&tmp, zip_path)?;
        Ok(())
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

/// Flush the folder itself, so that a rename in it survives a power cut.
#[cfg(unix)]
fn sync_dir(dir: &Path) -> std::io::Result<()> {
    File::open(dir)?.sync_all()
}

/// Windows cannot open a folder this way.
#[cfg(not(unix))]
fn sync_dir(_: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Add the files `names` of `dir` to the archive of `year`. Returns the files that are in it now and can be
/// deleted; one that cannot be read is left out (logged).
fn archive_year(dir: &Path, year: i32, names: &[String]) -> Result<Vec<PathBuf>> {
    let zip_path = dir.join(archive_name(year));
    let mut old = open_archive(&zip_path)?;
    let (mut entries, mut stored) = (Vec::new(), Vec::new());
    for name in names {
        let path = dir.join(name);
        let data = match fs::read(&path) {
            Ok(data) => data,
            Err(err) => {
                crate::debuglog::warn(format!("reading a history file to archive failed: {err}"));
                continue;
            }
        };
        let entry = match old.as_mut() {
            Some(a) => free_entry(a, name, &data),
            None => Some(name.clone()),
        };
        if let Some(entry) = entry {
            entries.push((entry, data));
        }
        stored.push(path);
    }
    drop(old); // Windows cannot rename over an open file
    if !entries.is_empty() {
        append(&zip_path, &entries)?;
    }
    // Also with nothing to add: a run that stopped early may have renamed the archive without syncing.
    sync_dir(dir)?;
    Ok(stored)
}

/// Move every history file in `dir` that is too old on `today` into its yearly archive, deleting it
/// only after it was added. A file that cannot be archived stays (logged). Returns how many moved.
pub fn roll_over(dir: &Path, today: NaiveDate) -> usize {
    let Ok(entries) = fs::read_dir(dir) else { return 0 };
    let mut years: BTreeMap<i32, Vec<String>> = BTreeMap::new();
    for e in entries.flatten() {
        let Ok(name) = e.file_name().into_string() else { continue };
        let Some(day) = parse_chat_file(&name).map(|f| f.date).filter(|d| is_old(*d, today)) else { continue };
        years.entry(day.year()).or_default().push(name);
    }
    let mut moved = 0;
    for (year, names) in years {
        match archive_year(dir, year, &names) {
            Ok(stored) => {
                for path in stored {
                    match fs::remove_file(path) {
                        Ok(()) => moved += 1,
                        Err(err) => crate::debuglog::warn(format!("deleting an archived history file failed: {err}")),
                    }
                }
            }
            Err(err) => crate::debuglog::warn(format!("archiving the history of {year} failed: {err:#}")),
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
        w("notes.html", "not a day file");
        w("readme.txt", "not html");
        assert_eq!(roll_over(&dir, today), 4);
        assert_eq!(
            names(&dir.join("Chatlogs_2026.zip")),
            ["Amy_2026-10-09_aaa.html", "Amy_Grp2_2026-10-09_ccc.html", "Bob_2026-10-08_bbb.html"]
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
        archive_year(&dir, 2026, &[name.to_string()]).unwrap();
        fs::write(&path, "two").unwrap();
        archive_year(&dir, 2026, &[name.to_string()]).unwrap();
        let zip = dir.join(archive_name(2026));
        assert_eq!(names(&zip), ["091026_a.html", "091026_a_2.html"]);
        archive_year(&dir, 2026, &[name.to_string()]).unwrap(); // same content again: done, no third entry
        fs::write(&path, "one").unwrap();
        archive_year(&dir, 2026, &[name.to_string()]).unwrap();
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
