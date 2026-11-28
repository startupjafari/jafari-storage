//! Request authentication and payload preparation.

use std::sync::{Arc, OnceLock};

use axum::body::Body;
use bytes::{Bytes, BytesMut};
use chrono::Utc;
use futures::{StreamExt, TryStreamExt};
use http::HeaderMap;
use http::request::Parts;
use storage_auth::Principal;
use storage_auth::sigv4::{
    self, AuthError, AuthStyle, AwsChunkedDecoder, ChunkSigner, PayloadMode, SigningContext,
    TrailerSpec, VerifyOptions,
};
use storage_core::StorageError;
use storage_core::object::{ChecksumSpec, ExpectedChecksum, PayloadIntegrity};
use storage_core::types::{ByteStream, ChecksumAlgorithm, KeyStatus};

use crate::S3State;
use crate::error::S3Error;
use crate::headers::header_str;

/// The outcome of authentication: who is calling (`None` for an anonymous,
/// unsigned request — allowed only where a bucket policy says so) and how
/// the body is protected.
pub struct Authenticated {
    pub principal: Option<Principal>,
    pub payload: PayloadMode,
    /// Present for signed requests (verifies streaming chunk signatures).
    pub signing: Option<SigningContext>,
}

fn anonymous(parts: &Parts) -> Result<Authenticated, S3Error> {
    // Without a signature the body can only be protected by a literal hash.
    let payload = match header_str(&parts.headers, "x-amz-content-sha256") {
        None => PayloadMode::Unsigned,
        Some(claim) => match PayloadMode::parse(claim)? {
            mode @ (PayloadMode::Unsigned | PayloadMode::Sha256(_)) => mode,
            _ => {
                return Err(S3Error::invalid_request(
                    "streaming payloads require a signed request",
                ));
            }
        },
    };
    Ok(Authenticated {
        principal: None,
        payload,
        signing: None,
    })
}

pub async fn authenticate(state: &S3State, parts: &Parts) -> Result<Authenticated, S3Error> {
    let Some(signed) = sigv4::parse(parts)? else {
        return anonymous(parts);
    };
    let credentials = state
        .credentials
        .resolve(&signed.access_key_id)
        .await?
        .filter(|c| c.status == KeyStatus::Active)
        .ok_or(AuthError::InvalidAccessKeyId)?;
    // Temporary credentials: the session token must match, and they must
    // not have expired (checked before the signature, which they sign).
    credentials.check_session(signed.security_token.as_deref(), Utc::now())?;
    let signing = sigv4::verify(
        parts,
        &signed,
        &credentials.secret,
        &VerifyOptions {
            region: state.config.region.clone(),
            service: "s3",
            max_skew: state.config.max_clock_skew,
            now: Utc::now(),
        },
    )?;
    let payload = PayloadMode::parse(&signed.payload_hash)?;
    if matches!(signed.style, AuthStyle::Presigned { .. }) && payload.is_streaming() {
        return Err(S3Error::invalid_request(
            "streaming payloads cannot be used with presigned URLs",
        ));
    }
    Ok(Authenticated {
        principal: Some(credentials.principal.clone()),
        payload,
        signing: Some(signing),
    })
}

/// A request body ready for the core: decoded, length-checked and carrying
/// everything the client promised about it.
pub struct Payload {
    pub stream: ByteStream,
    pub length: Option<u64>,
    pub integrity: PayloadIntegrity,
}

pub(crate) fn checksum_spec(
    headers: &HeaderMap,
) -> Result<(Option<ChecksumSpec>, Option<TrailerSpec>), S3Error> {
    let mut values = ChecksumAlgorithm::ALL
        .into_iter()
        .filter_map(|alg| header_str(headers, alg.header_name()).map(|v| (alg, v.to_owned())));
    let explicit = values.next();
    if values.next().is_some() {
        return Err(S3Error::invalid_request(
            "Expecting a single x-amz-checksum- header. Multiple checksum Types are not allowed.",
        ));
    }
    if let Some((algorithm, value)) = explicit {
        return Ok((
            Some(ChecksumSpec {
                algorithm,
                expected: ExpectedChecksum::Value(value),
            }),
            None,
        ));
    }
    if let Some(trailer) = header_str(headers, "x-amz-trailer") {
        let name = trailer.trim().to_ascii_lowercase();
        let algorithm = ChecksumAlgorithm::from_header_name(&name).ok_or_else(|| {
            S3Error::invalid_argument(format!("unsupported trailing header '{name}'"))
        })?;
        let slot = Arc::new(OnceLock::new());
        return Ok((
            Some(ChecksumSpec {
                algorithm,
                expected: ExpectedChecksum::Trailer(slot.clone()),
            }),
            Some(TrailerSpec {
                header_name: name,
                slot,
            }),
        ));
    }
    let requested = header_str(headers, "x-amz-checksum-algorithm")
        .or_else(|| header_str(headers, "x-amz-sdk-checksum-algorithm"));
    if let Some(raw) = requested {
        let algorithm = ChecksumAlgorithm::parse(raw).ok_or_else(|| {
            S3Error::invalid_argument(format!("unsupported checksum algorithm '{raw}'"))
        })?;
        return Ok((
            Some(ChecksumSpec {
                algorithm,
                expected: ExpectedChecksum::ComputeOnly,
            }),
            None,
        ));
    }
    Ok((None, None))
}

