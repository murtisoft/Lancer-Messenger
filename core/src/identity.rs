//! Local identity: a stable `UserId` plus a Noise static keypair, persisted on disk.

use std::{fmt, path::{Path, PathBuf}};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::fsutil;

pub const NOISE_PARAMS: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";
const FILE_NAME: &str = "identity.bin";

/// `random12hex@os-user` (Android: `...@android`). Created once and saved in `identity.bin`; it does not
/// depend on the hardware, and it is not the public key (a changed key stays the same person).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct UserId(pub String);

impl fmt::Display for UserId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl UserId {
    /// Build a new id: a random host part and the OS account name.
    pub fn detect() -> Self {
        // Android has no account name: fixed user part.
        #[cfg(target_os = "android")]
        let user = "android".to_string();
        #[cfg(not(target_os = "android"))]
        let user = whoami::username();
        UserId(format!("{}@{user}", random_host()))
    }
}

fn random_host() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..12].to_string()
}

/// Display name on Android, where there is no OS account name: `android-` and the first 4 characters
/// of the id's host part (the random id).
pub fn android_name(id: &UserId) -> String {
    let host = id.0.split('@').next().unwrap_or("");
    let short: String = host.chars().filter(char::is_ascii_alphanumeric).take(4).collect();
    format!("android-{short}")
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Identity {
    pub id: UserId,
    pub public: [u8; 32],
    private: [u8; 32],
}

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Identity").field("id", &self.id).finish_non_exhaustive()
    }
}

impl Identity {
    /// Private key bytes, for the Noise builder only.
    pub fn private_key(&self) -> &[u8; 32] {
        &self.private
    }

    /// Per-user config directory (e.g. `~/.config/lancer`).
    pub fn default_dir() -> Result<PathBuf> {
        // `%APPDATA%\lancer` on Windows (not `...\lancer\config`), `~/.config/lancer` on Linux.
        let dirs = directories::BaseDirs::new().context("no home directory found")?;
        Ok(dirs.config_dir().join("lancer"))
    }

    /// Fresh Noise keypair for the given id (not saved).
    pub fn generate(id: UserId) -> Result<Self> {
        let kp = snow::Builder::new(NOISE_PARAMS.parse()?).generate_keypair()?;
        Ok(Identity {
            id,
            public: kp.public.try_into().map_err(|_| anyhow::anyhow!("bad public key"))?,
            private: kp.private.try_into().map_err(|_| anyhow::anyhow!("bad private key"))?,
        })
    }

    /// Load `identity.bin` from `dir`, or create and save a new one. Only a missing file creates a
    /// new identity: an unreadable or corrupt one is an error, never silently replaced (a new key
    /// would make every peer refuse us).
    pub fn load_or_create(dir: &Path) -> Result<Self> {
        Self::load_or_create_with(dir, UserId::detect)
    }

    /// Like `load_or_create`, but a new identity gets its id from `make_id` (dev/testing).
    pub fn load_or_create_with(dir: &Path, make_id: impl FnOnce() -> UserId) -> Result<Self> {
        let path = dir.join(FILE_NAME);
        let shown = path.display();
        if let Some(bytes) = fsutil::read_opt(&path).with_context(|| format!("cannot read {shown}"))? {
            restrict(&path);
            return postcard::from_bytes(&bytes).with_context(|| format!("corrupt identity file {shown}"));
        }
        let identity = Identity::generate(make_id())?;
        fsutil::atomic_write(&path, &postcard::to_stdvec(&identity)?)
            .with_context(|| format!("cannot write {shown}"))?;
        restrict(&path);
        Ok(identity)
    }
}

/// The file holds the private key: owner-only (`0600`) on Unix; no-op elsewhere.
#[cfg(unix)]
fn restrict(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn restrict(_path: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_dir() -> PathBuf {
        std::env::temp_dir().join(format!("lancer-test-{}", uuid::Uuid::new_v4()))
    }

    #[test]
    fn stable_across_loads() {
        let dir = temp_dir();
        let a = Identity::load_or_create(&dir).unwrap();
        let b = Identity::load_or_create(&dir).unwrap();
        assert_eq!(a.id, b.id);
        assert_eq!(a.public, b.public);
        assert_eq!(a.private_key(), b.private_key());
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn unreadable_or_corrupt_file_is_an_error_and_never_replaced() {
        let dir = temp_dir();
        fs::create_dir_all(dir.join(FILE_NAME)).unwrap(); // not a file: reading fails
        assert!(Identity::load_or_create(&dir).is_err());
        assert!(dir.join(FILE_NAME).is_dir(), "nothing was written over it");
        fs::remove_dir_all(&dir).unwrap();

        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(FILE_NAME), b"garbage").unwrap();
        let err = format!("{:#}", Identity::load_or_create(&dir).unwrap_err());
        assert!(err.contains("corrupt identity file"), "{err}");
        assert_eq!(fs::read(dir.join(FILE_NAME)).unwrap(), b"garbage");
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn id_has_user_part() {
        let id = UserId::detect();
        assert!(id.0.contains('@'));
    }

    #[test]
    fn android_name_uses_the_first_four_characters_of_the_id() {
        assert_eq!(android_name(&UserId("3fa9c1d2@android".into())), "android-3fa9");
        assert_eq!(android_name(&UserId("aa:bb:cc:dd:ee:ff@me".into())), "android-aabb");
        assert_eq!(android_name(&UserId("ab@x".into())), "android-ab");
        assert_eq!(android_name(&UserId("noat".into())), "android-noat");
    }

    #[test]
    fn detect_gives_12_hex_at_the_os_user_and_is_random() {
        let a = UserId::detect();
        let (host, user) = a.0.split_once('@').unwrap();
        assert_eq!(host.len(), 12);
        assert!(host.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(!user.is_empty());
        assert_ne!(a, UserId::detect());
    }

    #[test]
    fn a_new_identity_keeps_its_id_across_loads_and_has_no_mac_shape() {
        let dir = temp_dir();
        let a = Identity::load_or_create(&dir).unwrap();
        assert!(!a.id.0.contains(':'));
        assert_eq!(Identity::load_or_create(&dir).unwrap().id, a.id);
        fs::remove_dir_all(dir).ok();
    }
}
