//! Streaming staging writer.
//!
//! The async side pulls chunks from the request body and hands them to a
//! dedicated blocking thread through a small bounded channel. The blocking
//! thread writes and hashes; the async runtime never blocks on disk I/O or
//! hashing, and the bounded channel propagates disk back-pressure all the way
//! to the client socket. Memory use per upload is `queue_depth × chunk size`.

use std::fs::{self, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::PathBuf;

use bytes::Bytes;
use futures::StreamExt;
use storage_checksum::{Blake3Hasher, ChecksumHasher, DigestExt, Md5Hasher, Sha256Hasher};
use storage_core::errors::{Result, StorageError, map_io};
use storage_core::ports::{StagedBlob, WriteOptions};
use storage_core::types::{BlobFormat, BlobId, ByteStream, ObjectChecksum, WrappedKey};

use crate::framed::{Cipher, Compression, FramedWriter};

/// How a staged blob is laid out on disk.
pub(crate) struct Layout {
    /// `None`: raw bytes.
    pub framed: Option<FramedSpec>,
}

pub(crate) struct FramedSpec {
    pub block_size: usize,
    pub compression: Option<Compression>,
    /// Data key and its wrapped form.
    pub key: Option<([u8; 32], WrappedKey)>,
}
use tokio::sync::mpsc;

const WRITE_BUFFER: usize = 256 * 1024;

enum Message {
    Data(Bytes),
    /// Sent only after the whole body was received and validated. A writer that
    /// sees its channel close without `Finish` treats the upload as aborted and
    /// skips the (expensive) fsync.
    Finish,
}

struct Digests {
    size: u64,
    stored: u64,
    blake3: String,
    md5: Option<[u8; 16]>,
    sha256: Option<[u8; 32]>,
    checksum: Option<ObjectChecksum>,
}

enum PumpError {
    Body(StorageError),
    WriterGone,
}

pub(crate) async fn stage(
    blob_id: BlobId,
    path: PathBuf,
    mut body: ByteStream,
    options: WriteOptions,
    sync: bool,
    queue_depth: usize,
    layout: Layout,
) -> Result<StagedBlob> {
    let (tx, rx) = mpsc::channel(queue_depth.max(1));
    let writer_options = options.clone();
    let writer_path = path.clone();
    let format = if layout.framed.is_some() {
        BlobFormat::Framed
    } else {
        BlobFormat::Raw
    };
    let wrapped = layout
        .framed
        .as_ref()
        .and_then(|f| f.key.as_ref().map(|(_, w)| w.clone()));
    let writer_id = blob_id.clone();
    let writer = tokio::task::spawn_blocking(move || {
        write_blocking(writer_path, rx, &writer_options, sync, layout, writer_id)
    });

    let pump = async {
        let mut received: u64 = 0;
        while let Some(chunk) = body.next().await {
            let chunk = chunk.map_err(PumpError::Body)?;
            received += chunk.len() as u64;
            if received > options.max_size {
                return Err(PumpError::Body(StorageError::EntityTooLarge {
                    max: options.max_size,
                }));
            }
            if let Some(expected) = options.expected_size
                && received > expected
            {
                return Err(PumpError::Body(StorageError::MalformedBody(format!(
                    "received more than the {expected} bytes declared"
                ))));
            }
            if chunk.is_empty() {
                continue;
            }
            tx.send(Message::Data(chunk))
                .await
                .map_err(|_| PumpError::WriterGone)?;
        }
        if let Some(expected) = options.expected_size
            && received != expected
        {
            return Err(PumpError::Body(StorageError::IncompleteBody {
                expected,
                received,
            }));
        }
        tx.send(Message::Finish)
            .await
            .map_err(|_| PumpError::WriterGone)
    }
    .await;
    drop(tx);

    let written = writer
        .await
        .map_err(|err| StorageError::internal(format!("staging writer panicked: {err}")))?;

    let outcome = match (pump, written) {
        (Ok(()), Ok(digests)) => Ok(digests),
        (Err(PumpError::WriterGone), Err(err)) | (Ok(()), Err(err)) => Err(err),
        (Err(PumpError::WriterGone), Ok(_)) => Err(StorageError::internal(
            "staging writer stopped unexpectedly",
        )),
        (Err(PumpError::Body(err)), _) => Err(err),
    };
    match outcome {
        Ok(d) => Ok(StagedBlob {
            blob_id,
            size: d.size,
            blake3: d.blake3,
            md5: d.md5,
            sha256: d.sha256,
            checksum: d.checksum,
            format,
            key: wrapped,
            stored_size: d.stored,
            storage_class: options.storage_class.clone(),
        }),
        Err(err) => {
            remove_quietly(path).await;
            Err(err)
        }
    }
}

/// Raw or framed output.
enum Sink {
    Raw(BufWriter<fs::File>, u64),
    Framed(Box<FramedWriter<BufWriter<fs::File>>>),
}

impl Sink {
    fn write(&mut self, data: &[u8]) -> std::io::Result<()> {
        match self {
            Self::Raw(out, n) => {
                *n += data.len() as u64;
                out.write_all(data)
            }
            Self::Framed(out) => out.write(data),
        }
    }

    fn finish(self) -> std::io::Result<(BufWriter<fs::File>, u64)> {
        match self {
            Self::Raw(out, n) => Ok((out, n)),
            Self::Framed(out) => (*out).finish(),
        }
    }
}

fn write_blocking(
    path: PathBuf,
    mut rx: mpsc::Receiver<Message>,
    options: &WriteOptions,
    sync: bool,
    layout: Layout,
    blob_id: BlobId,
) -> Result<Digests> {
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(map_io)?;
    let buffered = BufWriter::with_capacity(WRITE_BUFFER, file);
    let mut out = match layout.framed {
        None => Sink::Raw(buffered, 0),
        Some(spec) => Sink::Framed(Box::new(
            FramedWriter::new(
                buffered,
                spec.block_size,
                spec.compression.filter(|_| options.compressible),
                spec.key.map(|(key, _)| Cipher::new(&key, blob_id)),
            )
            .map_err(map_io)?,
        )),
    };

    let mut size = 0u64;
    let mut blake3 = Blake3Hasher::new();
    let mut md5 = options.compute_md5.then(Md5Hasher::new);
    let mut sha256 = options.compute_sha256.then(Sha256Hasher::new);
    let mut checksum = options.checksum.map(ChecksumHasher::new);

    let mut finished = false;
    while let Some(message) = rx.blocking_recv() {
        match message {
            Message::Data(chunk) => {
                out.write(&chunk).map_err(map_io)?;
                size += chunk.len() as u64;
                blake3.update(&chunk);
                if let Some(h) = md5.as_mut() {
                    h.update(&chunk);
                }
                if let Some(h) = sha256.as_mut() {
                    h.update(&chunk);
                }
                if let Some(h) = checksum.as_mut() {
                    h.update(&chunk);
                }
            }
            Message::Finish => {
                finished = true;
                break;
            }
        }
    }
    if !finished {
        return Err(StorageError::Body("upload was interrupted".into()));
    }
    let (out, stored) = out.finish().map_err(map_io)?;
    let file = out.into_inner().map_err(|err| map_io(err.into_error()))?;
    if sync {
        file.sync_all().map_err(map_io)?;
    }
    Ok(Digests {
        size,
        stored,
        blake3: blake3.finalize().to_hex().to_string(),
        md5: md5.map(|h| h.finalize().into()),
        sha256: sha256.map(|h| h.finalize().into()),
        checksum: checksum.map(|h| ObjectChecksum {
            algorithm: h.algorithm(),
            value: h.finalize_base64(),
        }),
    })
}

pub(crate) async fn remove_quietly(path: PathBuf) {
    let _ = tokio::task::spawn_blocking(move || match fs::remove_file(&path) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            tracing::warn!(path = %path.display(), error = %err, "failed to remove staging file")
        }
    })
    .await;
}