fn content_md5(headers: &HeaderMap) -> Result<Option<[u8; 16]>, S3Error> {
    use base64::Engine as _;
    let Some(raw) = header_str(headers, "content-md5") else {
        return Ok(None);
    };
    let invalid = || {
        S3Error::new(
            http::StatusCode::BAD_REQUEST,
            "InvalidDigest",
            "The Content-MD5 you specified was invalid.",
        )
    };
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(raw.trim())
        .map_err(|_| invalid())?;
    decoded.try_into().map(Some).map_err(|_| invalid())
}

fn length_header(headers: &HeaderMap, name: &str) -> Result<Option<u64>, S3Error> {
    header_str(headers, name)
        .map(|v| {
            v.trim()
                .parse()
                .map_err(|_| S3Error::invalid_argument(format!("invalid {name} header")))
        })
        .transpose()
}

pub fn prepare_payload(
    body: Body,
    headers: &HeaderMap,
    auth: &Authenticated,
) -> Result<Payload, S3Error> {
    let raw: ByteStream = Box::pin(
        body.into_data_stream()
            .map_err(|e| StorageError::Body(e.to_string())),
    );
    let (checksum, trailer) = checksum_spec(headers)?;
    let mut integrity = PayloadIntegrity {
        content_md5: content_md5(headers)?,
        sha256: None,
        checksum,
    };
    let (stream, length): (ByteStream, Option<u64>) = match auth.payload {
        PayloadMode::Unsigned => (raw, length_header(headers, "content-length")?),
        PayloadMode::Sha256(hash) => {
            integrity.sha256 = Some(hash);
            (raw, length_header(headers, "content-length")?)
        }
        PayloadMode::StreamingSigned { .. } | PayloadMode::StreamingUnsignedTrailer => {
            let decoded =
                length_header(headers, "x-amz-decoded-content-length")?.ok_or_else(|| {
                    S3Error::new(
                        http::StatusCode::LENGTH_REQUIRED,
                        "MissingContentLength",
                        "x-amz-decoded-content-length is required for aws-chunked uploads",
                    )
                })?;
            let signer = match (auth.payload, &auth.signing) {
                (PayloadMode::StreamingSigned { .. }, Some(signing)) => {
                    Some(ChunkSigner::new(signing.clone()))
                }
                (PayloadMode::StreamingSigned { .. }, None) => {
                    return Err(S3Error::invalid_request(
                        "streaming payloads require a signed request",
                    ));
                }
                _ => None,
            };
            (
                Box::pin(AwsChunkedDecoder::new(raw, signer, trailer)),
                Some(decoded),
            )
        }
    };
    Ok(Payload {
        stream,
        length,
        integrity,
    })
}

/// Read a small (XML) body completely, enforcing `limit` and verifying every
/// digest the client supplied.
pub async fn read_small_body(payload: Payload, limit: usize) -> Result<Bytes, S3Error> {
    let Payload {
        mut stream,
        integrity,
        ..
    } = payload;
    let mut buf = BytesMut::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        if buf.len() + chunk.len() > limit {
            return Err(S3Error::new(
                http::StatusCode::BAD_REQUEST,
                "MaxMessageLengthExceeded",
                "Your request was too big.",
            ));
        }
        buf.extend_from_slice(&chunk);
    }
    let body = buf.freeze();
    if let Some(expected) = integrity.sha256
        && storage_checksum::sha256(&body) != expected
    {
        return Err(StorageError::ContentSha256Mismatch.into());
    }
    if let Some(expected) = integrity.content_md5
        && storage_checksum::md5(&body) != expected
    {
        return Err(StorageError::BadDigest.into());
    }
    if let Some(spec) = &integrity.checksum {
        let expected = match &spec.expected {
            ExpectedChecksum::Value(v) => Some(v.clone()),
            ExpectedChecksum::Trailer(slot) => slot.get().cloned(),
            ExpectedChecksum::ComputeOnly => None,
        };
        if let Some(expected) = expected
            && storage_checksum::checksum_base64(spec.algorithm, &body) != expected.trim()
        {
            return Err(StorageError::ChecksumMismatch {
                algorithm: spec.algorithm.as_str(),
            }
            .into());
        }
    }
    Ok(body)
}
