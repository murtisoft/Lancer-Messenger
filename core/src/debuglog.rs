//! Tiny debug log: one line per event appended to `DebugLogs/lancer-<date>.log`.
//! Silent until [`init`] is called; write errors are ignored (logging must never break the app).

use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};

use chrono::{DateTime, Local, NaiveDate};

static DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

/// `lancer-2026-10-25.log`
pub fn file_name(date: NaiveDate) -> String {
    format!("lancer-{}.log", date.format("%Y-%m-%d"))
}

/// Longest message kept in one log line (in characters).
const MAX_LINE: usize = 2000;
/// Log files older than this many days are deleted by [`init`] (same as the cache files).
const KEEP_DAYS: i64 = 7;
/// One log file stops growing at this size.
const MAX_FILE: u64 = 2 * 1024 * 1024;
/// [`init`] deletes the oldest files until the folder is under this size.
const MAX_TOTAL: u64 = 20 * 1024 * 1024;
/// Last line of a file that reached [`MAX_FILE`]; nothing is written after it.
const CUT_MARKER: &str = "--- log cut: size limit reached, later lines dropped ---\n";
/// Within this distance of the limit, `append` checks whether the marker is already written.
const NEAR: u64 = 16 * 1024;

/// `2026-10-25 14:03:09 WARN message\n`; newlines (`\r\n`, `\n`, a lone `\r`) inside `msg` become
/// ` | `, and a message longer than 2000 characters is cut (with `...`).
pub fn format_line(now: DateTime<Local>, level: &str, msg: &str) -> String {
    let mut flat = msg.replace("\r\n", " | ").replace(['\n', '\r'], " | ");
    if let Some((cut, _)) = flat.char_indices().nth(MAX_LINE) {
        flat.truncate(cut);
        flat.push_str("...");
    }
    format!("{} {} {}\n", now.format("%Y-%m-%d %H:%M:%S"), level, flat)
}

/// What to do with one new line.
#[derive(Debug, PartialEq, Eq)]
enum Plan {
    Write,
    /// The line does not fit: write the cut marker instead.
    Cut,
    /// The marker is already there: write nothing.
    Skip,
}

/// Decide from the file size `len`, the new line's size, whether the cut marker is already the file's end,
/// and the size limit. Room for the marker is always kept, so a file never grows past `max`.
fn plan(len: u64, line_len: u64, closed: bool, max: u64) -> Plan {
    let marker = CUT_MARKER.len() as u64;
    if closed {
        Plan::Skip
    } else if len + line_len + marker <= max {
        Plan::Write
    } else {
        Plan::Cut
    }
}

fn ends_with_marker(path: &Path, len: u64) -> bool {
    let marker = CUT_MARKER.as_bytes();
    if len < marker.len() as u64 {
        return false;
    }
    let mut buf = vec![0u8; marker.len()];
    let read = File::open(path).and_then(|mut f| {
        f.seek(SeekFrom::End(-(marker.len() as i64)))?;
        f.read_exact(&mut buf)
    });
    read.is_ok() && buf == marker
}

/// Append one line to the day's log file in `dir` (created if missing). A file stops growing at 2 MB.
pub fn append(dir: &Path, now: DateTime<Local>, level: &str, msg: &str) -> io::Result<()> {
    append_limited(dir, now, level, msg, MAX_FILE)
}

fn append_limited(dir: &Path, now: DateTime<Local>, level: &str, msg: &str, max: u64) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(file_name(now.date_naive()));
    let len = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    let line = format_line(now, level, msg);
    let closed = len + NEAR > max && ends_with_marker(&path, len);
    let text = match plan(len, line.len() as u64, closed, max) {
        Plan::Write => line.as_str(),
        Plan::Cut => CUT_MARKER,
        Plan::Skip => return Ok(()),
    };
    OpenOptions::new().create(true).append(true).open(path)?.write_all(text.as_bytes())
}

