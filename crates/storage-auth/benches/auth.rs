//! Per-request authentication and authorization costs: SigV4 header
//! verification, streaming (`aws-chunked`) decoding, bucket policy
//! evaluation.

use std::hint::black_box;

use bytes::Bytes;
use chrono::TimeZone;
use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use futures::TryStreamExt;
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};
use storage_auth::S3Action;
use storage_auth::bucket_policy::{BucketPolicy, RequestFacts, resource_arn};
use storage_auth::sigv4::{self, AwsChunkedDecoder, ChunkSigner, SigningContext, VerifyOptions};
use storage_core::errors::StorageError;

const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

fn sigv4_verify(c: &mut Criterion) {
    // The GET example from the S3 SigV4 documentation.
    let parts = http::Request::get("/test.txt")
        .header("host", "examplebucket.s3.amazonaws.com")
        .header("range", "bytes=0-9")
        .header("x-amz-content-sha256", EMPTY_SHA256)
        .header("x-amz-date", "20130524T000000Z")
        .header(
            "authorization",
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request,\
             SignedHeaders=host;range;x-amz-content-sha256;x-amz-date,\
             Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41",
        )
        .body(())
        .unwrap()
        .into_parts()
        .0;
    let options = VerifyOptions {
        region: "us-east-1".into(),
        service: "s3",
        max_skew: chrono::Duration::minutes(15),
        now: chrono::Utc.with_ymd_and_hms(2013, 5, 24, 0, 0, 0).unwrap(),
    };
    let secret = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";
    c.bench_function("sigv4/parse+verify-header", |b| {
        b.iter(|| {
            let signed = sigv4::parse(black_box(&parts)).unwrap().unwrap();
            sigv4::verify(&parts, &signed, secret, &options).unwrap()
        })
    });
}

fn hmac_hex(key: &[u8], data: &str) -> String {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key).unwrap();
    mac.update(data.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// A signed `aws-chunked` body of `chunks` × `chunk_size` bytes.
fn signed_body(context: &SigningContext, chunk_size: usize, chunks: usize) -> Vec<Bytes> {
    let mut previous = context.seed_signature.clone();
    let mut sign = |payload: &[u8]| {
        let to_sign = format!(
            "AWS4-HMAC-SHA256-PAYLOAD\n{}\n{}\n{previous}\n{EMPTY_SHA256}\n{}",
            context.amz_date,
            context.scope,
            hex::encode(Sha256::digest(payload))
        );
        previous = hmac_hex(&context.key, &to_sign);
        previous.clone()
    };
    let chunk = vec![b'x'; chunk_size];
    let mut out = Vec::new();
    for _ in 0..chunks {
        let signature = sign(&chunk);
        out.push(Bytes::from(format!(
            "{chunk_size:x};chunk-signature={signature}\r\n"
        )));
        out.push(Bytes::from(chunk.clone()));
        out.push(Bytes::from_static(b"\r\n"));
    }
    let last = sign(b"");
    out.push(Bytes::from(format!("0;chunk-signature={last}\r\n\r\n")));
    out
}

fn chunked(c: &mut Criterion) {
    let context = SigningContext {
        key: [7; 32],
        amz_date: "20260101T000000Z".into(),
        scope: "20260101/us-east-1/s3/aws4_request".into(),
        seed_signature: "0".repeat(64),
    };
    let (chunk_size, chunks) = (64 * 1024, 64);
    let body = signed_body(&context, chunk_size, chunks);
    let mut group = c.benchmark_group("aws-chunked-4MiB");
    group.throughput(Throughput::Bytes((chunk_size * chunks) as u64));
    group.bench_function("signed-64KiB-chunks", |b| {
        b.iter(|| {
            let stream = futures::stream::iter(body.iter().cloned().map(Ok::<_, StorageError>));
            let decoder =
                AwsChunkedDecoder::new(stream, Some(ChunkSigner::new(context.clone())), None);
            let out: Vec<Bytes> = futures::executor::block_on(decoder.try_collect()).unwrap();
            black_box(out.len())
        })
    });
    group.finish();
}

fn policy(c: &mut Criterion) {
    let document = r#"{
        "Version": "2012-10-17",
        "Statement": [
            {"Effect": "Allow", "Principal": {"AWS": ["*"]}, "Action": ["s3:GetObject"],
             "Resource": ["arn:aws:s3:::avatars/*"]},
            {"Effect": "Deny", "Principal": "*", "Action": "s3:*",
             "Resource": ["arn:aws:s3:::avatars", "arn:aws:s3:::avatars/*"],
             "Condition": {"NotIpAddress": {"aws:SourceIp": ["10.0.0.0/8", "192.168.0.0/16"]},
                           "StringNotLike": {"aws:Referer": "https://*.example.com/*"}}}
        ]
    }"#;
    let policy = BucketPolicy::parse("avatars", document).unwrap();
    let resource = resource_arn("avatars", Some("u/42.jpg"));
    c.bench_function("bucket-policy/evaluate", |b| {
        b.iter(|| {
            policy.evaluate(black_box(&RequestFacts {
                access_key_id: None,
                role_arn: None,
                session_arn: None,
                action: S3Action::GetObject,
                resource: &resource,
                source_ip: Some("10.1.2.3".parse().unwrap()),
                secure_transport: true,
                referer: Some("https://app.example.com/profile"),
                user_agent: None,
                prefix: None,
            }))
        })
    });
    c.bench_function("bucket-policy/parse", |b| {
        b.iter(|| BucketPolicy::parse("avatars", black_box(document)).unwrap())
    });
}

criterion_group!(benches, sigv4_verify, chunked, policy);
criterion_main!(benches);
