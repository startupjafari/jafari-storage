//! [`FsBlobStore`]: the local file-system blob store.

use std::fs;
use std::io::{self, Read};
use std::path::PathBuf;

use async_trait::async_trait;
use futures::TryStreamExt;
use storage_checksum::Blake3Hasher;
use storage_core::errors::{Result, StorageError, map_io};
use storage_core::ports::{
    BlobHealth, BlobStore, CapacityReport, KeyProvider, ReadRange, StagedBlob, WriteOptions,
};
use storage_core::types::{BlobFormat, BlobId, ByteStream, Segment};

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

#[derive(Clone)]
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
    /// zstd for compressible content (framed layout).
    pub compression: Option<crate::framed::Compression>,
    /// Plaintext bytes per framed block.
    pub block_size: usize,
    /// Envelope encryption at rest: every new blob gets its own data key,
    /// wrapped by this provider's current KEK.
    pub keys: Option<std::sync::Arc<dyn KeyProvider>>,
    /// Encrypt new blobs (`keys` alone only reads encrypted ones).
    pub encrypt: bool,
}

impl std::fmt::Debug for FsBlobStoreConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FsBlobStoreConfig")
            .field("root", &self.root)
            .field("durability", &self.durability)
            .field("compression", &self.compression)
            .field("encrypted", &self.keys.is_some())
            .finish_non_exhaustive()
    }
}

impl FsBlobStoreConfig {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            durability: Durability::Strict,
            read_buffer_size: 256 * 1024,
            write_queue_depth: 8,
            min_free_bytes: 512 * 1024 * 1024,
            compression: None,
            block_size: 256 * 1024,
            keys: None,
            encrypt: false,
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

    /// This node's shard files (erasure-coded blobs).
    pub fn shards(&self) -> crate::shards::ShardStore {
        crate::shards::ShardStore::new(
            self.layout.shards_dir(),
            self.layout.staging_dir(),
            self.layout.quarantine_dir(),
            self.strict(),
        )
    }

    fn strict(&self) -> bool {
        self.config.durability == Durability::Strict
    }

    /// The data key of an encrypted segment.
    async fn data_key(&self, segment: &Segment) -> Result<Option<[u8; 32]>> {
        let Some(wrapped) = &segment.key else {
            return Ok(None);
        };
        let keys = self
            .config
            .keys
            .as_ref()
            .ok_or_else(|| StorageError::Integrity {
                blob_id: segment.blob_id.to_string(),
                detail: format!(
                    "blob is encrypted with {} but no key provider is configured",
                    wrapped.key_id
                ),
            })?;
        keys.unwrap(wrapped, segment.blob_id.as_str().as_bytes())
            .await
            .map(Some)
    }

    /// Stream a blob stored at `path` (a placed blob, or a copy fetched into
    /// a cache) exactly like [`BlobStore::open`].
    pub async fn open_file(
        &self,
        path: PathBuf,
        segment: &Segment,
        range: Option<ReadRange>,
        verify: bool,
    ) -> Result<ByteStream> {
        if segment.format == BlobFormat::Framed {
            return reader::open_framed(reader::FramedOpen {
                blob_id: segment.blob_id.clone(),
                path,
                blob_size: segment.size,
                range,
                verify_blake3: verify.then(|| segment.blake3.clone()),
                key: self.data_key(segment).await?,
            })
            .await;
        }
        reader::open(reader::OpenRequest {
            blob_id: segment.blob_id.clone(),
            path,
            blob_size: segment.size,
            range,
            verify_blake3: verify.then(|| segment.blake3.clone()),
            buffer_size: self.config.read_buffer_size,
        })
        .await
    }

