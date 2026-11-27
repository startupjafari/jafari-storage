//! Streaming reader with optional end-to-end verification.

use std::io::SeekFrom;
use std::path::PathBuf;
use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use futures::Stream;
use storage_checksum::Blake3Hasher;
use storage_core::errors::{Result, StorageError, map_io};
use storage_core::ports::ReadRange;
use storage_core::types::{BlobId, ByteStream};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;

type Inner = ReaderStream<tokio::io::Take<tokio::fs::File>>;

/// Wraps a file stream and checks, at end of stream, that exactly the expected
/// number of bytes was produced and (optionally) that the BLAKE3 digest matches.
/// A mismatch surfaces as a stream error, which aborts the HTTP response
/// instead of silently serving corrupted bytes.
struct VerifiedStream {
    inner: Inner,
    blob_id: BlobId,
    expected_len: u64,
    produced: u64,
    hasher: Option<(Blake3Hasher, String)>,
    done: bool,
}

impl Stream for VerifiedStream {
    type Item = Result<Bytes, StorageError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.done {
            return Poll::Ready(None);
        }
        match Pin::new(&mut self.inner).poll_next(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Some(Ok(chunk))) => {
                self.produced += chunk.len() as u64;
                if let Some((hasher, _)) = self.hasher.as_mut() {
                    hasher.update(&chunk);
                }
                Poll::Ready(Some(Ok(chunk)))
            }
            Poll::Ready(Some(Err(err))) => {
                self.done = true;
                Poll::Ready(Some(Err(map_io(err))))
            }
            Poll::Ready(None) => {
                self.done = true;
                if self.produced != self.expected_len {
                    let detail = format!(
                        "blob is truncated: read {} of {} bytes",
                        self.produced, self.expected_len
                    );
                    tracing::error!(blob_id = %self.blob_id, %detail, "integrity violation");
                    return Poll::Ready(Some(Err(StorageError::Integrity {
                        blob_id: self.blob_id.to_string(),
                        detail,
                    })));
                }
                if let Some((hasher, expected)) = self.hasher.take() {
                    let actual = hasher.finalize().to_hex().to_string();
                    if actual != expected {
                        tracing::error!(
                            blob_id = %self.blob_id,
                            %expected,
                            %actual,
                            "integrity violation: content hash mismatch"
                        );
                        return Poll::Ready(Some(Err(StorageError::Integrity {
                            blob_id: self.blob_id.to_string(),
                            detail: "content hash mismatch".into(),
                        })));
                    }
                }
                Poll::Ready(None)
            }
        }
    }
}

pub(crate) struct OpenRequest {
    pub blob_id: BlobId,
    pub path: PathBuf,
    pub blob_size: u64,
    pub range: Option<ReadRange>,
    /// Expected BLAKE3 when the whole blob is read and verification is on.
    pub verify_blake3: Option<String>,
    pub buffer_size: usize,
}

pub(crate) async fn open(request: OpenRequest) -> Result<ByteStream> {
    let OpenRequest {
        blob_id,
        path,
        blob_size,
        range,
        verify_blake3,
        buffer_size,
    } = request;
    let mut file = match tokio::fs::File::open(&path).await {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            tracing::error!(%blob_id, "integrity violation: blob is missing");
            return Err(StorageError::Integrity {
                blob_id: blob_id.to_string(),
                detail: "blob file is missing".into(),
            });
        }
        Err(err) => return Err(map_io(err)),
    };
    let on_disk = file.metadata().await.map_err(map_io)?.len();
    if on_disk != blob_size {
        tracing::error!(%blob_id, on_disk, blob_size, "integrity violation: size mismatch");
        return Err(StorageError::Integrity {
            blob_id: blob_id.to_string(),
            detail: format!("blob has {on_disk} bytes on disk, expected {blob_size}"),
        });
    }
    let (offset, length) = match range {
        Some(r) => {
            if r.offset.saturating_add(r.length) > blob_size {
                return Err(StorageError::internal("read range exceeds blob size"));
            }
            (r.offset, r.length)
        }
        None => (0, blob_size),
    };
    if offset > 0 {
        file.seek(SeekFrom::Start(offset)).await.map_err(map_io)?;
    }
    let whole = range.is_none();
    let stream = VerifiedStream {
        inner: ReaderStream::with_capacity(file.take(length), buffer_size),
        blob_id,
        expected_len: length,
        produced: 0,
        hasher: verify_blake3
            .filter(|_| whole)
            .map(|expected| (Blake3Hasher::new(), expected)),
        done: false,
    };
    Ok(Box::pin(stream))
}

