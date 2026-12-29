//! Things the user chose that must survive a restart: status, role label, avatar.
//! Stored next to the identity: `settings.json`; the own avatar lives in `Avatars/[Name]_[ID].webp`
//! (see `lancer_core::avatar_cache`; it is renamed when our name changes).

use std::path::{Path, PathBuf};

use anyhow::Result;
use lancer_core::{
    audio::devices::DEFAULT_ENTRY,
    avatar_cache,
    dirs::DataDirs,
    fsutil,
    identity::UserId,
    model::Status,
    video::devices::{Choice, STILL_KEY},
};
use serde::{Deserialize, Serialize};

use crate::keybinds::Keybinds;

/// The devices and levels chosen on the settings page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DevicePrefs {
    /// Voice activity: the input level (0..=1) from which the microphone sends.
    pub mic_threshold: f32,
    /// The entry of the microphone dropdown (`DEFAULT_ENTRY` = whatever the system default is).
    pub mic_device: String,
    /// The video source as `Choice::key` gives it: `still`, `cam:0`, `mon:65537`.
    pub cam_device: String,
}

impl Default for DevicePrefs {
    fn default() -> Self {
        DevicePrefs { mic_threshold: 0.3, mic_device: DEFAULT_ENTRY.to_string(), cam_device: STILL_KEY.to_string() }
    }
}

impl DevicePrefs {
    /// A hand-edited file may hold anything: out-of-range or unknown values fall back to the defaults.
    fn sanitized(mut self) -> Self {
        let default = DevicePrefs::default();
        if !self.mic_threshold.is_finite() {
            self.mic_threshold = default.mic_threshold;
        }
        self.mic_threshold = self.mic_threshold.clamp(0.0, 1.0);
        if self.mic_device.trim().is_empty() {
            self.mic_device = default.mic_device;
        }
        if Choice::from_key(&self.cam_device).is_none() {
            self.cam_device = default.cam_device;
        }
        self
    }
}

/// Where the desktop window was, in physical pixels. When maximized, the rectangle is the one before that.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WindowGeometry {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub maximized: bool,
}

/// Missing fields (older files) fall back to the defaults below.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub status: Status,
    pub role: Option<String>,
    /// Optional name shown instead of the account name (empty = none).
    pub display_name: String,
    /// Master switch for notification sounds.
    pub sound: bool,
    /// 0.0 ..= 1.0
    pub volume: f32,
    /// Key combinations for toggling microphone, speaker and camera.
    pub keys: Keybinds,
    /// How the microphone is activated: 0 continuous, 1 push to talk, 2 voice activity.
    pub mic_mode: i32,
    /// Microphone, camera and the voice activity level.
    pub devices: DevicePrefs,
    /// Android: keep a quiet notification and the app alive with the screen off.
    pub keep_running: bool,
    /// Interface language: "" = the system's, otherwise a code (`en` or a bundled language, see `i18n::available`).
    pub language: String,
    /// Desktop: the window as it was left (`None` until first seen).
    pub window: Option<WindowGeometry>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { status: Status::Online, role: None, display_name: String::new(), sound: true, volume: 1.0, keys: Keybinds::default(), mic_mode: 0, devices: DevicePrefs::default(), keep_running: true, language: String::new(), window: None }
    }
}

impl Settings {
    /// Volume forced into range (a hand-edited file may hold anything, even NaN).
    fn sanitized(mut self) -> Self {
        if self.language != "en" && !crate::i18n::available().contains(&self.language.as_str()) {
            self.language.clear();
        }
        self.volume = if self.volume.is_finite() { self.volume.clamp(0.0, 1.0) } else { 1.0 };
        self.keys = self.keys.sanitized();
        self.devices = self.devices.sanitized();
        if !(0..=2).contains(&self.mic_mode) {
            self.mic_mode = 0;
        }
        self
    }
}

fn json_path(dir: &Path) -> PathBuf {
    dir.join("settings.json")
}
/// The saved own avatar, found by the ID in its file name in `Avatars` (`[Name]_[ID].webp`).
fn load_avatar(dir: &Path, id: &UserId) -> Option<Vec<u8>> {
    avatar_cache::load_cached_avatar(&DataDirs::new(dir).avatars(), id)
}

/// The saved settings. Missing or unreadable files give defaults: a broken settings file must never stop
/// the app. A file that cannot be parsed is kept as `settings.json.bad`, so the next save does not
/// overwrite it with defaults.
fn load_settings(dir: &Path) -> Settings {
    let path = json_path(dir);
    let bytes = match fsutil::read_opt(&path) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Settings::default(),
        Err(e) => {
            tracing::warn!("settings.json cannot be read: {e}");
            return Settings::default();
        }
    };
    serde_json::from_slice::<Settings>(&bytes).unwrap_or_else(|e| {
        tracing::warn!("settings.json is damaged ({e}); kept as settings.json.bad");
        let _ = std::fs::rename(&path, dir.join("settings.json.bad"));
        Settings::default()
    })
}

pub fn load(dir: &Path, id: &UserId) -> (Settings, Option<Vec<u8>>) {
    (load_settings(dir).sanitized(), load_avatar(dir, id))
}