/// Which of `files` (date, size) to delete so the rest is under `max_total` bytes: oldest first, and
/// the newest file is always kept.
fn over_budget(files: &[(NaiveDate, u64)], max_total: u64) -> Vec<NaiveDate> {
    let mut sorted = files.to_vec();
    sorted.sort();
    let mut total: u64 = sorted.iter().map(|f| f.1).sum();
    let mut out = Vec::new();
    for (i, (date, size)) in sorted.iter().enumerate() {
        if total < max_total || i + 1 == sorted.len() {
            break;
        }
        total -= size;
        out.push(*date);
    }
    out
}

/// Delete `lancer-<date>.log` files in `dir` that are more than `keep_days` days older than `today`, then
/// the oldest ones until the folder is under `max_total` bytes. Other files are left alone.
pub fn prune(dir: &Path, today: NaiveDate, keep_days: i64, max_total: u64) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut left = Vec::new();
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let date = name.strip_prefix("lancer-").and_then(|n| n.strip_suffix(".log")).and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok());
        let Some(date) = date else { continue };
        if (today - date).num_days() > keep_days {
            let _ = std::fs::remove_file(e.path());
        } else {
            left.push((date, e.metadata().map(|m| m.len()).unwrap_or(0)));
        }
    }
    for date in over_budget(&left, max_total) {
        let _ = std::fs::remove_file(dir.join(file_name(date)));
    }
}

/// Start logging into `dir` (normally `DataDirs::debug_logs()`); logs older than 7 days are deleted, and the oldest
/// go first while the folder is over 20 MB.
pub fn init(dir: PathBuf) {
    prune(&dir, Local::now().date_naive(), KEEP_DAYS, MAX_TOTAL);
    *DIR.lock().unwrap() = Some(dir);
}

/// Run the clean-up of [`init`] again (7 days, 20 MB). The app calls it once a day, for sessions that last
/// longer than a day (a computer in hibernation can keep the app open for months).
pub fn prune_now() {
    let dir = DIR.lock().unwrap().clone();
    if let Some(dir) = dir {
        prune(&dir, Local::now().date_naive(), KEEP_DAYS, MAX_TOTAL);
    }
}

/// Write to the debug log file only, for what `tracing` has already seen.
pub fn record(level: &str, msg: &str) {
    write(level, msg);
}

fn write(level: &str, msg: &str) {
    let dir = DIR.lock().unwrap().clone();
    if let Some(dir) = dir {
        let _ = append(&dir, Local::now(), level, msg);
    }
}

/// Log a warning to `tracing` and to the debug log file.
pub fn warn(msg: impl AsRef<str>) {
    tracing::warn!("{}", msg.as_ref());
    write("WARN", msg.as_ref());
}

/// Log an error to `tracing` and to the debug log file.
pub fn error(msg: impl AsRef<str>) {
    tracing::error!("{}", msg.as_ref());
    write("ERROR", msg.as_ref());
}

/// Log an info line (start-up, call start and end, ...) to `tracing` and to the debug log file.
pub fn info(msg: impl AsRef<str>) {
    tracing::info!("{}", msg.as_ref());
    write("INFO", msg.as_ref());
}

/// `thread 'name' panicked at file:line:col: message`
fn panic_text(info: &std::panic::PanicHookInfo<'_>) -> String {
    let payload = info.payload();
    let msg = payload.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| payload.downcast_ref::<String>().cloned()).unwrap_or_else(|| "(no message)".into());
    let at = info.location().map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column())).unwrap_or_else(|| "unknown location".into());
    let thread = std::thread::current();
    format!("thread '{}' panicked at {at}: {msg}", thread.name().unwrap_or("<unnamed>"))
}

