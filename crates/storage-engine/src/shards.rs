//! Shard files of erasure-coded blobs.
//!
//! A shard file holds one cell per stripe, each followed by its tag:
//!
//! ```text
//! cell 0 (cell_size bytes) · tag 0 (32 B) · cell 1 · tag 1 · …
//! tag = BLAKE3-derive-key("jafari-storage erasure cell v1",
//!                         blob id ‖ shard index (u16 LE) ‖ stripe (u64 LE) ‖ cell)
//! ```
//!
//! Every cell is checked on its own, so a range read verifies only what it
//! reads, and a corrupt cell is reported instead of being decoded into
//! wrong bytes. Binding the tag to the blob, the shard index and the stripe
//! also catches cells that end up in the wrong place. The coding math
//! (Reed–Solomon) lives in `storage-cluster`; this module only stores and
//! checks cells.
//!
//! Files live under `<root>/shards/ab/cd/<blob id>.<shard>`; they are
//! written to `staging/`, verified end to end and renamed into place, like
//! imported blob copies.

use std::fs;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use bytes::Bytes;
use storage_checksum::Blake3Hasher;
use storage_core::errors::{Result, StorageError, map_io};
use storage_core::types::{BlobId, ByteStream};

use crate::layout::sync_dir;

/// Bytes of the tag that follows every cell.
pub const TAG_LEN: usize = 32;
const TAG_CONTEXT: &str = "jafari-storage erasure cell v1";

/// Tag of `cell`, stripe `stripe` of shard `shard` of `blob`.
pub fn cell_tag(blob: &BlobId, shard: u16, stripe: u64, cell: &[u8]) -> [u8; TAG_LEN] {
    let mut hasher = Blake3Hasher::new_derive_key(TAG_CONTEXT);
    hasher.update(blob.as_str().as_bytes());
    hasher.update(&shard.to_le_bytes());
    hasher.update(&stripe.to_le_bytes());
    hasher.update(cell);
    *hasher.finalize().as_bytes()
}

/// Size of a shard: `stripes` cells of `cell_size` bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShardGeometry {
    pub cell_size: usize,
    pub stripes: u64,
}

impl ShardGeometry {
    /// One cell with its tag.
    pub fn record_len(&self) -> u64 {
        (self.cell_size + TAG_LEN) as u64
    }
    pub fn file_len(&self) -> u64 {
        self.stripes * self.record_len()
    }
}

/// Outcome of verifying a whole shard file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShardHealth {
    Healthy,
    Missing,
    SizeMismatch {
        actual: u64,
    },
    /// The first cell whose tag does not match.
    Corrupted {
        stripe: u64,
    },
}

fn damaged(blob: &BlobId, shard: u16, detail: impl std::fmt::Display) -> StorageError {
    StorageError::Integrity {
        blob_id: blob.to_string(),
        detail: format!("shard {shard}: {detail}"),
    }
}

/// Check one record (cell ‖ tag) and return the cell.
pub fn check_record(
    blob: &BlobId,
    shard: u16,
    stripe: u64,
    record: &[u8],
    cell_size: usize,
) -> Result<Bytes> {
    if record.len() != cell_size + TAG_LEN {
        return Err(damaged(
            blob,
            shard,
            format!("stripe {stripe} is truncated"),
        ));
    }
    let (cell, tag) = record.split_at(cell_size);
    if cell_tag(blob, shard, stripe, cell) != tag {
        return Err(damaged(
            blob,
            shard,
            format!("stripe {stripe} failed verification"),
        ));
    }
    Ok(Bytes::copy_from_slice(cell))
}

/// The shard files of this node.
#[derive(Debug, Clone)]
pub struct ShardStore {
    root: PathBuf,
    staging: PathBuf,
    quarantine: PathBuf,
    strict: bool,
}

async fn blocking<T, F>(f: F) -> Result<T>
where
    F: FnOnce() -> io::Result<T> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| StorageError::internal(format!("blocking task failed: {e}")))?
        .map_err(map_io)
}

fn remove_if_exists(path: &Path) -> io::Result<bool> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