/// Save the settings and the own avatar. The avatar file carries our shown name `name`, so it is renamed when
/// the name changes.
pub fn save(dir: &Path, id: &UserId, name: &str, settings: &Settings, avatar: Option<&[u8]>) -> Result<()> {
    fsutil::atomic_write(&json_path(dir), &serde_json::to_vec_pretty(settings)?)?;
    let avatars = DataDirs::new(dir).avatars();
    match avatar {
        Some(bytes) => {
            avatar_cache::store_if_changed(&avatars, id, name, bytes)?;
        }
        None => avatar_cache::remove(&avatars, id),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uid() -> UserId {
        UserId("me@t".into())
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lancer-settings-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn round_trip_and_avatar_removal() {
        let d = tmp("rt");
        assert_eq!(load(&d, &uid()), (Settings::default(), None));
        let s = Settings { status: Status::Busy, role: Some("Family".into()), display_name: "Bobby".into(), sound: false, volume: 0.25, ..Settings::default() };
        save(&d, &uid(), "Me", &s, Some(&[1, 2, 3])).unwrap();
        assert_eq!(load(&d, &uid()), (s.clone(), Some(vec![1, 2, 3])));
        save(&d, &uid(), "Me", &s, None).unwrap();
        assert_eq!(load(&d, &uid()).1, None);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_changed_name_renames_the_avatar_file() {
        let d = tmp("rename");
        save(&d, &uid(), "Me", &Settings::default(), Some(&[5, 5])).unwrap();
        save(&d, &uid(), "Bobby", &Settings::default(), Some(&[5, 5])).unwrap();
        let mut files: Vec<String> = std::fs::read_dir(d.join("Avatars")).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        files.sort();
        assert_eq!(files, ["Bobby_me.webp"]);
        assert_eq!(load(&d, &uid()).1, Some(vec![5, 5]));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn old_file_without_sound_fields_gets_defaults_and_volume_is_clamped() {
        let d = tmp("old");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("settings.json"), br#"{"status":"Away","role":null}"#).unwrap();
        let (s, _) = load(&d, &uid());
        assert_eq!((s.status, s.sound, s.volume), (Status::Away, true, 1.0));
        std::fs::write(d.join("settings.json"), br#"{"volume": 7.5}"#).unwrap();
        assert_eq!(load(&d, &uid()).0.volume, 1.0);
        std::fs::write(d.join("settings.json"), br#"{"volume": -3}"#).unwrap();
        assert_eq!(load(&d, &uid()).0.volume, 0.0);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn corrupt_file_gives_defaults() {
        let d = tmp("bad");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("settings.json"), b"{not json").unwrap();
        assert_eq!(load(&d, &uid()).0, Settings::default());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_damaged_file_is_kept_as_bad_and_defaults_load() {
        let d = tmp("keepbad");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("settings.json"), b"{not json").unwrap();
        assert_eq!(load(&d, &uid()).0, Settings::default());
        assert_eq!(std::fs::read(d.join("settings.json.bad")).unwrap(), b"{not json");
        assert!(!d.join("settings.json").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn saving_twice_replaces_the_file_and_leaves_no_temp_file() {
        let d = tmp("atomic");
        std::fs::create_dir_all(&d).unwrap();
        save(&d, &uid(), "Me", &Settings::default(), None).unwrap();
        save(&d, &uid(), "Me", &Settings { volume: 0.25, ..Settings::default() }, None).unwrap();
        let mut names: Vec<String> = std::fs::read_dir(&d).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        assert_eq!(names, ["settings.json"]);
        assert_eq!(load(&d, &uid()).0.volume, 0.25);
        let _ = std::fs::remove_dir_all(&d);
    }
}

#[cfg(test)]
mod keys_tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lancer-settings-keys-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn load_json(name: &str, json: &str) -> Settings {
        let d = dir(name);
        std::fs::write(d.join("settings.json"), json.as_bytes()).unwrap();
        let s = load(&d, &UserId("me@t".into())).0;
        let _ = std::fs::remove_dir_all(&d);
        s
    }

    #[test]
    fn an_old_file_gets_the_default_keys_and_continuous_mic() {
        let s = load_json("old", r#"{"volume": 0.5}"#);
        assert_eq!(s.keys, Keybinds::default());
        assert_eq!(s.mic_mode, 0);
    }

    #[test]
    fn saved_keys_and_mode_round_trip_including_a_cleared_key() {
        let d = dir("rt");
        let id = UserId("me@t".into());
        let mut keys = Keybinds::default();
        keys.set(crate::keybinds::Action::Mic, "F8");
        keys.set(crate::keybinds::Action::Camera, "");
        let s = Settings { keys, mic_mode: 1, ..Settings::default() };
        save(&d, &id, "Me", &s, None).unwrap();
        let back = load(&d, &id).0;
        assert_eq!(back, s);
        assert_eq!(back.keys.camera, "", "stays cleared, is not reset to the default");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn unreadable_keys_and_odd_modes_are_repaired_on_load() {
        let s = load_json("bad", r#"{"keys": {"mic": "ctrl+m", "speaker": "???", "camera": ""}, "mic_mode": 9}"#);
        assert_eq!(s.keys.mic, "Ctrl + M");
        assert_eq!(s.keys.speaker, "Ctrl + Alt + X");
        assert_eq!(s.keys.camera, "");
        assert_eq!(s.mic_mode, 0);
        assert_eq!(load_json("neg", r#"{"mic_mode": -1}"#).mic_mode, 0);
        assert_eq!(load_json("vad", r#"{"mic_mode": 2}"#).mic_mode, 2);
    }
}
