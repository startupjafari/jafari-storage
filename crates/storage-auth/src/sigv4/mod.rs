//! AWS Signature Version 4.
//!
//! References: "Authenticating Requests (AWS Signature Version 4)" and
//! "Signature Calculations for the Authorization Header: Transferring Payload
//! in Multiple Chunks" in the Amazon S3 API documentation.

mod canonical;
mod chunked;
mod post;

use chrono::{DateTime, NaiveDateTime, Utc};
use hmac::{Hmac, KeyInit, Mac};
use http::request::Parts;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use thiserror::Error;

pub use canonical::{canonical_request, uri_encode};
pub use chunked::{AwsChunkedDecoder, ChunkSigner, TrailerSpec};
pub use post::{
    MAX_POST_POLICY_LIFETIME_SECS, PostSignature, parse_post_signature, sign_post_policy,
    verify_post_signature,
};

pub const ALGORITHM: &str = "AWS4-HMAC-SHA256";
pub const UNSIGNED_PAYLOAD: &str = "UNSIGNED-PAYLOAD";
pub const STREAMING_PAYLOAD: &str = "STREAMING-AWS4-HMAC-SHA256-PAYLOAD";
pub const STREAMING_PAYLOAD_TRAILER: &str = "STREAMING-AWS4-HMAC-SHA256-PAYLOAD-TRAILER";
pub const STREAMING_UNSIGNED_PAYLOAD_TRAILER: &str = "STREAMING-UNSIGNED-PAYLOAD-TRAILER";
pub const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
/// Longest validity S3 accepts for presigned URLs (7 days).
pub const MAX_PRESIGN_EXPIRES: u64 = 604_800;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum AuthError {
    #[error("the authorization header is malformed: {0}")]
    Malformed(String),
    #[error("unsupported authorization mechanism: {0}")]
    Unsupported(String),
    #[error("the AWS access key id you provided does not exist in our records")]
    InvalidAccessKeyId,
    #[error("the request signature we calculated does not match the signature you provided")]
    SignatureDoesNotMatch,
    #[error("the difference between the request time and the server's time is too large")]
    RequestTimeTooSkewed,
    #[error("request has expired")]
    Expired,
    #[error("the region '{got}' is wrong; expecting '{expected}'")]
    WrongRegion { expected: String, got: String },
    #[error("missing required header for this request: x-amz-content-sha256")]
    MissingContentSha256,
    #[error("x-amz-content-sha256 must be UNSIGNED-PAYLOAD, STREAMING-*, or a valid sha256 value")]
    InvalidContentSha256,
    #[error("access denied: {0}")]
    AccessDenied(String),
    /// A session token that does not belong to the access key, or one sent
    /// with long-term credentials.
    #[error("the provided token is malformed or otherwise invalid")]
    InvalidToken,
    /// Temporary credentials past their expiry.
    #[error("the provided token has expired")]
    ExpiredToken,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialScope {
    pub date: String,
    pub region: String,
    pub service: String,
}

impl CredentialScope {
    pub fn render(&self) -> String {
        format!(
            "{}/{}/{}/aws4_request",
            self.date, self.region, self.service
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthStyle {
    Header,
    Presigned { expires_secs: u64 },
}

/// A parsed (not yet verified) SigV4 request signature.
#[derive(Debug, Clone)]
pub struct SignedRequest {
    pub access_key_id: String,
    pub scope: CredentialScope,
    pub amz_date: String,
    pub timestamp: DateTime<Utc>,
    pub signed_headers: Vec<String>,
    pub signature: String,
    pub style: AuthStyle,
    /// The payload hash the client signed over.
    pub payload_hash: String,
    /// `X-Amz-Security-Token` (header or presigned query parameter): the
    /// session token of temporary credentials.
    pub security_token: Option<String>,
}

/// How the request body is protected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayloadMode {
    Unsigned,
    Sha256([u8; 32]),
    StreamingSigned { trailer: bool },
    StreamingUnsignedTrailer,
}

impl PayloadMode {
    pub fn parse(claim: &str) -> Result<Self, AuthError> {
        match claim {
            UNSIGNED_PAYLOAD => Ok(Self::Unsigned),
            STREAMING_PAYLOAD => Ok(Self::StreamingSigned { trailer: false }),
            STREAMING_PAYLOAD_TRAILER => Ok(Self::StreamingSigned { trailer: true }),
            STREAMING_UNSIGNED_PAYLOAD_TRAILER => Ok(Self::StreamingUnsignedTrailer),
            hash if hash.len() == 64 => {
                let mut out = [0u8; 32];
                hex::decode_to_slice(hash, &mut out)
                    .map_err(|_| AuthError::InvalidContentSha256)?;
                Ok(Self::Sha256(out))
            }
            other if other.starts_with("STREAMING-AWS4-ECDSA") => Err(AuthError::Unsupported(
                "SigV4a (ECDSA) signatures are not supported".into(),
            )),
            _ => Err(AuthError::InvalidContentSha256),
        }
    }

    pub fn is_streaming(self) -> bool {
        matches!(
            self,
            Self::StreamingSigned { .. } | Self::StreamingUnsignedTrailer
        )
    }
}

/// The derived signing key plus context needed to verify streaming chunks.
#[derive(Clone)]
pub struct SigningContext {
    pub key: [u8; 32],
    pub amz_date: String,
    pub scope: String,
    pub seed_signature: String,
}

impl std::fmt::Debug for SigningContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SigningContext")
            .field("amz_date", &self.amz_date)
            .field("scope", &self.scope)
            .finish_non_exhaustive()
    }
}

pub(crate) fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut mac =
        <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("HMAC accepts any key size");
    mac.update(data);
    mac.finalize().into_bytes().into()
}

