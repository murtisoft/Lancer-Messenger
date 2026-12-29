//! Cache of peer avatars: `<Avatars dir>/[PeerName]_[ID].webp` (see `file_names`), so offline peers keep
//! their picture. A file is found by the ID in its name; the name part follows the peer's name, so
//! `store_if_changed` renames it when the peer is called something else. The pictures embedded in the chat
//! pages use `file_stem` as their CSS class and do not depend on these names.
//! Small file I/O only.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use crate::{
    file_names::{avatar_file, direct_id, parse_avatar_file},
    identity::UserId,
};

/// CSS class stem of a user id in the chat pages (`av-<stem>`): letters, digits, `-` and `_` are kept, the colons
/// of the MAC are dropped and everything else becomes `_`: `4C:CC:6A:F6:B5:9A@Kiosk` gives `4CCC6AF6B59A_Kiosk`.
pub fn file_stem(id: &UserId) -> String {
    sanitize(&id.0.replace(':', ""))
}

fn sanitize(s: &str) -> String {
    let s: String = s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    if s.is_empty() {
        "_".into()
    } else {
        s
    }
}

/// `<dir>/Amy_4cc16af6b59a.webp`: where the avatar of `id` goes while the peer is called `name`.
pub fn path_for(dir: &Path, id: &UserId, name: &str) -> PathBuf {
    dir.join(avatar_file(name, &direct_id(&id.0)))
}

/// The avatar files of `id` in `dir`, whatever name they carry.
fn files_of(dir: &Path, id: &UserId) -> Vec<PathBuf> {
    let want = direct_id(&id.0);
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let file = parse_avatar_file(&e.file_name().into_string().ok()?)?;
            (file.id == want).then(|| e.path())
        })
        .collect()
}

/// Whether two paths in one folder are the same file: Windows and macOS ignore case (`Amy_x.webp` is
/// `amy_x.webp`), Linux and Android do not.
fn same_file_name(a: &Path, b: &Path) -> bool {
    if !cfg!(any(windows, target_os = "macos")) {
        return a.file_name() == b.file_name();
    }
    let lower = |p: &Path| p.file_name().map(|n| n.to_string_lossy().to_lowercase());
    lower(a) == lower(b)
}

/// Keep the avatar of `id` as `bytes` in the file for `name`: written unless that file already holds exactly
/// them, and any file of `id` under another name is removed (the peer was renamed). Returns true when the
/// picture is new or different; a rename alone returns false.
pub fn store_if_changed(dir: &Path, id: &UserId, name: &str, bytes: &[u8]) -> io::Result<bool> {
    let target = path_for(dir, id, name);
    let existing = files_of(dir, id);
    let holds = |p: &PathBuf| fs::read(p).map(|old| old == bytes).unwrap_or(false);
    let changed = !existing.iter().any(holds);
    if !existing.iter().any(|p| same_file_name(p, &target) && holds(p)) {
        crate::fsutil::atomic_write(&target, bytes)?; // creates the folder; a crash never leaves half a picture
    }
    for old in existing.iter().filter(|p| !same_file_name(p, &target)) {
        let _ = fs::remove_file(old);
    }
    Ok(changed)
}

/// Delete every avatar file of `id`.
pub fn remove(dir: &Path, id: &UserId) {
    for p in files_of(dir, id) {
        let _ = fs::remove_file(p);
    }
}

