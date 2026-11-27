//! [`FsBlobStore`]: the local file-system blob store.

use std::fs;
use std::io::{self, Read};
use std::path::PathBuf;

use async_trait::async_trait;
use storage_checksum::Blake3Hasher;
use storage_core::errors::{Result, StorageError, map_io};
use storage_core::ports::{
    BlobHealth, BlobStore, CapacityReport, ReadRange, StagedBlob, WriteOptions,
};
use storage_core::types::{BlobId, ByteStream, Segment};

use crate::layout::{Layout, sync_dir};
use crate::{reader, writer};

/// How hard the engine works to make acknowledged writes survive a crash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Durability {
    /// fsync file contents and directory entries before acknowledging.
    Strict,
    /// Rely on the OS page cache. Faster; the most recent writes may be
    /// lost (never half-written) on power failure.
    Relaxed,
}

#[derive(Debug, Clone)]
pub struct FsBlobStoreConfig {
    pub root: PathBuf,
    pub durability: Durability,
    /// Chunk size for streaming reads.
    pub read_buffer_size: usize,
    /// Chunks buffered between the network and the disk writer per upload.
    pub write_queue_depth: usize,
    /// Refuse new writes when free space would drop below this many bytes,
    /// keeping head-room for metadata commits and recovery.
    pub min_free_bytes: u64,
}

impl FsBlobStoreConfig {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            durability: Durability::Strict,
            read_buffer_size: 256 * 1024,
            write_queue_depth: 8,
            min_free_bytes: 512 * 1024 * 1024,
        }
    }
}

pub struct FsBlobStore {
    layout: Layout,
    config: FsBlobStoreConfig,
}

impl FsBlobStore {
    /// Open (and initialise if needed) a store rooted at `config.root`.
    pub async fn open(config: FsBlobStoreConfig) -> Result<Self> {
        let layout = Layout::new(config.root.clone());
        let init = layout.clone();
        tokio::task::spawn_blocking(move || init.initialize())
            .await
            .map_err(|e| StorageError::internal(e.to_string()))?
            .map_err(map_io)?;
        Ok(Self { layout, config })
    }

    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    fn strict(&self) -> bool {
        self.config.durability == Durability::Strict
    }

    async fn ensure_capacity(&self, incoming: Option<u64>) -> Result<()> {
        let root = self.layout.root().to_path_buf();
        let available = blocking(move || fs4::available_space(&root)).await?;
        let needed = self
            .config
            .min_free_bytes
            .saturating_add(incoming.unwrap_or(0));
        if available < needed {
            tracing::warn!(available, needed, "refusing write: storage is nearly full");
            return Err(StorageError::InsufficientStorage);
        }
        Ok(())
    }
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

fn remove_if_exists(path: &std::path::Path) -> io::Result<bool> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

#[async_trait]
impl BlobStore for FsBlobStore {
    fn backend_name(&self) -> &'static str {
        "local-fs"
    }

    async fn stage(&self, body: ByteStream, options: WriteOptions) -> Result<StagedBlob> {
        self.ensure_capacity(options.expected_size).await?;
        let blob_id = BlobId::generate();
        let path = self.layout.staging_path(&blob_id);
        writer::stage(
            blob_id,
            path,
            body,
            options,
            self.strict(),
            self.config.write_queue_depth,
        )
        .await
    }

    async fn place(&self, staged: &StagedBlob) -> Result<()> {
        let from = self.layout.staging_path(&staged.blob_id);
        let to = self.layout.blob_path(&staged.blob_id);
        let strict = self.strict();
        blocking(move || {
            let shard = to.parent().expect("blob path has a parent");
            if !shard.exists() {
                fs::create_dir_all(shard)?;
                if strict {
                    sync_dir(shard.parent().expect("shard has a parent"))?;
                }
            }
            // rename(2) is atomic: readers see either nothing or the full blob.
            fs::rename(&from, &to)?;
            if strict {
                sync_dir(shard)?;
            }
            Ok(())
        })
        .await
    }

    async fn discard_staged(&self, blob_id: &BlobId) -> Result<()> {
        let path = self.layout.staging_path(blob_id);
        blocking(move || remove_if_exists(&path).map(|_| ())).await
    }