pub(crate) fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

pub fn signing_key(secret: &str, scope: &CredentialScope) -> [u8; 32] {
    let k_date = hmac_sha256(format!("AWS4{secret}").as_bytes(), scope.date.as_bytes());
    let k_region = hmac_sha256(&k_date, scope.region.as_bytes());
    let k_service = hmac_sha256(&k_region, scope.service.as_bytes());
    hmac_sha256(&k_service, b"aws4_request")
}

pub(crate) fn constant_time_eq(a: &str, b: &str) -> bool {
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

pub(crate) fn constant_time_eq_bytes(a: &[u8], b: &[u8]) -> bool {
    a.ct_eq(b).into()
}

fn parse_amz_date(raw: &str) -> Result<DateTime<Utc>, AuthError> {
    NaiveDateTime::parse_from_str(raw, "%Y%m%dT%H%M%SZ")
        .map(|naive| naive.and_utc())
        .map_err(|_| AuthError::Malformed(format!("invalid x-amz-date '{raw}'")))
}

fn parse_credential(raw: &str) -> Result<(String, CredentialScope), AuthError> {
    let mut parts = raw.split('/');
    let (Some(akid), Some(date), Some(region), Some(service), Some(terminator), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return Err(AuthError::Malformed(
            "credential must have the form <key>/<date>/<region>/<service>/aws4_request".into(),
        ));
    };
    if terminator != "aws4_request" || akid.is_empty() || date.len() != 8 {
        return Err(AuthError::Malformed("invalid credential scope".into()));
    }
    Ok((
        akid.to_owned(),
        CredentialScope {
            date: date.to_owned(),
            region: region.to_owned(),
            service: service.to_owned(),
        },
    ))
}

fn query_pairs(query: &str) -> impl Iterator<Item = (String, String)> + '_ {
    query.split('&').filter(|p| !p.is_empty()).map(|pair| {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        (canonical::decode(k), canonical::decode(v))
    })
}

/// Extract the SigV4 signature from a request, if any. `Ok(None)` means the
/// request is anonymous.
pub fn parse(parts: &Parts) -> Result<Option<SignedRequest>, AuthError> {
    if let Some(header) = parts.headers.get(http::header::AUTHORIZATION) {
        let header = header
            .to_str()
            .map_err(|_| AuthError::Malformed("non-ASCII authorization header".into()))?;
        return parse_header(header, parts).map(Some);
    }
    let query = parts.uri.query().unwrap_or("");
    if query.contains("X-Amz-Algorithm=") || query.contains("X-Amz-Signature=") {
        return parse_presigned(query).map(Some);
    }
    if query.contains("AWSAccessKeyId=") {
        return Err(AuthError::Unsupported(
            "Signature Version 2 is not supported; use Signature Version 4".into(),
        ));
    }
    Ok(None)
}

