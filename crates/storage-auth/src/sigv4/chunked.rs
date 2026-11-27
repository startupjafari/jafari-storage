//! `aws-chunked` payload decoding with chunk- and trailer-signature checks.
//!
//! Wire format (signed variant):
//!
//! ```text
//! <hex-size>;chunk-signature=<sig>\r\n<data>\r\n
//! ...
//! 0;chunk-signature=<sig>\r\n
//! [x-amz-checksum-crc32:<b64>\r\n
//!  x-amz-trailer-signature:<sig>\r\n]
//! \r\n
//! ```
//!
//! The decoder is a streaming state machine: chunk payloads are forwarded as
//! they arrive (never buffered whole) and each chunk's signature is verified
//! as soon as its last byte has been seen. A failed check terminates the
//! stream with an error, so the storage layer never commits the object.

use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};

use bytes::{Buf, Bytes, BytesMut};
use futures::Stream;
use sha2::{Digest, Sha256};
use storage_core::errors::StorageError;

use super::{EMPTY_SHA256, SigningContext, constant_time_eq, hmac_sha256, sha256_hex};

/// Longest chunk-header or trailer line accepted.
const MAX_LINE: usize = 4096;
const MAX_TRAILER_LINES: usize = 16;

/// Rolling signer for streaming payloads: each signature chains to the
/// previous one, starting from the request's seed signature.
#[derive(Debug, Clone)]
pub struct ChunkSigner {
    context: SigningContext,
    previous: String,
}

impl ChunkSigner {
    pub fn new(context: SigningContext) -> Self {
        let previous = context.seed_signature.clone();
        Self { context, previous }
    }

    fn sign(&self, kind: &str, hash_hex: &str, include_empty_hash: bool) -> String {
        let string_to_sign = if include_empty_hash {
            format!(
                "{kind}\n{}\n{}\n{}\n{EMPTY_SHA256}\n{hash_hex}",
                self.context.amz_date, self.context.scope, self.previous
            )
        } else {
            format!(
                "{kind}\n{}\n{}\n{}\n{hash_hex}",
                self.context.amz_date, self.context.scope, self.previous
            )
        };
        hex::encode(hmac_sha256(&self.context.key, string_to_sign.as_bytes()))
    }

    /// Verify the signature of a chunk whose payload hashes to `chunk_hash_hex`.
    pub fn verify_chunk(&mut self, chunk_hash_hex: &str, provided: &str) -> bool {
        let expected = self.sign("AWS4-HMAC-SHA256-PAYLOAD", chunk_hash_hex, true);
        let ok = constant_time_eq(&expected, provided);
        self.previous = expected;
        ok
    }

    pub fn verify_trailer(&mut self, trailer_hash_hex: &str, provided: &str) -> bool {
        let expected = self.sign("AWS4-HMAC-SHA256-TRAILER", trailer_hash_hex, false);
        let ok = constant_time_eq(&expected, provided);
        self.previous = expected;
        ok
    }
}

/// Which trailer to capture and where to put its value.
#[derive(Debug, Clone)]
pub struct TrailerSpec {
    /// Lower-case header name, e.g. `x-amz-checksum-crc32`.
    pub header_name: String,
    pub slot: Arc<OnceLock<String>>,
}

enum State {
    Header,
    Data { remaining: u64 },
    DataEnd,
    Trailer,
    Done,
}

pub struct AwsChunkedDecoder<S> {
    inner: S,
    inner_done: bool,
    buf: BytesMut,
    state: State,
    signer: Option<ChunkSigner>,
    chunk_hasher: Option<Sha256>,
    chunk_signature: Option<String>,
    trailer: Option<TrailerSpec>,
    trailer_lines: Vec<(String, String)>,
}

fn malformed(msg: impl Into<String>) -> StorageError {
    StorageError::MalformedBody(msg.into())
}

impl<S> AwsChunkedDecoder<S> {
    pub fn new(inner: S, signer: Option<ChunkSigner>, trailer: Option<TrailerSpec>) -> Self {
        Self {
            inner,
            inner_done: false,
            buf: BytesMut::new(),
            state: State::Header,
            signer,
            chunk_hasher: None,
            chunk_signature: None,
            trailer,
            trailer_lines: Vec::new(),
        }
    }

    fn take_line(&mut self) -> Result<Option<String>, StorageError> {
        match self.buf.windows(2).position(|w| w == b"\r\n") {
            Some(pos) => {
                let line = self.buf.split_to(pos);
                self.buf.advance(2);
                String::from_utf8(line.to_vec())
                    .map(Some)
                    .map_err(|_| malformed("chunk metadata is not valid UTF-8"))
            }
            None if self.buf.len() > MAX_LINE => Err(malformed("chunk metadata line too long")),
            None => Ok(None),
        }
    }

    fn parse_chunk_header(&mut self, line: &str) -> Result<u64, StorageError> {
        let mut fields = line.split(';');
        let size_hex = fields.next().unwrap_or_default().trim();
        let size = u64::from_str_radix(size_hex, 16)
            .map_err(|_| malformed(format!("invalid chunk size '{size_hex}'")))?;
        self.chunk_signature = fields
            .filter_map(|f| f.trim().strip_prefix("chunk-signature="))
            .map(str::to_owned)
            .next();
        if self.signer.is_some() && self.chunk_signature.is_none() {
            return Err(StorageError::PayloadSignatureMismatch);
        }
        Ok(size)
    }

