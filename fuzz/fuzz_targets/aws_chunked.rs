//! `aws-chunked` decoding (unsigned, signed, with trailers), with the body
//! split into arbitrary network reads.
//!
//! Input: byte 0 selects the mode, byte 1 seeds the read sizes, the rest is
//! the body.
#![no_main]

use std::sync::{Arc, OnceLock};

use bytes::Bytes;
use futures::StreamExt;
use libfuzzer_sys::fuzz_target;
use storage_auth::sigv4::{AwsChunkedDecoder, ChunkSigner, SigningContext, TrailerSpec};
use storage_core::errors::StorageError;

fuzz_target!(|data: &[u8]| {
    if data.len() < 2 {
        return;
    }
    let (mode, seed, body) = (data[0], data[1], &data[2..]);
    // Split the body into reads of 1..=64 bytes driven by the seed.
    let mut reads = Vec::new();
    let mut rest = body;
    let mut state = u32::from(seed) | 1;
    while !rest.is_empty() {
        state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        let len = (1 + (state >> 16) as usize % 64).min(rest.len());
        let (head, tail) = rest.split_at(len);
        reads.push(Ok::<_, StorageError>(Bytes::copy_from_slice(head)));
        rest = tail;
    }
    let signer = (mode & 1 == 1).then(|| {
        ChunkSigner::new(SigningContext {
            key: [7; 32],
            amz_date: "20260101T000000Z".into(),
            scope: "20260101/us-east-1/s3/aws4_request".into(),
            seed_signature: "0".repeat(64),
        })
    });
    let trailer = (mode & 2 == 2).then(|| TrailerSpec {
        header_name: "x-amz-checksum-crc32".into(),
        slot: Arc::new(OnceLock::new()),
    });
    let mut decoder = AwsChunkedDecoder::new(futures::stream::iter(reads), signer, trailer);
    futures::executor::block_on(async {
        let mut total = 0usize;
        while let Some(item) = decoder.next().await {
            match item {
                Ok(chunk) => {
                    total += chunk.len();
                    assert!(total <= body.len(), "decoded more bytes than received");
                }
                Err(_) => break,
            }
        }
    });
});