fn parse_header(header: &str, parts: &Parts) -> Result<SignedRequest, AuthError> {
    let Some(rest) = header.strip_prefix(ALGORITHM) else {
        if header.starts_with("AWS ") {
            return Err(AuthError::Unsupported(
                "Signature Version 2 is not supported; use Signature Version 4".into(),
            ));
        }
        return Err(AuthError::Unsupported(format!(
            "only {ALGORITHM} is supported"
        )));
    };
    let mut credential = None;
    let mut signed_headers = None;
    let mut signature = None;
    for field in rest.split(',') {
        let field = field.trim();
        if let Some(v) = field.strip_prefix("Credential=") {
            credential = Some(v);
        } else if let Some(v) = field.strip_prefix("SignedHeaders=") {
            signed_headers = Some(v);
        } else if let Some(v) = field.strip_prefix("Signature=") {
            signature = Some(v);
        }
    }
    let (Some(credential), Some(signed_headers), Some(signature)) =
        (credential, signed_headers, signature)
    else {
        return Err(AuthError::Malformed(
            "expected Credential, SignedHeaders and Signature".into(),
        ));
    };
    let (access_key_id, scope) = parse_credential(credential)?;

    let header_str = |name: &str| parts.headers.get(name).and_then(|v| v.to_str().ok());
    let (amz_date, timestamp) = match header_str("x-amz-date") {
        Some(raw) => (raw.to_owned(), parse_amz_date(raw)?),
        None => {
            let raw = header_str("date")
                .ok_or_else(|| AuthError::Malformed("missing x-amz-date header".into()))?;
            let time: DateTime<Utc> = httpdate::parse_http_date(raw)
                .map_err(|_| AuthError::Malformed("invalid Date header".into()))?
                .into();
            (time.format("%Y%m%dT%H%M%SZ").to_string(), time)
        }
    };
    let payload_hash = header_str("x-amz-content-sha256")
        .ok_or(AuthError::MissingContentSha256)?
        .to_owned();
    let security_token = match parts.headers.get("x-amz-security-token") {
        None => None,
        Some(value) => Some(
            value
                .to_str()
                .map_err(|_| AuthError::InvalidToken)?
                .to_owned(),
        ),
    };
    Ok(SignedRequest {
        access_key_id,
        scope,
        amz_date,
        timestamp,
        signed_headers: split_signed_headers(signed_headers)?,
        signature: signature.to_owned(),
        style: AuthStyle::Header,
        payload_hash,
        security_token,
    })
}

fn parse_presigned(query: &str) -> Result<SignedRequest, AuthError> {
    let mut algorithm = None;
    let mut credential = None;
    let mut amz_date = None;
    let mut expires = None;
    let mut signed_headers = None;
    let mut signature = None;
    let mut payload_hash = None;
    let mut security_token = None;
    for (k, v) in query_pairs(query) {
        match k.as_str() {
            "X-Amz-Algorithm" => algorithm = Some(v),
            "X-Amz-Credential" => credential = Some(v),
            "X-Amz-Date" => amz_date = Some(v),
            "X-Amz-Expires" => expires = Some(v),
            "X-Amz-SignedHeaders" => signed_headers = Some(v),
            "X-Amz-Signature" => signature = Some(v),
            "X-Amz-Content-Sha256" => payload_hash = Some(v),
            "X-Amz-Security-Token" => security_token = Some(v),
            _ => {}
        }
    }
    if algorithm.as_deref() != Some(ALGORITHM) {
        return Err(AuthError::Unsupported(format!(
            "X-Amz-Algorithm must be {ALGORITHM}"
        )));
    }
    let (Some(credential), Some(amz_date), Some(expires), Some(signed_headers), Some(signature)) =
        (credential, amz_date, expires, signed_headers, signature)
    else {
        return Err(AuthError::Malformed(
            "presigned URL is missing required X-Amz-* parameters".into(),
        ));
    };
    let expires_secs: u64 = expires
        .parse()
        .map_err(|_| AuthError::Malformed("X-Amz-Expires must be a number".into()))?;
    if expires_secs == 0 || expires_secs > MAX_PRESIGN_EXPIRES {
        return Err(AuthError::Malformed(format!(
            "X-Amz-Expires must be between 1 and {MAX_PRESIGN_EXPIRES} seconds"
        )));
    }
    let (access_key_id, scope) = parse_credential(&credential)?;
    let timestamp = parse_amz_date(&amz_date)?;
    Ok(SignedRequest {
        access_key_id,
        scope,
        amz_date,
        timestamp,
        signed_headers: split_signed_headers(&signed_headers)?,
        signature,
        style: AuthStyle::Presigned { expires_secs },
        payload_hash: payload_hash.unwrap_or_else(|| UNSIGNED_PAYLOAD.to_owned()),
        security_token,
    })
}