/// Verify a shard file end to end, one record at a time (bounded memory).
fn verify_file(
    path: &Path,
    blob: &BlobId,
    shard: u16,
    geometry: ShardGeometry,
) -> io::Result<ShardHealth> {
    let mut file = match fs::File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(ShardHealth::Missing),
        Err(err) => return Err(err),
    };
    let actual = file.metadata()?.len();
    if actual != geometry.file_len() {
        return Ok(ShardHealth::SizeMismatch { actual });
    }
    let mut record = vec![0u8; geometry.record_len() as usize];
    for stripe in 0..geometry.stripes {
        file.read_exact(&mut record)?;
        if check_record(blob, shard, stripe, &record, geometry.cell_size).is_err() {
            return Ok(ShardHealth::Corrupted { stripe });
        }
    }
    Ok(ShardHealth::Healthy)
}

impl ShardStore {
    pub(crate) fn new(root: PathBuf, staging: PathBuf, quarantine: PathBuf, strict: bool) -> Self {
        Self {
            root,
            staging,
            quarantine,
            strict,
        }
    }

    /// `shards/ab/cd/<blob id>.<shard>`.
    pub fn path(&self, blob: &BlobId, shard: u16) -> PathBuf {
        let id = blob.as_str();
        self.root
            .join(&id[0..2])
            .join(&id[2..4])
            .join(format!("{id}.{shard}"))
    }

    pub async fn exists(&self, blob: &BlobId, shard: u16) -> Result<bool> {
        let path = self.path(blob, shard);
        blocking(move || path.try_exists()).await
    }

    /// Store a shard received as records (cell ‖ tag): written to staging,
    /// verified end to end, then renamed into place. A shard that does not
    /// verify is discarded. Idempotent: a healthy existing shard is kept.
    /// Returns the bytes stored.
    pub async fn import(
        &self,
        blob: &BlobId,
        shard: u16,
        geometry: ShardGeometry,
        body: ByteStream,
    ) -> Result<u64> {
        if self.verify(blob, shard, geometry).await? == ShardHealth::Healthy {
            return Ok(geometry.file_len());
        }
        let mut nonce = [0u8; 4];
        getrandom::fill(&mut nonce).map_err(|e| StorageError::internal(e.to_string()))?;
        let staging = self.staging.join(format!(
            "{blob}.shard{shard}-{}.tmp",
            u32::from_le_bytes(nonce)
        ));
        let written =
            crate::files::write_stream(&staging, body, self.strict, Some(geometry.file_len()))
                .await;
        let cleanup = |path: PathBuf| blocking(move || remove_if_exists(&path).map(|_| ()));
        if let Err(err) = written {
            let _ = cleanup(staging).await;
            return Err(err);
        }
        let health = {
            let (path, blob) = (staging.clone(), blob.clone());
            blocking(move || verify_file(&path, &blob, shard, geometry)).await
        };
        if !matches!(health, Ok(ShardHealth::Healthy)) {
            let _ = cleanup(staging).await;
            return Err(damaged(
                blob,
                shard,
                format!("received shard does not verify: {health:?}"),
            ));
        }
        let to = self.path(blob, shard);
        let strict = self.strict;
        blocking(move || {
            let dir = to.parent().expect("shard path has a parent");
            fs::create_dir_all(dir)?;
            fs::rename(&staging, &to)?;
            if strict {
                sync_dir(dir)?;
            }
            Ok(())
        })
        .await?;
        Ok(geometry.file_len())
    }

    /// Verified cells `[from, from + count)` of a local shard. A missing,
    /// short or corrupt shard is an `Integrity` error.
    pub async fn read_cells(
        &self,
        blob: &BlobId,
        shard: u16,
        geometry: ShardGeometry,
        from: u64,
        count: u64,
    ) -> Result<Vec<Bytes>> {
        let records = self
            .read_records(blob, shard, geometry, from, count)
            .await?;
        let record_len = geometry.record_len() as usize;
        records
            .chunks(record_len)
            .enumerate()
            .map(|(i, r)| check_record(blob, shard, from + i as u64, r, geometry.cell_size))
            .collect()
    }

