//! Test vectors from the Amazon S3 SigV4 documentation
//! ("Examples of signature calculations").

use std::sync::{Arc, OnceLock};

use bytes::Bytes;
use chrono::TimeZone;
use futures::TryStreamExt;
use http::Request;

use super::*;
use storage_core::errors::StorageError;

const AKID: &str = "AKIAIOSFODNN7EXAMPLE";
const SECRET: &str = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";

fn options() -> VerifyOptions {
    VerifyOptions {
        region: "us-east-1".into(),
        service: "s3",
        max_skew: chrono::Duration::minutes(15),
        now: Utc.with_ymd_and_hms(2013, 5, 24, 0, 0, 0).unwrap(),
    }
}

fn parts(builder: http::request::Builder) -> http::request::Parts {
    builder.body(()).unwrap().into_parts().0
}

#[test]
fn get_object_header_signature() {
    let parts = parts(
        Request::get("/test.txt")
            .header("host", "examplebucket.s3.amazonaws.com")
            .header("range", "bytes=0-9")
            .header("x-amz-content-sha256", EMPTY_SHA256)
            .header("x-amz-date", "20130524T000000Z")
            .header(
                "authorization",
                "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request,\
                 SignedHeaders=host;range;x-amz-content-sha256;x-amz-date,\
                 Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41",
            ),
    );
    let signed = parse(&parts).unwrap().unwrap();
    assert_eq!(signed.access_key_id, AKID);
    verify(&parts, &signed, SECRET, &options()).unwrap();

    // Wrong secret, wrong region and clock skew are all rejected.
    assert_eq!(
        verify(&parts, &signed, "wrong", &options()).unwrap_err(),
        AuthError::SignatureDoesNotMatch
    );
    let mut wrong_region = options();
    wrong_region.region = "eu-central-1".into();
    assert!(matches!(
        verify(&parts, &signed, SECRET, &wrong_region),
        Err(AuthError::WrongRegion { .. })
    ));
    let mut late = options();
    late.now += chrono::Duration::hours(1);
    assert_eq!(
        verify(&parts, &signed, SECRET, &late).unwrap_err(),
        AuthError::RequestTimeTooSkewed
    );
}

#[test]
fn presigned_url_signature() {
    let parts = parts(
        Request::get(
            "/test.txt?X-Amz-Algorithm=AWS4-HMAC-SHA256\
             &X-Amz-Credential=AKIAIOSFODNN7EXAMPLE%2F20130524%2Fus-east-1%2Fs3%2Faws4_request\
             &X-Amz-Date=20130524T000000Z&X-Amz-Expires=86400&X-Amz-SignedHeaders=host\
             &X-Amz-Signature=aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404",
        )
        .header("host", "examplebucket.s3.amazonaws.com"),
    );
    let signed = parse(&parts).unwrap().unwrap();
    assert!(matches!(
        signed.style,
        AuthStyle::Presigned {
            expires_secs: 86400
        }
    ));
    verify(&parts, &signed, SECRET, &options()).unwrap();

    let mut expired = options();
    expired.now += chrono::Duration::days(2);
    assert_eq!(
        verify(&parts, &signed, SECRET, &expired).unwrap_err(),
        AuthError::Expired
    );
}

fn chunked_put() -> http::request::Parts {
    parts(
        Request::put("/examplebucket/chunkObject.txt")
            .header("host", "s3.amazonaws.com")
            .header("x-amz-date", "20130524T000000Z")
            .header("x-amz-storage-class", "REDUCED_REDUNDANCY")
            .header("x-amz-content-sha256", STREAMING_PAYLOAD)
            .header("content-encoding", "aws-chunked")
            .header("x-amz-decoded-content-length", "66560")
            .header("content-length", "66824")
            .header(
                "authorization",
                "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request,\
                 SignedHeaders=content-encoding;content-length;host;x-amz-content-sha256;x-amz-date;\
                 x-amz-decoded-content-length;x-amz-storage-class,\
                 Signature=4f232c4386841ef735655705268965c44a0e4690baa4adea153f7db9fa80a0a9",
            ),
    )
}

