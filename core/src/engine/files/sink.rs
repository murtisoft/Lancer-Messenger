//! Where a download is written: the `.part` file and the free name it gets when it is complete.

use super::*;

pub(super) struct Sink {
    pub(super) file: File,
    pub(super) part: PathBuf,
    pub(super) dest: PathBuf,
}

impl Sink {
    /// Close and delete the partial file.
    pub(super) fn discard(self) {
        drop(self.file);
        let _ = std::fs::remove_file(&self.part);
    }
}

/// `name.ext`, `name (1).ext`, `name (2).ext`...
fn numbered(stem: &str, ext: &str, n: u32) -> String {
    if n == 0 { format!("{stem}{ext}") } else { format!("{stem} ({n}){ext}") }
}

fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    }
}

/// `dest`, or a numbered name next to it if a file appeared there while we were receiving.
fn free_dest(dest: PathBuf) -> Result<PathBuf, String> {
    let name = dest.file_name().and_then(|n| n.to_str()).ok_or("bad file name")?;
    let (stem, ext) = split_ext(name);
    (0..10_000u32)
        .map(|n| dest.with_file_name(numbered(stem, ext, n)))
        .find(|p| !p.exists())
        .ok_or_else(|| format!("no free file name for {name}"))
}

/// Create `<dir>/<name>.part`, picking `name (1).ext`, `name (2).ext`... if the name is taken.
pub(super) fn create_sink(dir: &Path, name: &str) -> Result<Sink> {
    std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let (stem, ext) = split_ext(name);
    for n in 0..10_000u32 {
        let candidate = numbered(stem, ext, n);
        let dest = dir.join(&candidate);
        let part = dir.join(format!("{candidate}.part"));
        if dest.exists() {
            continue;
        }
        match OpenOptions::new().write(true).create_new(true).open(&part) {
            Ok(file) => return Ok(Sink { file, part, dest }),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("cannot create {}", part.display())),
        }
    }
    anyhow::bail!("no free file name for {name}")
}

/// Flush a verified download to disk and give it its final name; the partial file is deleted on failure.
pub(super) fn save_sink(sink: Sink) -> Result<PathBuf, String> {
    let Sink { file, part, dest } = sink;
    let synced = file.sync_all().map_err(|e| format!("cannot write file: {e}"));
    drop(file);
    let saved = synced.and_then(|()| {
        let dest = free_dest(dest)?;
        std::fs::rename(&part, &dest).map_err(|e| format!("cannot save file: {e}"))?;
        Ok(dest)
    });
    if saved.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    saved
}
