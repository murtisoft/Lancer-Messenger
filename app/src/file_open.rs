//! Open a file with the OS default program, or show its folder. A program or script is never run by
//! `open`: its folder is shown instead, so one click on a received file cannot start something. The OS
//! calls themselves live in `platform`.

use std::{
    io,
    path::{Path, PathBuf},
};

use crate::{links, platform};

pub fn open(path: &Path) -> io::Result<()> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if links::is_program(name) {
        return show_in_folder(path);
    }
    ensure_exists(path)?;
    platform::open_path(path)
}

/// Open the folder of `path` with the system opener (no file is selected). When the file or its folder is
/// gone, the nearest parent folder that still exists is opened.
pub fn show_in_folder(path: &Path) -> io::Result<()> {
    let dir = nearest_folder(path, |p| p.is_dir()).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no folder to show"))?;
    show_dir(path, &dir)
}

#[cfg(not(target_os = "android"))]
fn show_dir(_path: &Path, dir: &Path) -> io::Result<()> {
    platform::open_path(dir)
}

#[cfg(target_os = "android")]
fn show_dir(path: &Path, _dir: &Path) -> io::Result<()> {
    platform::show_in_folder(path) // there is no folder view on Android: an error
}

/// The folder that holds `path`, or else the nearest parent of it for which `is_dir` says yes. Pure.
pub(crate) fn nearest_folder(path: &Path, is_dir: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    path.ancestors().skip(1).find(|p| !p.as_os_str().is_empty() && is_dir(p)).map(Path::to_path_buf)
}

fn ensure_exists(path: &Path) -> io::Result<()> {
    if path.exists() {
        Ok(())
    } else {
        Err(io::Error::new(io::ErrorKind::NotFound, "the file is gone"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nearest(path: &str, dirs: &[&str]) -> Option<PathBuf> {
        nearest_folder(Path::new(path), |p| dirs.iter().any(|d| Path::new(d) == p))
    }

    #[test]
    fn the_files_own_folder_when_it_exists() {
        assert_eq!(nearest("a/b/c.txt", &["a/b", "a"]), Some(PathBuf::from("a/b")));
    }

    #[test]
    fn falls_back_to_the_nearest_existing_parent() {
        assert_eq!(nearest("a/b/c.txt", &["a"]), Some(PathBuf::from("a")));
        assert_eq!(nearest("/x/y/z/c.txt", &["/x"]), Some(PathBuf::from("/x")));
    }

    #[test]
    fn nothing_exists_gives_none() {
        assert_eq!(nearest("a/b/c.txt", &[]), None);
        assert_eq!(nearest("c.txt", &["a"]), None, "a bare file name has no folder to show");
    }

    #[test]
    fn the_path_itself_is_never_the_answer() {
        assert_eq!(nearest("a/b", &["a/b", "a"]), Some(PathBuf::from("a")));
    }
}
