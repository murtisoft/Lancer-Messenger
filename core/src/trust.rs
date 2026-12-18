//! Trust-on-first-use store: remembers which Noise public key belongs to which `UserId`.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};

use crate::{fsutil, identity::UserId};

const FILE_NAME: &str = "known_peers.bin";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trust {
    /// First time we see this id; key was remembered.
    New,
    Match,
    /// Same id, different key. Connection must be refused (call `forget` to accept).
    Mismatch,
}

#[derive(Default)]
pub struct TrustStore {
    path: Option<PathBuf>,
    known: HashMap<UserId, [u8; 32]>,
}

impl TrustStore {
    /// Non-persistent store (tests).
    pub fn in_memory() -> Self {
        Self::default()
    }

    /// Load `known_peers.bin` from `dir` (empty if missing); changes are saved back there.
    pub fn load(dir: &Path) -> Result<Self> {
        let path = dir.join(FILE_NAME);
        let shown = path.display();
        let known = match fsutil::read_opt(&path).with_context(|| format!("cannot read {shown}"))? {
            Some(bytes) => postcard::from_bytes(&bytes)
                .with_context(|| format!("corrupt known_peers file {shown}"))?,
            None => HashMap::new(),
        };
        Ok(TrustStore { path: Some(path), known })
    }

    pub fn check_and_remember(&mut self, id: &UserId, key: &[u8; 32]) -> Result<Trust> {
        match self.known.get(id) {
            Some(k) if k == key => Ok(Trust::Match),
            Some(_) => Ok(Trust::Mismatch),
            None => {
                self.known.insert(id.clone(), *key);
                self.save()?;
                Ok(Trust::New)
            }
        }
    }

    /// Forget a peer's key so the next connection is trusted as new.
    pub fn forget(&mut self, id: &UserId) -> Result<()> {
        if self.known.remove(id).is_some() {
            self.save()?;
        }
        Ok(())
    }

    fn save(&self) -> Result<()> {
        if let Some(path) = &self.path {
            fsutil::atomic_write(path, &postcard::to_stdvec(&self.known)?)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn tofu_flow_and_persistence() {
        let dir = std::env::temp_dir().join(format!("lancer-trust-{}", uuid::Uuid::new_v4()));
        let id = UserId("a@x".into());
        let mut t = TrustStore::load(&dir).unwrap();
        assert_eq!(t.check_and_remember(&id, &[1; 32]).unwrap(), Trust::New);
        assert_eq!(t.check_and_remember(&id, &[1; 32]).unwrap(), Trust::Match);
        assert_eq!(t.check_and_remember(&id, &[2; 32]).unwrap(), Trust::Mismatch);

        let mut t2 = TrustStore::load(&dir).unwrap(); // survives restart
        assert_eq!(t2.check_and_remember(&id, &[2; 32]).unwrap(), Trust::Mismatch);
        t2.forget(&id).unwrap();
        assert_eq!(t2.check_and_remember(&id, &[2; 32]).unwrap(), Trust::New);
        fs::remove_dir_all(dir).ok();
    }
}