/// The cached avatar bytes of `id`, if any, found by the ID in the file name.
pub fn load_cached_avatar(dir: &Path, id: &UserId) -> Option<Vec<u8>> {
    files_of(dir, id).into_iter().find_map(|p| fs::read(p).ok().filter(|b| !b.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uid(s: &str) -> UserId {
        UserId(s.into())
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lancer-avatar-cache-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    #[test]
    fn stem_keeps_safe_chars_and_replaces_the_rest() {
        assert_eq!(file_stem(&uid("4CCC6AF6B59A_Kiosk")), "4CCC6AF6B59A_Kiosk");
        assert_eq!(file_stem(&uid("amy@t")), "amy_t");
        assert_eq!(file_stem(&uid("../x/y:z")), "___x_yz");
        assert_eq!(file_stem(&uid("4C:CC:6A:F6:B5:9A@Kiosk")), "4CCC6AF6B59A_Kiosk", "no underscores between the hex pairs");
        assert_eq!(file_stem(&uid("")), "_");
    }

    #[test]
    fn the_path_is_the_name_and_the_id_inside_the_dir() {
        let p = path_for(Path::new("Avatars"), &uid("4cc16af6b59a@Kiosk"), "Amy B");
        assert_eq!(p, Path::new("Avatars").join("Amy-B_4cc16af6b59a.webp"));
    }

    #[test]
    fn store_writes_once_and_only_rewrites_on_change() {
        let d = tmp("store");
        let id = uid("amy@t");
        assert!(store_if_changed(&d, &id, "Amy", &[1, 2, 3]).unwrap());
        assert!(!store_if_changed(&d, &id, "Amy", &[1, 2, 3]).unwrap());
        assert!(store_if_changed(&d, &id, "Amy", &[4, 5]).unwrap());
        assert_eq!(fs::read(path_for(&d, &id, "Amy")).unwrap(), vec![4, 5]);
        assert_eq!(names(&d), ["Amy_amy.webp"]);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_renamed_peer_keeps_one_file_with_the_new_name() {
        let d = tmp("rename");
        let id = uid("bob@t");
        store_if_changed(&d, &id, "Bob", &[1, 2]).unwrap();
        assert!(!store_if_changed(&d, &id, "Robert", &[1, 2]).unwrap(), "the picture did not change");
        assert_eq!(names(&d), ["Robert_bob.webp"]);
        assert_eq!(load_cached_avatar(&d, &id), Some(vec![1, 2]));
        assert!(store_if_changed(&d, &id, "Rob", &[3]).unwrap(), "new name and new picture");
        assert_eq!(names(&d), ["Rob_bob.webp"]);
        assert_eq!(load_cached_avatar(&d, &id), Some(vec![3]));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn peers_with_the_same_name_keep_their_own_pictures() {
        let d = tmp("same-name");
        store_if_changed(&d, &uid("aaa@t"), "Amy", &[1]).unwrap();
        store_if_changed(&d, &uid("bbb@t"), "Amy", &[2]).unwrap();
        assert_eq!(names(&d), ["Amy_aaa.webp", "Amy_bbb.webp"]);
        assert_eq!(load_cached_avatar(&d, &uid("aaa@t")), Some(vec![1]));
        assert_eq!(load_cached_avatar(&d, &uid("bbb@t")), Some(vec![2]));
        remove(&d, &uid("aaa@t"));
        assert_eq!(names(&d), ["Amy_bbb.webp"]);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn load_returns_cached_bytes_or_none() {
        let d = tmp("load");
        let id = uid("bob@t");
        assert_eq!(load_cached_avatar(&d, &id), None);
        store_if_changed(&d, &id, "Bob", &[9, 8, 7]).unwrap();
        assert_eq!(load_cached_avatar(&d, &id), Some(vec![9, 8, 7]));
        fs::write(path_for(&d, &uid("empty@t"), "E"), b"").unwrap();
        assert_eq!(load_cached_avatar(&d, &uid("empty@t")), None);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn files_of_the_old_formats_are_ignored() {
        let d = tmp("old");
        fs::create_dir_all(&d).unwrap();
        for old in ["amy_t.webp", "amy_t.png", "4C_CC_6A_F6_B5_9A_Kiosk.webp"] {
            fs::write(d.join(old), [7, 7]).unwrap();
        }
        assert_eq!(load_cached_avatar(&d, &uid("amy@t")), None);
        assert_eq!(load_cached_avatar(&d, &uid("4C:CC:6A:F6:B5:9A@Kiosk")), None);
        let _ = fs::remove_dir_all(&d);
    }
}