    /// Raw records `[from, from + count)` (cells with their tags), checked
    /// before they are returned. For the internal API, which hands records
    /// on so the reader checks them again.
    pub async fn read_records(
        &self,
        blob: &BlobId,
        shard: u16,
        geometry: ShardGeometry,
        from: u64,
        count: u64,
    ) -> Result<Bytes> {
        if from.saturating_add(count) > geometry.stripes {
            return Err(StorageError::invalid_argument(
                "stripe range exceeds the shard",
            ));
        }
        let path = self.path(blob, shard);
        let out = blocking(move || {
            let mut file = match fs::File::open(&path) {
                Ok(file) => file,
                Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Err("is missing")),
                Err(err) => return Err(err),
            };
            if file.metadata()?.len() != geometry.file_len() {
                return Ok(Err("has the wrong size"));
            }
            file.seek(SeekFrom::Start(from * geometry.record_len()))?;
            let mut buf = vec![0u8; (count * geometry.record_len()) as usize];
            file.read_exact(&mut buf)?;
            Ok(Ok(buf))
        })
        .await?;
        let buf = out.map_err(|what| damaged(blob, shard, format!("shard file {what}")))?;
        for (i, record) in buf.chunks(geometry.record_len() as usize).enumerate() {
            check_record(blob, shard, from + i as u64, record, geometry.cell_size)?;
        }
        Ok(Bytes::from(buf))
    }

    /// The whole shard file as a stream (for copying a shard to another
    /// node, which verifies it before keeping it). `None` without a file.
    pub async fn stream(&self, blob: &BlobId, shard: u16) -> Result<Option<(u64, ByteStream)>> {
        use futures::TryStreamExt;
        let path = self.path(blob, shard);
        let file = match tokio::fs::File::open(&path).await {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(map_io(err)),
        };
        let len = file.metadata().await.map_err(map_io)?.len();
        let stream = tokio_util::io::ReaderStream::with_capacity(file, 256 * 1024).map_err(map_io);
        Ok(Some((len, Box::pin(stream))))
    }

    pub async fn verify(
        &self,
        blob: &BlobId,
        shard: u16,
        geometry: ShardGeometry,
    ) -> Result<ShardHealth> {
        let path = self.path(blob, shard);
        let blob = blob.clone();
        blocking(move || verify_file(&path, &blob, shard, geometry)).await
    }

    /// Remove a shard file. Idempotent.
    pub async fn delete(&self, blob: &BlobId, shard: u16) -> Result<()> {
        let path = self.path(blob, shard);
        blocking(move || remove_if_exists(&path).map(|_| ())).await
    }

    /// Move a damaged shard to `quarantine/<blob id>.shard<n>[.<ms>]`
    /// (never overwriting earlier evidence). False without a file.
    pub async fn quarantine(&self, blob: &BlobId, shard: u16) -> Result<bool> {
        let from = self.path(blob, shard);
        let mut to = self.quarantine.join(format!("{blob}.shard{shard}"));
        let strict = self.strict;
        blocking(move || {
            if !from.try_exists()? {
                return Ok(false);
            }
            if to.try_exists()? {
                let stamp = SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis();
                to.set_extension(format!("shard{shard}.{stamp}"));
            }
            fs::create_dir_all(to.parent().expect("quarantine has a parent"))?;
            fs::rename(&from, &to)?;
            if strict {
                sync_dir(to.parent().expect("quarantine has a parent"))?;
            }
            Ok(true)
        })
        .await
    }

    /// Every shard file of this node with its modification time (for the
    /// orphan sweep). Files not named like shards are ignored.
    pub async fn list(&self) -> Result<Vec<(BlobId, u16, SystemTime)>> {
        let dir = self.root.clone();
        blocking(move || {
            let mut out = Vec::new();
            if !dir.exists() {
                return Ok(out);
            }
            for a in fs::read_dir(&dir)? {
                let a = a?;
                if !a.file_type()?.is_dir() {
                    continue;
                }
                for b in fs::read_dir(a.path())? {
                    let b = b?;
                    if !b.file_type()?.is_dir() {
                        continue;
                    }
                    for f in fs::read_dir(b.path())? {
                        let f = f?;
                        let name = f.file_name();
                        let Some((id, shard)) = name.to_str().and_then(|n| n.split_once('.'))
                        else {
                            continue;
                        };
                        if let (Some(id), Ok(shard)) = (BlobId::parse(id), shard.parse::<u16>()) {
                            out.push((id, shard, f.metadata()?.modified()?));
                        }
                    }
                }
            }
            Ok(out)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use storage_core::types::stream::once_stream;

    fn records(blob: &BlobId, shard: u16, cells: &[Vec<u8>]) -> Vec<u8> {
        let mut out = Vec::new();
        for (stripe, cell) in cells.iter().enumerate() {
            out.extend_from_slice(cell);
            out.extend_from_slice(&cell_tag(blob, shard, stripe as u64, cell));
        }
        out
    }

    fn store(dir: &tempfile::TempDir) -> ShardStore {
        let root = dir.path();
        fs::create_dir_all(root.join("staging")).unwrap();
        ShardStore::new(
            root.join("shards"),
            root.join("staging"),
            root.join("quarantine"),
            true,
        )
    }

    #[tokio::test]
    async fn shards_verify_cell_by_cell() {
        let dir = tempfile::tempdir().unwrap();
        let shards = store(&dir);
        let blob = BlobId::generate();
        let geometry = ShardGeometry {
            cell_size: 64,
            stripes: 3,
        };
        let cells: Vec<Vec<u8>> = (0..3u8).map(|i| vec![i; 64]).collect();
        let body = records(&blob, 2, &cells);

        // A shard recorded under another index (or blob) is refused.
        let wrong = records(&blob, 1, &cells);
        assert!(
            shards
                .import(&blob, 2, geometry, once_stream(Bytes::from(wrong)))
                .await
                .is_err()
        );
        assert!(!shards.exists(&blob, 2).await.unwrap());
        // Short bodies too.
        assert!(
            shards
                .import(
                    &blob,
                    2,
                    geometry,
                    once_stream(Bytes::from(body[..100].to_vec()))
                )
                .await
                .is_err()
        );

        let n = shards
            .import(&blob, 2, geometry, once_stream(Bytes::from(body.clone())))
            .await
            .unwrap();
        assert_eq!(n, geometry.file_len());
        assert_eq!(
            shards.verify(&blob, 2, geometry).await.unwrap(),
            ShardHealth::Healthy
        );
        let got = shards.read_cells(&blob, 2, geometry, 1, 2).await.unwrap();
        assert_eq!(
            got,
            vec![Bytes::from(cells[1].clone()), Bytes::from(cells[2].clone())]
        );
        assert_eq!(shards.list().await.unwrap().len(), 1);

        // Flip one bit in stripe 1: that cell fails, the others still read.
        let path = shards.path(&blob, 2);
        let mut raw = fs::read(&path).unwrap();
        raw[geometry.record_len() as usize + 5] ^= 1;
        fs::write(&path, &raw).unwrap();
        assert_eq!(
            shards.verify(&blob, 2, geometry).await.unwrap(),
            ShardHealth::Corrupted { stripe: 1 }
        );
        assert!(shards.read_cells(&blob, 2, geometry, 1, 1).await.is_err());
        assert!(shards.read_cells(&blob, 2, geometry, 0, 1).await.is_ok());
        assert!(
            shards.read_cells(&blob, 2, geometry, 2, 2).await.is_err(),
            "out of range"
        );

        // Quarantine keeps the evidence, twice.
        assert!(shards.quarantine(&blob, 2).await.unwrap());
        assert_eq!(
            shards.verify(&blob, 2, geometry).await.unwrap(),
            ShardHealth::Missing
        );
        shards
            .import(&blob, 2, geometry, once_stream(Bytes::from(body)))
            .await
            .unwrap();
        assert!(shards.quarantine(&blob, 2).await.unwrap());
        assert_eq!(
            fs::read_dir(dir.path().join("quarantine")).unwrap().count(),
            2
        );
        assert!(!shards.quarantine(&blob, 2).await.unwrap());
        shards.delete(&blob, 2).await.unwrap();
    }
}
