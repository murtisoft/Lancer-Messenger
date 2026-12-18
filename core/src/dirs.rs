//! Data directory layout: `Avatars`, `Cache`, `ChatLogs`, `DebugLogs` under the config dir.
//! Path functions are pure; only [`DataDirs::ensure`] touches the disk.

use std::{
    io,
    path::{Path, PathBuf},
};

pub const AVATARS: &str = "Avatars";
pub const CACHE: &str = "Cache";
pub const CHAT_LOGS: &str = "ChatLogs";
pub const DEBUG_LOGS: &str = "DebugLogs";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataDirs {
    pub root: PathBuf,
}

impl DataDirs {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        DataDirs { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn avatars(&self) -> PathBuf {
        self.root.join(AVATARS)
    }

    pub fn cache(&self) -> PathBuf {
        self.root.join(CACHE)
    }

    pub fn chat_logs(&self) -> PathBuf {
        self.root.join(CHAT_LOGS)
    }

    pub fn debug_logs(&self) -> PathBuf {
        self.root.join(DEBUG_LOGS)
    }

    /// Create the four folders (and the root) if missing.
    pub fn ensure(&self) -> io::Result<()> {
        for d in [self.avatars(), self.cache(), self.chat_logs(), self.debug_logs()] {
            std::fs::create_dir_all(d)?;
        }
        Ok(())
    }
}