    async fn open(
        &self,
        segment: &Segment,
        range: Option<ReadRange>,
        verify: bool,
    ) -> Result<ByteStream> {
        reader::open(reader::OpenRequest {
            blob_id: segment.blob_id.clone(),
            path: self.layout.blob_path(&segment.blob_id),
            blob_size: segment.size,
            range,
            verify_blake3: verify.then(|| segment.blake3.clone()),
            buffer_size: self.config.read_buffer_size,
        })
        .await
    }

    async fn delete(&self, blob_id: &BlobId) -> Result<()> {
        let placed = self.layout.blob_path(blob_id);
        let staged = self.layout.staging_path(blob_id);
        blocking(move || {
            remove_if_exists(&placed)?;
            remove_if_exists(&staged)?;
            Ok(())
        })
        .await
    }

    async fn exists(&self, blob_id: &BlobId) -> Result<bool> {
        let path = self.layout.blob_path(blob_id);
        blocking(move || path.try_exists()).await
    }

    async fn verify(
        &self,
        blob_id: &BlobId,
        size: u64,
        expected_blake3: &str,
    ) -> Result<BlobHealth> {
        let path = self.layout.blob_path(blob_id);
        let expected = expected_blake3.to_owned();
        let buffer_size = self.config.read_buffer_size;
        blocking(move || {
            let mut file = match fs::File::open(&path) {
                Ok(file) => file,
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    return Ok(BlobHealth::Missing);
                }
                Err(err) => return Err(err),
            };
            let actual_size = file.metadata()?.len();
            if actual_size != size {
                return Ok(BlobHealth::SizeMismatch {
                    actual: actual_size,
                });
            }
            let mut hasher = Blake3Hasher::new();
            let mut buf = vec![0u8; buffer_size];
            loop {
                let n = file.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
            }
            let actual = hasher.finalize().to_hex().to_string();
            Ok(if actual == expected {
                BlobHealth::Healthy
            } else {
                BlobHealth::Corrupted {
                    actual_blake3: actual,
                }
            })
        })
        .await
    }

    async fn quarantine(&self, blob_id: &BlobId) -> Result<bool> {
        let from = self.layout.blob_path(blob_id);
        let mut to = self.layout.quarantine_path(blob_id);
        let strict = self.strict();
        blocking(move || {
            if !from.try_exists()? {
                return Ok(false);
            }
            // Never overwrite earlier evidence for the same blob.
            if to.try_exists()? {
                let stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis();
                to.set_extension(stamp.to_string());
            }
            fs::rename(&from, &to)?;
            if strict {
                sync_dir(to.parent().expect("quarantine has a parent"))?;
                sync_dir(from.parent().expect("blob path has a parent"))?;
            }
            Ok(true)
        })
        .await
    }

    async fn recover_staging(&self) -> Result<u64> {
        let dir = self.layout.staging_dir();
        blocking(move || {
            let mut removed = 0;
            for entry in fs::read_dir(&dir)? {
                let entry = entry?;
                if entry.file_type()?.is_file() && remove_if_exists(&entry.path())? {
                    removed += 1;
                }
            }
            Ok(removed)
        })
        .await
    }

    async fn capacity(&self) -> Result<CapacityReport> {
        let root = self.layout.root().to_path_buf();
        let stats = blocking(move || fs4::statvfs(&root)).await?;
        Ok(CapacityReport {
            total_bytes: stats.total_space(),
            available_bytes: stats.available_space(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use futures::TryStreamExt;
    use storage_core::types::ChecksumAlgorithm;
    use storage_core::types::stream::once_stream;

    fn options(expected: Option<u64>) -> WriteOptions {
        WriteOptions {
            expected_size: expected,
            max_size: 1 << 30,
            compute_md5: true,
            compute_sha256: true,
            checksum: Some(ChecksumAlgorithm::Crc32),
        }
    }

    async fn store(dir: &tempfile::TempDir) -> FsBlobStore {
        let mut config = FsBlobStoreConfig::new(dir.path());
        config.min_free_bytes = 0;
        FsBlobStore::open(config).await.unwrap()
    }

    fn chunked(parts: Vec<&'static [u8]>) -> ByteStream {
        Box::pin(futures::stream::iter(
            parts.into_iter().map(|p| Ok(Bytes::from_static(p))),
        ))
    }

    #[tokio::test]
    async fn stage_place_read_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(&dir).await;
        let staged = store
            .stage(chunked(vec![b"hello ", b"world"]), options(Some(11)))
            .await
            .unwrap();
        assert_eq!(staged.size, 11);
        assert_eq!(
            hex::encode(staged.md5.unwrap()),
            "5eb63bbbe01eeed093cb22bb8f5acdc3"
        );
        assert_eq!(staged.blake3, storage_checksum::blake3_hex(b"hello world"));
        assert_eq!(staged.checksum.as_ref().unwrap().value, "DUoRhQ==");

        store.place(&staged).await.unwrap();
        assert!(store.exists(&staged.blob_id).await.unwrap());
        let segment = Segment {
            blob_id: staged.blob_id.clone(),
            size: staged.size,
            blake3: staged.blake3.clone(),
            health: storage_core::types::BlobHealthState::Healthy,
        };
        let whole: Vec<Bytes> = store
            .open(&segment, None, true)
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(whole.concat(), b"hello world");

        let part: Vec<Bytes> = store
            .open(
                &segment,
                Some(ReadRange {
                    offset: 6,
                    length: 5,
                }),
                true,
            )
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(part.concat(), b"world");
        assert_eq!(
            store
                .verify(&staged.blob_id, 11, &staged.blake3)
                .await
                .unwrap(),
            BlobHealth::Healthy
        );
    }

    #[tokio::test]
    async fn short_body_is_rejected_and_cleaned_up() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(&dir).await;
        let err = store
            .stage(once_stream(Bytes::from_static(b"abc")), options(Some(10)))
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            StorageError::IncompleteBody {
                expected: 10,
                received: 3
            }
        ));
        assert_eq!(
            fs::read_dir(store.layout().staging_dir()).unwrap().count(),
            0
        );
    }

    #[tokio::test]
    async fn body_error_aborts_write() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(&dir).await;
        let body: ByteStream = Box::pin(futures::stream::iter(vec![
            Ok(Bytes::from_static(b"partial")),
            Err(StorageError::Body("client disconnected".into())),
        ]));
        let err = store.stage(body, options(None)).await.unwrap_err();
        assert!(matches!(err, StorageError::Body(_)));
        assert_eq!(
            fs::read_dir(store.layout().staging_dir()).unwrap().count(),
            0
        );
    }

    #[tokio::test]
    async fn oversize_body_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(&dir).await;
        let mut opts = options(None);
        opts.max_size = 4;
        let err = store
            .stage(once_stream(Bytes::from_static(b"too large")), opts)
            .await
            .unwrap_err();
        assert!(matches!(err, StorageError::EntityTooLarge { max: 4 }));
    }

    #[tokio::test]
    async fn corruption_is_detected_on_read_and_verify() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(&dir).await;
        let staged = store
            .stage(
                once_stream(Bytes::from_static(b"precious data")),
                options(None),
            )
            .await
            .unwrap();
        store.place(&staged).await.unwrap();
        // Flip one byte behind the engine's back.
        let path = store.layout().blob_path(&staged.blob_id);
        let mut bytes = fs::read(&path).unwrap();
        bytes[0] ^= 0xff;
        fs::write(&path, bytes).unwrap();

        let segment = Segment {
            blob_id: staged.blob_id.clone(),
            size: staged.size,
            blake3: staged.blake3.clone(),
            health: storage_core::types::BlobHealthState::Healthy,
        };
        let result: Result<Vec<Bytes>> = store
            .open(&segment, None, true)
            .await
            .unwrap()
            .try_collect()
            .await;
        assert!(matches!(result, Err(StorageError::Integrity { .. })));
        assert!(matches!(
            store
                .verify(&staged.blob_id, staged.size, &staged.blake3)
                .await
                .unwrap(),
            BlobHealth::Corrupted { .. }
        ));

        // Quarantine moves the evidence out of the serving tree.
        assert!(store.quarantine(&staged.blob_id).await.unwrap());
        assert!(!path.exists());
        assert!(store.layout().quarantine_path(&staged.blob_id).exists());
        assert_eq!(
            store
                .verify(&staged.blob_id, staged.size, &staged.blake3)
                .await
                .unwrap(),
            BlobHealth::Missing
        );
        // Idempotent; a second copy never overwrites the first.
        assert!(!store.quarantine(&staged.blob_id).await.unwrap());
    }

    #[tokio::test]
    async fn recovery_clears_staging() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(&dir).await;
        fs::write(store.layout().staging_dir().join("leftover.tmp"), b"x").unwrap();
        assert_eq!(store.recover_staging().await.unwrap(), 1);
        assert_eq!(store.recover_staging().await.unwrap(), 0);
    }
}
