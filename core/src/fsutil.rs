//! Safe small-file persistence shared by `identity`, `trust` and `outbox`.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// Read a file; `None` only if it does not exist. Any other I/O error (permissions, sharing
/// violation, ...) is returned, so callers never mistake an unreadable file for a missing one.
pub fn read_opt(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Replace `path` with `bytes` atomically: write a sibling temp file, flush it to disk, then rename
/// it over the target. A crash leaves either the old or the new file, never a truncated one.
/// Creates the parent directory if missing.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::create_dir_all(dir)?;
    }
    let tmp = tmp_path(path);
    let result = write_synced(&tmp, bytes).and_then(|()| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn tmp_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(".tmp");
    path.with_file_name(name)
}

fn write_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use io::Write;
    let mut f = fs::File::create(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir() -> PathBuf {
        std::env::temp_dir().join(format!("lancer-fsutil-{}", uuid::Uuid::new_v4()))
    }

    #[test]
    fn missing_file_is_none() {
        let dir = temp_dir();
        assert!(read_opt(&dir.join("nothing")).unwrap().is_none());
    }

    #[test]
    fn write_creates_dirs_replaces_and_leaves_no_temp_file() {
        let dir = temp_dir();
        let path = dir.join("sub").join("file.bin");
        atomic_write(&path, b"one").unwrap();
        atomic_write(&path, b"two").unwrap();
        assert_eq!(read_opt(&path).unwrap().as_deref(), Some(&b"two"[..]));
        assert!(!tmp_path(&path).exists());
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn unreadable_file_is_an_error_not_missing() {
        let dir = temp_dir();
        fs::create_dir_all(&dir).unwrap();
        // a directory where a file is expected: reading fails, but the path does exist
        assert!(read_opt(&dir).is_err());
        fs::remove_dir_all(dir).ok();
    }
}
