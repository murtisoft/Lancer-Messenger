//! Reading the system clipboard for "paste to send": files, an image (screenshot / snippet) or text.
//! Desktop only (`arboard` has no Android support).

use std::{
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use anyhow::{Context, Result};
use chrono::{DateTime, Local};

/// What is on the clipboard. Files win over an image, an image over text.
#[derive(Debug)]
pub enum Clip {
    /// Plain text: the text box pastes it itself, so the content is not kept.
    Text,
    Image { width: usize, height: usize, rgba: Vec<u8> },
    Files(Vec<PathBuf>),
    None,
}

/// Read the clipboard once. Anything unreadable counts as `Clip::None`.
pub fn read() -> Clip {
    let Ok(mut cb) = arboard::Clipboard::new() else { return Clip::None };
    if let Ok(files) = cb.get().file_list() {
        let files: Vec<PathBuf> = files.into_iter().filter(|p| p.is_file()).collect();
        if !files.is_empty() {
            return Clip::Files(files);
        }
    }
    if let Ok(img) = cb.get_image() {
        if img.width > 0 && img.height > 0 {
            return Clip::Image { width: img.width, height: img.height, rgba: img.bytes.into_owned() };
        }
    }
    match cb.get_text() {
        Ok(t) if !t.is_empty() => Clip::Text,
        _ => Clip::None,
    }
}

/// `snip_20261026_143005` (no extension).
pub fn snippet_stem(now: DateTime<Local>) -> String {
    format!("snip_{}", now.format("%Y%m%d_%H%M%S"))
}

/// `<dir>/<stem>.png`, or `<stem>_2.png`, `<stem>_3.png`... if that name is taken.
fn free_path(dir: &Path, stem: &str) -> PathBuf {
    let first = dir.join(format!("{stem}.png"));
    if !first.exists() {
        return first;
    }
    (2..).map(|n| dir.join(format!("{stem}_{n}.png"))).find(|p| !p.exists()).unwrap()
}

/// Save clipboard pixels (RGBA, 8 bit) as a PNG in `cache_dir` (created if missing) and return its path.
pub fn save_snippet(cache_dir: &Path, now: DateTime<Local>, width: usize, height: usize, rgba: Vec<u8>) -> Result<PathBuf> {
    std::fs::create_dir_all(cache_dir)?;
    let img = image::RgbaImage::from_raw(width as u32, height as u32, rgba).context("clipboard image has the wrong size")?;
    let path = free_path(cache_dir, &snippet_stem(now));
    img.save_with_format(&path, image::ImageFormat::Png)?;
    Ok(path)
}

/// Pasted snippets stay in the cache folder; at start-up files last changed more than `max_age` ago are
/// deleted (nothing is being sent then). Returns how many were deleted.
pub fn prune_cache(dir: &Path, max_age: Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    let now = SystemTime::now();
    let old = |e: &std::fs::DirEntry| {
        let Ok(meta) = e.metadata() else { return false };
        meta.is_file() && meta.modified().ok().and_then(|t| now.duration_since(t).ok()).is_some_and(|age| age > max_age)
    };
    entries.flatten().filter(|e| old(e) && std::fs::remove_file(e.path()).is_ok()).count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn t() -> DateTime<Local> {
        Local.with_ymd_and_hms(2026, 10, 26, 14, 30, 5).unwrap()
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lancer-clip-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn stem_has_date_and_time() {
        assert_eq!(snippet_stem(t()), "snip_20261026_143005");
    }

    #[test]
    fn saves_a_png_with_the_same_pixels() {
        let d = tmp("png");
        let rgba = vec![255, 0, 0, 255, 0, 255, 0, 255]; // 2x1
        let p = save_snippet(&d, t(), 2, 1, rgba.clone()).unwrap();
        assert_eq!(p.file_name().unwrap(), "snip_20261026_143005.png");
        let img = image::open(&p).unwrap().to_rgba8();
        assert_eq!((img.width(), img.height()), (2, 1));
        assert_eq!(img.into_raw(), rgba);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn same_second_gets_a_numbered_name() {
        let d = tmp("dup");
        let px = vec![0, 0, 0, 255];
        let names: Vec<_> = (0..3)
            .map(|_| save_snippet(&d, t(), 1, 1, px.clone()).unwrap().file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["snip_20261026_143005.png", "snip_20261026_143005_2.png", "snip_20261026_143005_3.png"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_wrong_sized_buffer_is_an_error_and_writes_nothing() {
        let d = tmp("bad");
        assert!(save_snippet(&d, t(), 2, 2, vec![0; 4]).is_err());
        assert_eq!(std::fs::read_dir(&d).map(|r| r.count()).unwrap_or(0), 0);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn prune_cache_deletes_only_old_files() {
        let d = tmp("prune");
        std::fs::create_dir_all(d.join("sub")).unwrap();
        let (old, fresh) = (d.join("old.png"), d.join("fresh.png"));
        std::fs::write(&old, b"x").unwrap();
        std::fs::write(&fresh, b"x").unwrap();
        let week = Duration::from_secs(7 * 24 * 3600);
        let f = std::fs::File::options().write(true).open(&old).unwrap();
        f.set_modified(SystemTime::now() - week * 2).unwrap();
        drop(f);
        assert_eq!(prune_cache(&d, week), 1);
        assert!(!old.exists() && fresh.exists() && d.join("sub").exists(), "only the old file goes");
        assert_eq!(prune_cache(&d.join("missing"), week), 0);
        let _ = std::fs::remove_dir_all(&d);
    }
}
