//! Path derivation and directory bootstrap.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use storage_core::types::BlobId;

#[derive(Debug, Clone)]
pub struct Layout {
    root: PathBuf,
}

impl Layout {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn blobs_dir(&self) -> PathBuf {
        self.root.join("blobs")
    }

    pub fn staging_dir(&self) -> PathBuf {
        self.root.join("staging")
    }

    pub fn quarantine_dir(&self) -> PathBuf {
        self.root.join("quarantine")
    }

    /// Shards of erasure-coded blobs (`shards/ab/cd/<id>.<n>`).
    pub fn shards_dir(&self) -> PathBuf {
        self.root.join("shards")
    }

    /// `blobs/ab/cd/abcd…` — two levels of 256-way sharding keep directories small.
    pub fn blob_path(&self, id: &BlobId) -> PathBuf {
        let id = id.as_str();
        self.blobs_dir().join(&id[0..2]).join(&id[2..4]).join(id)
    }

    pub fn staging_path(&self, id: &BlobId) -> PathBuf {
        self.staging_dir().join(format!("{id}.tmp"))
    }

    pub fn quarantine_path(&self, id: &BlobId) -> PathBuf {
        self.quarantine_dir().join(id.as_str())
    }

    /// Create the directory skeleton, including the 256 first-level shards.
    pub fn initialize(&self) -> io::Result<()> {
        for dir in [
            self.blobs_dir(),
            self.staging_dir(),
            self.quarantine_dir(),
            self.shards_dir(),
        ] {
            fs::create_dir_all(&dir)?;
        }
        let blobs = self.blobs_dir();
        for shard in 0..=255u8 {
            fs::create_dir_all(blobs.join(format!("{shard:02x}")))?;
        }
        sync_dir(&blobs)?;
        sync_dir(&self.root)?;
        Ok(())
    }
}

/// Flush a directory so that entries created/renamed inside it survive a crash.
pub(crate) fn sync_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        File::open(path)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blob_paths_are_sharded() {
        let layout = Layout::new("/data");
        let id = BlobId::parse("abcdef0123456789abcdef0123456789").unwrap();
        assert_eq!(
            layout.blob_path(&id),
            PathBuf::from("/data/blobs/ab/cd/abcdef0123456789abcdef0123456789")
        );
    }
}