pub(crate) struct FramedOpen {
    pub blob_id: BlobId,
    pub path: PathBuf,
    pub blob_size: u64,
    pub range: Option<ReadRange>,
    pub verify_blake3: Option<String>,
    pub key: Option<[u8; 32]>,
}

fn integrity(blob_id: &BlobId, detail: impl Into<String>) -> StorageError {
    let detail = detail.into();
    tracing::error!(%blob_id, %detail, "integrity violation");
    StorageError::Integrity {
        blob_id: blob_id.to_string(),
        detail,
    }
}

/// Stream a framed blob: a blocking thread decodes the needed blocks and
/// hands them over a small bounded channel (back-pressure; a dropped
/// consumer stops the thread).
pub(crate) async fn open_framed(request: FramedOpen) -> Result<ByteStream> {
    let FramedOpen {
        blob_id,
        path,
        blob_size,
        range,
        verify_blake3,
        key,
    } = request;
    let file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(integrity(&blob_id, "blob file is missing"));
        }
        Err(err) => return Err(map_io(err)),
    };
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Result<Bytes, StorageError>>(4);
    tokio::task::spawn_blocking(move || {
        let fail = |detail: String| {
            let _ = tx.blocking_send(Err(integrity(&blob_id, detail)));
        };
        let cipher = key.map(|k| crate::framed::Cipher::new(&k, blob_id.clone()));
        let mut reader = match crate::framed::FramedReader::open(file, cipher) {
            Ok(reader) => reader,
            Err(err) => return fail(err.to_string()),
        };
        if reader.plaintext_size != blob_size {
            return fail(format!(
                "blob holds {} bytes, expected {blob_size}",
                reader.plaintext_size
            ));
        }
        let (offset, length) = match range {
            Some(r) if r.offset.saturating_add(r.length) <= blob_size => (r.offset, r.length),
            Some(_) => {
                let _ =
                    tx.blocking_send(Err(StorageError::internal("read range exceeds blob size")));
                return;
            }
            None => (0, blob_size),
        };
        let mut hasher = verify_blake3
            .filter(|_| range.is_none())
            .map(|expected| (Blake3Hasher::new(), expected));
        let result = reader.read_range(offset, length, |piece| {
            if let Some((h, _)) = hasher.as_mut() {
                h.update(&piece);
            }
            tx.blocking_send(Ok(Bytes::from(piece))).is_ok()
        });
        if let Err(err) = result {
            return fail(err.to_string());
        }
        if let Some((h, expected)) = hasher
            && h.finalize().to_hex().to_string() != expected
        {
            fail("content hash mismatch".into());
        }
    });
    let stream = futures::stream::poll_fn(move |cx| rx.poll_recv(cx));
    Ok(Box::pin(stream))
}

/// Decode a framed blob end to end; returns (size, BLAKE3) or the reason
/// it cannot be read.
pub(crate) fn digest_framed(
    path: &std::path::Path,
    blob_id: &BlobId,
    key: Option<[u8; 32]>,
) -> std::io::Result<Result<(u64, String), String>> {
    let file = std::fs::File::open(path)?;
    let cipher = key.map(|k| crate::framed::Cipher::new(&k, blob_id.clone()));
    let mut reader = match crate::framed::FramedReader::open(file, cipher) {
        Ok(reader) => reader,
        Err(err) if err.kind() == std::io::ErrorKind::InvalidData => {
            return Ok(Err(err.to_string()));
        }
        Err(err) => return Err(err),
    };
    let size = reader.plaintext_size;
    let mut hasher = Blake3Hasher::new();
    match reader.read_range(0, size, |piece| {
        hasher.update(&piece);
        true
    }) {
        Ok(()) => Ok(Ok((size, hasher.finalize().to_hex().to_string()))),
        Err(err) if err.kind() == std::io::ErrorKind::InvalidData => Ok(Err(err.to_string())),
        Err(err) => Err(err),
    }
}