    fn verify_current_chunk(&mut self, hash_hex: &str) -> Result<(), StorageError> {
        if let Some(signer) = self.signer.as_mut() {
            let provided = self.chunk_signature.take().unwrap_or_default();
            if !signer.verify_chunk(hash_hex, &provided) {
                tracing::debug!("aws-chunked chunk signature mismatch");
                return Err(StorageError::PayloadSignatureMismatch);
            }
        }
        Ok(())
    }

    fn finish_trailers(&mut self) -> Result<(), StorageError> {
        let mut canonical = String::new();
        let mut signature = None;
        for (name, value) in &self.trailer_lines {
            if name == "x-amz-trailer-signature" {
                signature = Some(value.clone());
                continue;
            }
            canonical.push_str(name);
            canonical.push(':');
            canonical.push_str(value);
            canonical.push('\n');
            if let Some(spec) = &self.trailer
                && spec.header_name == *name
            {
                let _ = spec.slot.set(value.clone());
            }
        }
        if let Some(signer) = self.signer.as_mut()
            && !self.trailer_lines.is_empty()
        {
            let provided = signature.ok_or(StorageError::PayloadSignatureMismatch)?;
            if !signer.verify_trailer(&sha256_hex(canonical.as_bytes()), &provided) {
                tracing::debug!("aws-chunked trailer signature mismatch");
                return Err(StorageError::PayloadSignatureMismatch);
            }
        }
        Ok(())
    }

    /// Advance the state machine as far as the buffered bytes allow.
    /// `Ok(Some(bytes))` yields payload, `Ok(None)` means "need more input".
    fn step(&mut self) -> Result<Step, StorageError> {
        loop {
            match self.state {
                State::Done => return Ok(Step::End),
                State::Header => {
                    let Some(line) = self.take_line()? else {
                        return Ok(Step::NeedInput);
                    };
                    let size = self.parse_chunk_header(&line)?;
                    if size == 0 {
                        self.verify_current_chunk(EMPTY_SHA256)?;
                        self.state = State::Trailer;
                    } else {
                        self.chunk_hasher = self.signer.as_ref().map(|_| Sha256::new());
                        self.state = State::Data { remaining: size };
                    }
                }
                State::Data { remaining } => {
                    if self.buf.is_empty() {
                        return Ok(Step::NeedInput);
                    }
                    let take = remaining.min(self.buf.len() as u64) as usize;
                    let chunk = self.buf.split_to(take).freeze();
                    if let Some(hasher) = self.chunk_hasher.as_mut() {
                        hasher.update(&chunk);
                    }
                    let remaining = remaining - take as u64;
                    self.state = if remaining == 0 {
                        State::DataEnd
                    } else {
                        State::Data { remaining }
                    };
                    return Ok(Step::Data(chunk));
                }
                State::DataEnd => {
                    if self.buf.len() < 2 {
                        return Ok(Step::NeedInput);
                    }
                    if &self.buf[..2] != b"\r\n" {
                        return Err(malformed("chunk data is not terminated by CRLF"));
                    }
                    self.buf.advance(2);
                    let hash = self
                        .chunk_hasher
                        .take()
                        .map(|h| hex::encode(h.finalize()))
                        .unwrap_or_default();
                    self.verify_current_chunk(&hash)?;
                    self.state = State::Header;
                }
                State::Trailer => {
                    let Some(line) = self.take_line()? else {
                        return Ok(Step::NeedInput);
                    };
                    if line.is_empty() {
                        self.finish_trailers()?;
                        self.state = State::Done;
                        continue;
                    }
                    if self.trailer_lines.len() >= MAX_TRAILER_LINES {
                        return Err(malformed("too many trailing headers"));
                    }
                    let (name, value) = line
                        .split_once(':')
                        .ok_or_else(|| malformed("invalid trailing header"))?;
                    self.trailer_lines
                        .push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
                }
            }
        }
    }
}

enum Step {
    Data(Bytes),
    NeedInput,
    End,
}

impl<S> Stream for AwsChunkedDecoder<S>
where
    S: Stream<Item = Result<Bytes, StorageError>> + Unpin,
{
    type Item = Result<Bytes, StorageError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = &mut *self;
        loop {
            match this.step() {
                Err(err) => {
                    this.state = State::Done;
                    return Poll::Ready(Some(Err(err)));
                }
                Ok(Step::Data(bytes)) => return Poll::Ready(Some(Ok(bytes))),
                Ok(Step::End) => return Poll::Ready(None),
                Ok(Step::NeedInput) => {}
            }
            if this.inner_done {
                // Some clients omit the final CRLF after the trailers.
                if matches!(this.state, State::Trailer) && this.buf.is_empty() {
                    this.state = State::Done;
                    if let Err(err) = this.finish_trailers() {
                        return Poll::Ready(Some(Err(err)));
                    }
                    return Poll::Ready(None);
                }
                this.state = State::Done;
                return Poll::Ready(Some(Err(StorageError::IncompleteBody {
                    expected: 0,
                    received: 0,
                })));
            }
            match Pin::new(&mut this.inner).poll_next(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Some(Ok(bytes))) => {
                    if this.buf.is_empty() {
                        // Zero-copy hand-over when we hold the only reference.
                        match bytes.try_into_mut() {
                            Ok(owned) => this.buf = owned,
                            Err(shared) => this.buf.extend_from_slice(&shared),
                        }
                    } else {
                        this.buf.extend_from_slice(&bytes);
                    }
                }
                Poll::Ready(Some(Err(err))) => {
                    this.state = State::Done;
                    return Poll::Ready(Some(Err(err)));
                }
                Poll::Ready(None) => this.inner_done = true,
            }
        }
    }
}
