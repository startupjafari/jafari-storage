//! Small file helpers shared by the store and the caches.

use std::path::Path;

use futures::StreamExt;
use storage_core::errors::{Result, StorageError, map_io};
use storage_core::types::ByteStream;
use tokio::io::AsyncWriteExt;

use crate::layout::sync_dir;

/// Write `body` to `path` (created or truncated), fsyncing the file (and
/// its directory) when `strict`. Fails if more than `max` bytes arrive.
/// Returns the number of bytes written; on error the partial file is left
/// for the caller to remove.
pub async fn write_stream(
    path: &Path,
    mut body: ByteStream,
    strict: bool,
    max: Option<u64>,
) -> Result<u64> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await.map_err(map_io)?;
    }
    let mut file = tokio::fs::File::create(path).await.map_err(map_io)?;
    let mut written = 0u64;
    while let Some(chunk) = body.next().await {
        let chunk = chunk?;
        written += chunk.len() as u64;
        if max.is_some_and(|max| written > max) {
            return Err(StorageError::invalid_argument(
                "stream exceeds the expected size",
            ));
        }
        file.write_all(&chunk).await.map_err(map_io)?;
    }
    file.flush().await.map_err(map_io)?;
    if strict {
        file.sync_all().await.map_err(map_io)?;
        if let Some(parent) = path.parent() {
            let parent = parent.to_path_buf();
            tokio::task::spawn_blocking(move || sync_dir(&parent))
                .await
                .map_err(|e| StorageError::internal(e.to_string()))?
                .map_err(map_io)?;
        }
    }
    Ok(written)
}