fn split_signed_headers(raw: &str) -> Result<Vec<String>, AuthError> {
    let headers: Vec<String> = raw
        .split(';')
        .filter(|h| !h.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    if headers.is_empty() {
        return Err(AuthError::Malformed(
            "SignedHeaders must not be empty".into(),
        ));
    }
    if !headers.iter().any(|h| h == "host") {
        return Err(AuthError::Malformed(
            "the host header must be signed".into(),
        ));
    }
    Ok(headers)
}

/// Verification policy.
#[derive(Debug, Clone)]
pub struct VerifyOptions {
    pub region: String,
    pub service: &'static str,
    pub max_skew: chrono::Duration,
    pub now: DateTime<Utc>,
}

/// Verify a parsed signature against the request and the caller's secret.
pub fn verify(
    parts: &Parts,
    signed: &SignedRequest,
    secret: &str,
    options: &VerifyOptions,
) -> Result<SigningContext, AuthError> {
    if signed.scope.service != options.service {
        return Err(AuthError::Malformed(format!(
            "credential scope service must be '{}'",
            options.service
        )));
    }
    if signed.scope.region != options.region {
        return Err(AuthError::WrongRegion {
            expected: options.region.clone(),
            got: signed.scope.region.clone(),
        });
    }
    if !signed.amz_date.starts_with(&signed.scope.date) {
        return Err(AuthError::Malformed(
            "credential scope date does not match the request date".into(),
        ));
    }
    match signed.style {
        AuthStyle::Header => {
            let skew = (options.now - signed.timestamp).abs();
            if skew > options.max_skew {
                return Err(AuthError::RequestTimeTooSkewed);
            }
        }
        AuthStyle::Presigned { expires_secs } => {
            if signed.timestamp - options.max_skew > options.now {
                return Err(AuthError::AccessDenied("request is not yet valid".into()));
            }
            let expiry = signed.timestamp + chrono::Duration::seconds(expires_secs as i64);
            if options.now > expiry {
                return Err(AuthError::Expired);
            }
        }
    }

    let canonical = canonical_request(
        parts,
        &signed.signed_headers,
        &signed.payload_hash,
        matches!(signed.style, AuthStyle::Presigned { .. }),
    );
    let scope = signed.scope.render();
    let string_to_sign = format!(
        "{ALGORITHM}\n{}\n{scope}\n{}",
        signed.amz_date,
        sha256_hex(canonical.as_bytes())
    );
    let key = signing_key(secret, &signed.scope);
    let expected = hex::encode(hmac_sha256(&key, string_to_sign.as_bytes()));
    if !constant_time_eq(&expected, &signed.signature) {
        tracing::debug!(canonical_request = %canonical, "SigV4 signature mismatch");
        return Err(AuthError::SignatureDoesNotMatch);
    }
    Ok(SigningContext {
        key,
        amz_date: signed.amz_date.clone(),
        scope,
        seed_signature: signed.signature.clone(),
    })
}

#[cfg(test)]
mod tests;
