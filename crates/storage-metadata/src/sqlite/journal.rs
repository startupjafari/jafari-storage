//! Group commit for the write journal.
//!
//! Every upload journals its blob as `pending` before placing it (step 4 of
//! the write path). With `synchronous=FULL` each of those inserts is its own
//! transaction and its own WAL fsync, so concurrent uploads queue up behind
//! the disk's sync latency.
//!
//! The batcher funnels the inserts through one task. While a transaction is
//! committing, new requests accumulate in the channel; the next transaction
//! takes all of them (up to `max_batch`). There is no artificial delay: a
//! lone request commits immediately, and under load one fsync acknowledges
//! many uploads. Every caller still gets its reply only after the
//! transaction holding its row is durable.

use sqlx::SqlitePool;
use storage_core::errors::{Result, StorageError};
use storage_core::ports::NewBlob;
use tokio::sync::{mpsc, oneshot};

use super::{db, now_ms};

struct Request {
    blob: NewBlob,
    reply: oneshot::Sender<Result<()>>,
}

pub(super) struct JournalBatcher {
    requests: mpsc::Sender<Request>,
}

impl JournalBatcher {
    pub(super) fn spawn(writer: SqlitePool, max_batch: usize) -> Self {
        let max_batch = max_batch.max(1);
        let (requests, receiver) = mpsc::channel(max_batch * 4);
        tokio::spawn(run(writer, receiver, max_batch));
        Self { requests }
    }

    pub(super) async fn insert(&self, blob: &NewBlob) -> Result<()> {
        let (reply, response) = oneshot::channel();
        let stopped = || StorageError::Metadata("journal writer has stopped".into());
        self.requests
            .send(Request {
                blob: blob.clone(),
                reply,
            })
            .await
            .map_err(|_| stopped())?;
        response.await.map_err(|_| stopped())?
    }
}

async fn run(writer: SqlitePool, mut receiver: mpsc::Receiver<Request>, max_batch: usize) {
    let mut batch = Vec::with_capacity(max_batch);
    while receiver.recv_many(&mut batch, max_batch).await > 0 {
        metrics::histogram!("jafari_metadata_journal_batch_size").record(batch.len() as f64);
        let blobs: Vec<&NewBlob> = batch.iter().map(|r| &r.blob).collect();
        match insert_all(&writer, &blobs).await {
            Ok(()) => {
                for request in batch.drain(..) {
                    let _ = request.reply.send(Ok(()));
                }
            }
            // Isolate the failing row so that one bad request cannot fail
            // its neighbours.
            Err(_) if batch.len() > 1 => {
                for request in batch.drain(..) {
                    let result = insert_all(&writer, &[&request.blob]).await;
                    let _ = request.reply.send(result);
                }
            }
            Err(err) => {
                for request in batch.drain(..) {
                    let _ = request
                        .reply
                        .send(Err(StorageError::Metadata(err.to_string())));
                }
            }
        }
    }
}

/// One transaction (one fsync) for all rows.
async fn insert_all(writer: &SqlitePool, blobs: &[&NewBlob]) -> Result<()> {
    let now = now_ms();
    let mut tx = writer.begin().await.map_err(db)?;
    for blob in blobs {
        sqlx::query(
            "INSERT INTO blobs (id, tenant_id, size, blake3, state, ref_count, created_at, updated_at,
                                health, verified_at, format, key_id, wrapped_key, stored_size)
             VALUES (?, ?, ?, ?, 'pending', 0, ?, ?, 'healthy', ?, ?, ?, ?, ?)",
        )
        .bind(blob.id.as_str())
        .bind(blob.tenant_id.as_str())
        .bind(blob.size as i64)
        .bind(&blob.blake3)
        .bind(now)
        .bind(now)
        .bind(now)
        .bind(blob.format.as_str())
        .bind(blob.key.as_ref().map(|k| k.key_id.as_str()))
        .bind(blob.key.as_ref().map(|k| k.wrapped.as_slice()))
        .bind((blob.stored_size != blob.size).then_some(blob.stored_size as i64))
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    }
    tx.commit().await.map_err(db)
}