    /// Stream a blob whose stored bytes (`stored_len` of them) are read
    /// from `source` rather than a local file — e.g. reconstructed from
    /// the shards of an erasure-coded blob. Same semantics as
    /// [`BlobStore::open`]: framed blobs are decoded (and decrypted), only
    /// the parts a range needs are read, whole reads are verified when
    /// `verify` is set. The source is read on a blocking thread.
    pub async fn open_source<R>(
        &self,
        source: R,
        stored_len: u64,
        segment: &Segment,
        range: Option<ReadRange>,
        verify: bool,
    ) -> Result<ByteStream>
    where
        R: Read + std::io::Seek + Send + 'static,
    {
        let key = self.data_key(segment).await?;
        Ok(reader::open_source(
            source,
            stored_len,
            segment.format == BlobFormat::Framed,
            reader::FramedOpen {
                blob_id: segment.blob_id.clone(),
                path: PathBuf::new(),
                blob_size: segment.size,
                range,
                verify_blake3: verify.then(|| segment.blake3.clone()),
                key,
            },
            self.config.read_buffer_size,
        ))
    }

    /// Verify the blob stored at `path` end to end (decoding framed blobs).
    pub async fn verify_file(&self, path: PathBuf, segment: &Segment) -> Result<BlobHealth> {
        let size = segment.size;
        let expected = segment.blake3.clone();
        if segment.format == BlobFormat::Framed {
            if !path.try_exists().map_err(map_io)? {
                return Ok(BlobHealth::Missing);
            }
            let key = match self.data_key(segment).await {
                Ok(key) => key,
                // An unwrappable key makes the blob unreadable.
                Err(err) => {
                    return Ok(BlobHealth::Corrupted {
                        actual_blake3: format!("unreadable: {err}"),
                    });
                }
            };
            let id = segment.blob_id.clone();
            return blocking(move || {
                Ok(match reader::digest_framed(&path, &id, key)? {
                    Err(reason) => BlobHealth::Corrupted {
                        actual_blake3: format!("unreadable: {reason}"),
                    },
                    Ok((actual, _)) if actual != size => BlobHealth::SizeMismatch { actual },
                    Ok((_, digest)) if digest == expected => BlobHealth::Healthy,
                    Ok((_, digest)) => BlobHealth::Corrupted {
                        actual_blake3: digest,
                    },
                })
            })
            .await;
        }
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

    /// The stored bytes of a placed blob (as on disk: compressed and/or
    /// encrypted), for replication. `None` when there is no local copy.
    pub async fn stored(&self, blob_id: &BlobId) -> Result<Option<(u64, ByteStream)>> {
        let path = self.layout.blob_path(blob_id);
        let file = match tokio::fs::File::open(&path).await {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(map_io(err)),
        };
        let len = file.metadata().await.map_err(map_io)?.len();
        let stream =
            tokio_util::io::ReaderStream::with_capacity(file, self.config.read_buffer_size)
                .map_err(map_io);
        Ok(Some((len, Box::pin(stream))))
    }

    /// Place a copy of a blob received in stored form (from a peer, a
    /// backend or a cache). The bytes are written to staging, verified end
    /// to end against `segment` and only then placed; a copy that does not
    /// verify is discarded. Returns the stored size. Idempotent: an existing
    /// healthy local copy is kept.
    pub async fn import(&self, segment: &Segment, body: ByteStream) -> Result<u64> {
        if let BlobHealth::Healthy = BlobStore::verify(self, segment).await? {
            let path = self.layout.blob_path(&segment.blob_id);
            return blocking(move || Ok(fs::metadata(path)?.len())).await;
        }
        self.ensure_capacity(None).await?;
        // A distinct staging name: a local write of the same id cannot exist
        // (ids are random), but concurrent imports of one blob can.
        let mut nonce = [0u8; 4];
        getrandom::fill(&mut nonce).map_err(|e| StorageError::internal(e.to_string()))?;
        let staging = self.layout.staging_dir().join(format!(
            "{}.import-{}.tmp",
            segment.blob_id,
            u32::from_le_bytes(nonce)
        ));
        let written = crate::files::write_stream(&staging, body, self.strict(), None).await;
        let written = match written {
            Ok(n) => n,
            Err(err) => {
                let _ = blocking({
                    let staging = staging.clone();
                    move || remove_if_exists(&staging)
                })
                .await;
                return Err(err);
            }
        };
        let health = self.verify_file(staging.clone(), segment).await;
        if !matches!(health, Ok(BlobHealth::Healthy)) {
            let _ = blocking({
                let staging = staging.clone();
                move || remove_if_exists(&staging)
            })
            .await;
            return Err(StorageError::Integrity {
                blob_id: segment.blob_id.to_string(),
                detail: format!("imported copy does not verify: {health:?}"),
            });
        }
        let to = self.layout.blob_path(&segment.blob_id);
        let strict = self.strict();
        blocking(move || {
            let shard = to.parent().expect("blob path has a parent");
            fs::create_dir_all(shard)?;
            fs::rename(&staging, &to)?;
            if strict {
                sync_dir(shard)?;
            }
            Ok(())
        })
        .await?;
        Ok(written)
    }

    /// Every placed blob on this node with its modification time (for the
    /// orphan sweep). Files that are not named like blobs are ignored.
    pub async fn local_blobs(&self) -> Result<Vec<(BlobId, std::time::SystemTime)>> {
        let dir = self.layout.blobs_dir();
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
                        if let Some(id) = name.to_str().and_then(BlobId::parse) {
                            out.push((id, f.metadata()?.modified()?));
                        }
                    }
                }
            }
            Ok(out)
        })
        .await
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
        let compress = self.config.compression.filter(|_| options.compressible);
        let encrypt = self.config.encrypt && self.config.keys.is_some();
        let framed = if compress.is_some() || encrypt {
            let key = match self.config.keys.as_ref().filter(|_| encrypt) {
                Some(keys) => {
                    let mut data_key = [0u8; 32];
                    getrandom::fill(&mut data_key)
                        .map_err(|e| StorageError::internal(format!("no randomness: {e}")))?;
                    let wrapped = keys.wrap(&data_key, blob_id.as_str().as_bytes()).await?;
                    Some((data_key, wrapped))
                }
                None => None,
            };
            Some(writer::FramedSpec {
                block_size: self.config.block_size.max(4096),
                compression: compress,
                key,
            })
        } else {
            None
        };
        writer::stage(
            blob_id,
            path,
            body,
            options,
            self.strict(),
            self.config.write_queue_depth,
            writer::Layout { framed },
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
        self.open_file(
            self.layout.blob_path(&segment.blob_id),
            segment,
            range,
            verify,
        )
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

    async fn verify(&self, segment: &Segment) -> Result<BlobHealth> {
        self.verify_file(self.layout.blob_path(&segment.blob_id), segment)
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
    use async_trait::async_trait;
    use bytes::Bytes;
    use storage_core::types::ChecksumAlgorithm;
    use storage_core::types::stream::once_stream;

    fn options(expected: Option<u64>) -> WriteOptions {
        WriteOptions {
            expected_size: expected,
            max_size: 1 << 30,
            compute_md5: true,
            compute_sha256: true,
            checksum: Some(ChecksumAlgorithm::Crc32),
            compressible: true,
            storage_class: None,
        }
    }

    fn segment_of(staged: &StagedBlob) -> Segment {
        Segment {
            blob_id: staged.blob_id.clone(),
            size: staged.size,
            blake3: staged.blake3.clone(),
            health: storage_core::types::BlobHealthState::Healthy,
            format: staged.format,
            key: staged.key.clone(),
        }
    }

    /// A fixed-KEK provider for tests.
    struct TestKeys;

    #[async_trait]
    impl KeyProvider for TestKeys {
        fn name(&self) -> &'static str {
            "test"
        }
        async fn current_key_id(&self) -> Result<String> {
            Ok("test:1".into())
        }
        async fn wrap(
            &self,
            data_key: &[u8; 32],
            aad: &[u8],
        ) -> Result<storage_core::types::WrappedKey> {
            let mut wrapped = data_key.to_vec();
            wrapped
                .iter_mut()
                .zip(aad.iter().cycle())
                .for_each(|(b, a)| *b ^= a);
            Ok(storage_core::types::WrappedKey {
                key_id: "test:1".into(),
                wrapped,
            })
        }
        async fn unwrap(
            &self,
            key: &storage_core::types::WrappedKey,
            aad: &[u8],
        ) -> Result<[u8; 32]> {
            let mut out: [u8; 32] = key.wrapped.as_slice().try_into().unwrap();
            out.iter_mut()
                .zip(aad.iter().cycle())
                .for_each(|(b, a)| *b ^= a);
            Ok(out)
        }
        async fn rotate(&self) -> Result<String> {
            Ok("test:1".into())
        }
    }

    #[tokio::test]
    async fn framed_blobs_compress_encrypt_and_serve_ranges() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = FsBlobStoreConfig::new(dir.path());
        config.min_free_bytes = 0;
        config.block_size = 4096;
        config.compression = Some(crate::framed::Compression {
            level: 3,
            min_ratio: 0.9,
        });
        config.keys = Some(std::sync::Arc::new(TestKeys));
        config.encrypt = true;
        let store = FsBlobStore::open(config).await.unwrap();
        let text: Vec<u8> = (0..50_000u32)
            .flat_map(|i| format!("line {i}\n").into_bytes())
            .collect();
        let staged = store
            .stage(
                once_stream(Bytes::from(text.clone())),
                options(Some(text.len() as u64)),
            )
            .await
            .unwrap();
        assert_eq!(staged.format, BlobFormat::Framed);
        assert!(staged.key.is_some());
        assert!(
            staged.stored_size < staged.size / 2,
            "{} vs {}",
            staged.stored_size,
            staged.size
        );
        assert_eq!(staged.blake3, storage_checksum::blake3_hex(&text));
        store.place(&staged).await.unwrap();
        let on_disk = fs::read(store.layout().blob_path(&staged.blob_id)).unwrap();
        assert!(
            !on_disk.windows(9).any(|w| w == b"line 1234"),
            "plaintext must not be on disk"
        );

        let segment = segment_of(&staged);
        let whole: Vec<Bytes> = store
            .open(&segment, None, true)
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(whole.concat(), text);

        // The same bytes from any seekable source (erasure-coded blobs).
        let len = on_disk.len() as u64;
        let read_source = |range, verify, bytes: Vec<u8>| {
            let store = &store;
            let segment = &segment;
            async move {
                let parts: Vec<Bytes> = store
                    .open_source(std::io::Cursor::new(bytes), len, segment, range, verify)
                    .await
                    .unwrap()
                    .try_collect()
                    .await?;
                Ok::<_, StorageError>(parts.concat())
            }
        };
        assert_eq!(
            read_source(None, true, on_disk.clone()).await.unwrap(),
            text
        );
        let range = ReadRange {
            offset: 123_456,
            length: 7_000,
        };
        assert_eq!(
            read_source(Some(range), false, on_disk.clone())
                .await
                .unwrap(),
            &text[123_456..130_456]
        );
        let mut tampered = on_disk.clone();
        tampered[100] ^= 1;
        assert!(read_source(None, true, tampered).await.is_err());
        let part: Vec<Bytes> = store
            .open(
                &segment,
                Some(ReadRange {
                    offset: 10_000,
                    length: 9_000,
                }),
                false,
            )
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(part.concat(), &text[10_000..19_000]);
        assert_eq!(store.verify(&segment).await.unwrap(), BlobHealth::Healthy);

        // Tampering with one byte is caught by the scrubber and by reads.
        let path = store.layout().blob_path(&staged.blob_id);
        let mut bytes = fs::read(&path).unwrap();
        bytes[100] ^= 1;
        fs::write(&path, bytes).unwrap();
        assert!(matches!(
            store.verify(&segment).await.unwrap(),
            BlobHealth::Corrupted { .. }
        ));
        let read: Result<Vec<Bytes>> = store
            .open(&segment, None, true)
            .await
            .unwrap()
            .try_collect()
            .await;
        assert!(matches!(read, Err(StorageError::Integrity { .. })));
    }

    #[tokio::test]
    async fn stored_copies_import_only_when_they_verify() {
        let source_dir = tempfile::tempdir().unwrap();
        let target_dir = tempfile::tempdir().unwrap();
        let framed = |dir: &tempfile::TempDir| {
            let mut config = FsBlobStoreConfig::new(dir.path());
            config.min_free_bytes = 0;
            config.block_size = 4096;
            config.compression = Some(crate::framed::Compression {
                level: 3,
                min_ratio: 0.9,
            });
            config.keys = Some(std::sync::Arc::new(TestKeys));
            config.encrypt = true;
            config
        };
        let source = FsBlobStore::open(framed(&source_dir)).await.unwrap();
        let target = FsBlobStore::open(framed(&target_dir)).await.unwrap();
        let text: Vec<u8> = (0..20_000u32)
            .flat_map(|i| format!("row {i}\n").into_bytes())
            .collect();
        let staged = source
            .stage(once_stream(Bytes::from(text.clone())), options(None))
            .await
            .unwrap();
        source.place(&staged).await.unwrap();
        let segment = segment_of(&staged);

        // A faithful copy of the stored bytes imports and reads back.
        let (len, stream) = source.stored(&staged.blob_id).await.unwrap().unwrap();
        assert_eq!(len, staged.stored_size);
        assert_eq!(target.import(&segment, stream).await.unwrap(), len);
        let back: Vec<Bytes> = target
            .open(&segment, None, true)
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(back.concat(), text);
        // Idempotent.
        let (_, stream) = source.stored(&staged.blob_id).await.unwrap().unwrap();
        target.import(&segment, stream).await.unwrap();
        assert_eq!(target.local_blobs().await.unwrap().len(), 1);

        // A tampered copy is refused and leaves nothing behind.
        let mut bytes = fs::read(source.layout().blob_path(&staged.blob_id)).unwrap();
        bytes[100] ^= 1;
        let other = tempfile::tempdir().unwrap();
        let third = FsBlobStore::open(framed(&other)).await.unwrap();
        let err = third
            .import(&segment, once_stream(Bytes::from(bytes)))
            .await
            .unwrap_err();
        assert!(matches!(err, StorageError::Integrity { .. }), "{err:?}");
        assert!(!third.exists(&staged.blob_id).await.unwrap());
        assert_eq!(
            fs::read_dir(third.layout().staging_dir()).unwrap().count(),
            0
        );
        assert!(source.stored(&BlobId::generate()).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn media_stays_raw_without_encryption() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = FsBlobStoreConfig::new(dir.path());
        config.min_free_bytes = 0;
        config.compression = Some(crate::framed::Compression {
            level: 3,
            min_ratio: 0.9,
        });
        let store = FsBlobStore::open(config).await.unwrap();
        let mut opts = options(None);
        opts.compressible = false;
        let staged = store
            .stage(once_stream(Bytes::from_static(b"jpeg")), opts)
            .await
            .unwrap();
        assert_eq!(staged.format, BlobFormat::Raw);
        assert_eq!(staged.stored_size, 4);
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
            format: staged.format,
            key: staged.key.clone(),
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

        // Raw blobs from a seekable source: ranges, verification.
        let source = |bytes: &'static [u8]| std::io::Cursor::new(bytes.to_vec());
        let read: Vec<Bytes> = store
            .open_source(source(b"hello world"), 11, &segment, None, true)
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(read.concat(), b"hello world");
        let range = Some(ReadRange {
            offset: 2,
            length: 7,
        });
        let read: Vec<Bytes> = store
            .open_source(source(b"hello world"), 11, &segment, range, true)
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(read.concat(), b"llo wor");
        let bad: Result<Vec<Bytes>> = store
            .open_source(source(b"hello wOrld"), 11, &segment, None, true)
            .await
            .unwrap()
            .try_collect()
            .await;
        assert!(bad.is_err(), "digest mismatch fails the stream");

        assert_eq!(
            store.verify(&segment_of(&staged)).await.unwrap(),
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
            format: staged.format,
            key: staged.key.clone(),
        };
        let result: Result<Vec<Bytes>> = store
            .open(&segment, None, true)
            .await
            .unwrap()
            .try_collect()
            .await;
        assert!(matches!(result, Err(StorageError::Integrity { .. })));
        assert!(matches!(
            store.verify(&segment_of(&staged)).await.unwrap(),
            BlobHealth::Corrupted { .. }
        ));

        // Quarantine moves the evidence out of the serving tree.
        assert!(store.quarantine(&staged.blob_id).await.unwrap());
        assert!(!path.exists());
        assert!(store.layout().quarantine_path(&staged.blob_id).exists());
        assert_eq!(
            store.verify(&segment_of(&staged)).await.unwrap(),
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