/// Write every panic (message, location, thread) to the log, then run the previous hook as before.
pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        write("ERROR", &panic_text(info));
        previous(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn temp_dir() -> PathBuf {
        std::env::temp_dir().join(format!("lancer-debuglog-{}", uuid::Uuid::new_v4()))
    }

    #[test]
    fn prune_deletes_only_old_lancer_logs() {
        let dir = temp_dir();
        std::fs::create_dir_all(&dir).unwrap();
        let today = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();
        for name in ["lancer-2026-11-01.log", "lancer-2026-11-27.log", "lancer-2026-12-11.log", "notes.txt", "lancer-bad.log"] {
            std::fs::write(dir.join(name), "x").unwrap();
        }
        prune(&dir, today, 14, u64::MAX);
        let mut left: Vec<String> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, ["lancer-2026-11-27.log", "lancer-2026-12-11.log", "lancer-bad.log", "notes.txt"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn format_line_flattens_every_newline_and_cuts_long_messages() {
        let now = Local.with_ymd_and_hms(2026, 12, 11, 10, 0, 0).unwrap();
        assert_eq!(format_line(now, "WARN", "a\r\nb\nc\rd"), "2026-12-11 10:00:00 WARN a | b | c | d\n");
        let line = format_line(now, "WARN", &"é".repeat(3000));
        let msg = line.strip_prefix("2026-12-11 10:00:00 WARN ").unwrap().trim_end();
        assert_eq!(msg.chars().count(), MAX_LINE + 3);
        assert!(msg.ends_with("..."));
        assert_eq!(line.matches('\n').count(), 1);
    }

    #[test]
    fn plan_keeps_room_for_the_marker() {
        let m = CUT_MARKER.len() as u64;
        assert_eq!(plan(0, 50, false, 1000), Plan::Write);
        assert_eq!(plan(1000 - m - 50, 50, false, 1000), Plan::Write);
        assert_eq!(plan(1000 - m - 49, 50, false, 1000), Plan::Cut);
        assert_eq!(plan(0, 50, true, 1000), Plan::Skip);
    }

    #[test]
    fn over_budget_deletes_oldest_and_keeps_newest() {
        let d = |n| NaiveDate::from_ymd_opt(2026, 12, n).unwrap();
        let files = [(d(3), 10), (d(1), 10), (d(2), 10)];
        assert!(over_budget(&files, 31).is_empty());
        assert_eq!(over_budget(&files, 30), [d(1)]);
        assert_eq!(over_budget(&files, 20), [d(1), d(2)]);
        assert_eq!(over_budget(&[(d(1), 99)], 10), Vec::<NaiveDate>::new(), "the only file stays");
    }

    #[test]
    fn prune_trims_the_folder_to_the_size_limit() {
        let dir = temp_dir();
        std::fs::create_dir_all(&dir).unwrap();
        let today = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();
        for n in [9, 10, 11] {
            std::fs::write(dir.join(format!("lancer-2026-12-{n:02}.log")), vec![b'x'; 100]).unwrap();
        }
        prune(&dir, today, 7, 250);
        let mut left: Vec<String> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, ["lancer-2026-12-10.log", "lancer-2026-12-11.log"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_stops_at_the_limit_with_one_marker() {
        let dir = temp_dir();
        let now = Local.with_ymd_and_hms(2026, 12, 11, 10, 0, 0).unwrap();
        for i in 0..40 {
            append_limited(&dir, now, "WARN", &format!("line {i}"), 500).unwrap();
        }
        let text = std::fs::read_to_string(dir.join(file_name(now.date_naive()))).unwrap();
        assert!(text.len() <= 500);
        assert!(text.ends_with(CUT_MARKER));
        assert_eq!(text.matches(CUT_MARKER).count(), 1);
        assert!(text.contains("line 0"));
        assert!(!text.contains("line 39"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn info_and_panics_reach_the_log_file() {
        let dir = temp_dir();
        init(dir.clone());
        install_panic_hook();
        info("hello info");
        let result = std::panic::catch_unwind(|| panic!("boom here"));
        assert!(result.is_err());
        *DIR.lock().unwrap() = None; // stop other tests' lines from landing here
        let text: String = std::fs::read_dir(&dir).unwrap().map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap()).collect();
        assert!(text.contains(" INFO hello info\n"), "{text}");
        assert!(text.contains(" ERROR thread "), "{text}");
        assert!(text.contains("panicked at") && text.contains("debuglog.rs") && text.contains("boom here"), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
