//! Streaming byte bodies. Object payloads are never buffered whole in memory;
//! they travel through the stack as bounded chunks.

use std::pin::Pin;

use bytes::Bytes;
use futures::Stream;

use crate::errors::StorageError;

/// A boxed stream of byte chunks.
pub type ByteStream = Pin<Box<dyn Stream<Item = Result<Bytes, StorageError>> + Send + 'static>>;

/// A stream that yields nothing.
pub fn empty_stream() -> ByteStream {
    Box::pin(futures::stream::empty())
}

/// A stream that yields a single in-memory chunk.
pub fn once_stream(bytes: Bytes) -> ByteStream {
    Box::pin(futures::stream::once(async move { Ok(bytes) }))
}