fn chunked_body(tamper: bool) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(
        b"10000;chunk-signature=ad80c730a21e5b8d04586a2213dd63b9a0e99e0e2307b0ade35a65485a288648\r\n",
    );
    let mut first = vec![b'a'; 65536];
    if tamper {
        first[100] = b'b';
    }
    body.extend_from_slice(&first);
    body.extend_from_slice(b"\r\n");
    body.extend_from_slice(
        b"400;chunk-signature=0055627c9e194cb4542bae2aa5492e3c1575bbb81b612b7d234b86a503ef5497\r\n",
    );
    body.extend_from_slice(&[b'a'; 1024]);
    body.extend_from_slice(b"\r\n");
    body.extend_from_slice(
        b"0;chunk-signature=b6c6ea8a5354eaf15b3cb7646744f4275b71ea724fed81ceb9323e279d449df9\r\n\r\n",
    );
    body
}

async fn decode(body: Vec<u8>, split: usize) -> Result<Vec<u8>, StorageError> {
    let parts = chunked_put();
    let signed = parse(&parts).unwrap().unwrap();
    let context = verify(&parts, &signed, SECRET, &options()).unwrap();
    // Deliver the body in awkward pieces to exercise buffering.
    let pieces: Vec<Result<Bytes, StorageError>> = body
        .chunks(split)
        .map(|c| Ok(Bytes::copy_from_slice(c)))
        .collect();
    let decoder = AwsChunkedDecoder::new(
        futures::stream::iter(pieces),
        Some(ChunkSigner::new(context)),
        None,
    );
    let chunks: Vec<Bytes> = decoder.try_collect().await?;
    Ok(chunks.concat())
}

#[tokio::test]
async fn streaming_chunk_signatures() {
    for split in [7, 1000, 70_000] {
        let data = decode(chunked_body(false), split).await.unwrap();
        assert_eq!(data.len(), 66560);
        assert!(data.iter().all(|&b| b == b'a'));
    }
    assert!(matches!(
        decode(chunked_body(true), 4096).await,
        Err(StorageError::PayloadSignatureMismatch)
    ));
}

#[tokio::test]
async fn unsigned_trailer_is_captured() {
    let body = b"5\r\nhello\r\n0\r\nx-amz-checksum-crc32:NhCmhg==\r\n\r\n".to_vec();
    let slot = Arc::new(OnceLock::new());
    let decoder = AwsChunkedDecoder::new(
        futures::stream::iter(vec![Ok::<_, StorageError>(Bytes::from(body))]),
        None,
        Some(TrailerSpec {
            header_name: "x-amz-checksum-crc32".into(),
            slot: slot.clone(),
        }),
    );
    let data: Vec<Bytes> = decoder.try_collect().await.unwrap();
    assert_eq!(data.concat(), b"hello");
    assert_eq!(slot.get().map(String::as_str), Some("NhCmhg=="));
}

#[tokio::test]
async fn truncated_stream_is_an_error() {
    let body = b"5\r\nhel".to_vec();
    let decoder = AwsChunkedDecoder::new(
        futures::stream::iter(vec![Ok::<_, StorageError>(Bytes::from(body))]),
        None,
        None,
    );
    let result: Result<Vec<Bytes>, _> = decoder.try_collect().await;
    assert!(result.is_err());
}

#[test]
fn payload_modes() {
    assert_eq!(
        PayloadMode::parse(UNSIGNED_PAYLOAD).unwrap(),
        PayloadMode::Unsigned
    );
    assert!(matches!(
        PayloadMode::parse(EMPTY_SHA256).unwrap(),
        PayloadMode::Sha256(_)
    ));
    assert_eq!(
        PayloadMode::parse(STREAMING_UNSIGNED_PAYLOAD_TRAILER).unwrap(),
        PayloadMode::StreamingUnsignedTrailer
    );
    assert!(PayloadMode::parse("nonsense").is_err());
}

#[test]
fn rejects_sigv2() {
    let parts = parts(Request::get("/x").header("authorization", "AWS AKID:sig"));
    assert!(matches!(parse(&parts), Err(AuthError::Unsupported(_))));
}
