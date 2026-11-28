//! PostObject: browser-based uploads through an HTML form.
//!
//! The request is `multipart/form-data` addressed to the bucket. Its fields
//! carry the object key, attributes and a signed POST policy; the `file`
//! field — which must come last — carries the bytes and is streamed straight
//! into the core. Fields after `file` are ignored, as in S3.
//!
//! Authentication does not use the `Authorization` header: the form's
//! `x-amz-signature` signs the policy, and the policy constrains the form.

use std::pin::Pin;
use std::task::{Context, Poll};

use axum::body::Body;
use axum::response::Response;
use bytes::Bytes;
use chrono::Utc;
use futures::{Stream, StreamExt};
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use storage_auth::S3Action;
use storage_auth::post_policy::{PolicyError, PostPolicy};
use storage_auth::sigv4::{self, AuthError, VerifyOptions};
use storage_core::StorageError;
use storage_core::governor::TransferClass;
use storage_core::object::{PayloadIntegrity, PutObjectInput};
use storage_core::ports::WritePrecondition;
use storage_core::types::{ByteStream, KeyStatus, RequestContext, Tag};

use super::Ctx;
use crate::auth::checksum_spec;
use crate::error::S3Error;
use crate::headers::{header_str, object_attributes, reject_unsupported_write_headers};
use crate::xml::{self, Tagging, XmlWriter, quoted_etag};

/// Most bytes all non-file fields together may take.
const MAX_FIELDS_BYTES: usize = 256 * 1024;
/// Most non-file fields a form may have.
const MAX_FIELDS: usize = 200;

/// Form fields that become object attributes, read through the same code as
/// the equivalent PutObject headers.
const ATTRIBUTE_FIELDS: &[&str] = &[
    "content-type",
    "cache-control",
    "content-disposition",
    "content-encoding",
    "content-language",
    "expires",
    "x-amz-storage-class",
    "x-jafari-intent",
    "x-amz-checksum-algorithm",
    "x-amz-website-redirect-location",
];
const ATTRIBUTE_PREFIXES: &[&str] = &[
    "x-amz-meta-",
    "x-amz-checksum-",
    "x-amz-server-side-encryption",
    "x-amz-object-lock-",
];

fn malformed_post() -> S3Error {
    S3Error::new(
        StatusCode::BAD_REQUEST,
        "MalformedPOSTRequest",
        "The body of your POST request is not well-formed multipart/form-data.",
    )
}

/// The form fields preceding `file`, with lower-cased names.
struct Form {
    fields: Vec<(String, String)>,
}

impl Form {
    fn get(&self, name: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

/// Read fields up to (not including) the `file` field's bytes.
async fn read_form(
    multipart: &mut multer::Multipart<'static>,
) -> Result<(Form, Option<multer::Field<'static>>), S3Error> {
    let mut fields: Vec<(String, String)> = Vec::new();
    let mut total = 0usize;
    while let Some(mut field) = multipart.next_field().await.map_err(|err| {
        tracing::debug!(error = %err, "malformed multipart body");
        malformed_post()
    })? {
        let name = field.name().unwrap_or_default().to_ascii_lowercase();
        if name == "file" {
            return Ok((Form { fields }, Some(field)));
        }
        if fields.len() >= MAX_FIELDS {
            return Err(S3Error::invalid_argument("the form has too many fields"));
        }
        if fields.iter().any(|(n, _)| *n == name) {
            return Err(S3Error::invalid_argument(format!(
                "the form field '{name}' appears more than once"
            )));
        }
        let mut value = Vec::new();
        while let Some(chunk) = field.chunk().await.map_err(|_| malformed_post())? {
            total += chunk.len();
            if total > MAX_FIELDS_BYTES {
                return Err(S3Error::new(
                    StatusCode::BAD_REQUEST,
                    "MaxPostPreDataLengthExceeded",
                    "Your POST request fields preceding the upload file were too large.",
                ));
            }
            value.extend_from_slice(&chunk);
        }
        let value = String::from_utf8(value)
            .map_err(|_| S3Error::invalid_argument(format!("form field '{name}' is not UTF-8")))?;
        fields.push((name, value));
    }
    Ok((Form { fields }, None))
}

fn policy_error(err: PolicyError) -> S3Error {
    match err {
        PolicyError::Malformed(_) => S3Error::new(
            StatusCode::BAD_REQUEST,
            "InvalidPolicyDocument",
            err.to_string(),
        ),
        _ => S3Error::access_denied(err.to_string()),
    }
}

/// Turn attribute fields into a header map so they are validated exactly
/// like PutObject headers.
fn attribute_headers(form: &Form) -> Result<HeaderMap, S3Error> {
    let mut headers = HeaderMap::new();
    for (name, value) in &form.fields {
        let wanted = ATTRIBUTE_FIELDS.contains(&name.as_str())
            || ATTRIBUTE_PREFIXES.iter().any(|p| name.starts_with(p));
        if !wanted {
            continue;
        }
        let header = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| S3Error::invalid_argument(format!("invalid form field name '{name}'")))?;
        let value = HeaderValue::from_str(value).map_err(|_| {
            S3Error::invalid_argument(format!("form field '{name}' has an invalid value"))
        })?;
        headers.insert(header, value);
    }
    Ok(headers)
}

fn tags(form: &Form) -> Result<Vec<Tag>, S3Error> {
    let Some(document) = form.get("tagging") else {
        return Ok(Vec::new());
    };
    let tagging: Tagging = xml::parse(document.as_bytes())?;
    Ok(tagging
        .tag_set
        .tags
        .into_iter()
        .map(|t| Tag {
            key: t.key,
            value: t.value,
        })
        .collect())
}

/// Browsers send a bare file name, older ones a full client path.
fn base_file_name(name: &str) -> &str {
    name.rsplit(['/', '\\']).next().unwrap_or(name)
}

/// Enforces `content-length-range` while the file streams.
struct SizeLimited {
    inner: ByteStream,
    seen: u64,
    min: u64,
    max: u64,
    done: bool,
}

impl Stream for SizeLimited {
    type Item = Result<Bytes, StorageError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.done {
            return Poll::Ready(None);
        }
        match self.inner.poll_next_unpin(cx) {
            Poll::Ready(Some(Ok(chunk))) => {
                self.seen += chunk.len() as u64;
                if self.seen > self.max {
                    self.done = true;
                    return Poll::Ready(Some(Err(StorageError::EntityTooLarge { max: self.max })));
                }
                Poll::Ready(Some(Ok(chunk)))
            }
            Poll::Ready(None) => {
                self.done = true;
                if self.seen < self.min {
                    return Poll::Ready(Some(Err(StorageError::EntityTooSmall)));
                }
                Poll::Ready(None)
            }
            other => other,
        }
    }
}

/// The `Location` of the new object, in the addressing style of the
/// request: `http(s)://host/bucket/key` or `http(s)://bucket.domain/key`.
fn object_location(
    headers: &HeaderMap,
    bucket: &str,
    key: &str,
    virtual_hosted: bool,
) -> Option<String> {
    let host = header_str(headers, "host")?;
    let scheme = match header_str(headers, "x-forwarded-proto") {
        Some(proto) if proto.eq_ignore_ascii_case("https") => "https",
        _ => "http",
    };
    let key = sigv4::uri_encode(key.as_bytes(), false);
    Some(if virtual_hosted {
        format!("{scheme}://{host}/{key}")
    } else {
        format!(
            "{scheme}://{host}/{}/{key}",
            sigv4::uri_encode(bucket.as_bytes(), true)
        )
    })
}

pub async fn post_object(ctx: Ctx<'_>, body: Body) -> Result<Response, S3Error> {
    let bucket = ctx.target.bucket().to_owned();
    let content_type = header_str(ctx.headers(), "content-type").unwrap_or_default();
    let boundary = multer::parse_boundary(content_type).map_err(|_| {
        S3Error::new(
            StatusCode::PRECONDITION_FAILED,
            "PreconditionFailed",
            "Bucket POST must be of the enclosure-type multipart/form-data",
        )
    })?;
    let mut multipart = multer::Multipart::new(body.into_data_stream(), boundary);
    let (form, file) = read_form(&mut multipart).await?;

    // ---- authentication: signature over the policy --------------------------
    let policy_b64 = form.get("policy").ok_or_else(|| {
        S3Error::access_denied(
            "Bucket POST must contain a signed policy; anonymous uploads are not allowed",
        )
    })?;
    if form.get("awsaccesskeyid").is_some() {
        return Err(AuthError::Unsupported(
            "Signature Version 2 is not supported; use Signature Version 4".into(),
        )
        .into());
    }
    let signed = sigv4::parse_post_signature(
        form.get("x-amz-algorithm"),
        form.get("x-amz-credential"),
        form.get("x-amz-date"),
        form.get("x-amz-signature"),
    )?;
    let policy = PostPolicy::decode(policy_b64).map_err(policy_error)?;
    let credentials = ctx
        .state
        .credentials
        .resolve(&signed.access_key_id)
        .await?
        .filter(|c| c.status == KeyStatus::Active)
        .ok_or(AuthError::InvalidAccessKeyId)?;
    let now = Utc::now();
    // Temporary credentials carry their session token as a form field
    // (which the policy must cover, like every field).
    credentials.check_session(form.get("x-amz-security-token"), now)?;
    sigv4::verify_post_signature(
        &signed,
        policy_b64,
        policy.expiration,
        &credentials.secret,
        &VerifyOptions {
            region: ctx.state.config.region.clone(),
            service: "s3",
            max_skew: ctx.state.config.max_clock_skew,
            now,
        },
    )?;
    policy
        .check(&form.fields, &bucket, now)
        .map_err(policy_error)?;
    let principal = &credentials.principal;
    crate::security::check_key_rate(ctx.state, &principal.access_key_id)?;

    // ---- the object ------------------------------------------------------------
    let mut key = form
        .get("key")
        .filter(|k| !k.is_empty())
        .ok_or_else(|| {
            S3Error::invalid_argument(
                "Bucket POST must contain a field named 'key'.  If it is specified, please check the order of the fields.",
            )
        })?
        .to_owned();
    let file = file.ok_or_else(|| {
        S3Error::invalid_argument("POST requires exactly one file upload per request.")
    })?;
    if key.contains("${filename}") {
        let name = base_file_name(file.file_name().unwrap_or_default());
        key = key.replace("${filename}", name);
    }
    // The bucket policy sees the final key, as for PutObject.
    crate::access::authorize(
        &ctx,
        Some(principal),
        S3Action::PutObject,
        Some(&bucket),
        Some(&key),
    )
    .await?;
    match form.get("acl") {
        None | Some("private" | "bucket-owner-full-control") => {}
        Some(_) => return Err(S3Error::not_implemented("ACLs other than private")),
    }
    let headers = attribute_headers(&form)?;
    reject_unsupported_write_headers(&headers)?;
    let attributes = object_attributes(&headers)?;
    let tags = tags(&form)?;
    let (checksum, _trailer) = checksum_spec(&headers)?;
    let status = match form.get("success_action_status") {
        Some("200") => StatusCode::OK,
        Some("201") => StatusCode::CREATED,
        _ => StatusCode::NO_CONTENT,
    };
    let redirect = form
        .get("success_action_redirect")
        .or_else(|| form.get("redirect"))
        .filter(|r| !r.is_empty())
        .map(str::to_owned);

    let (min, max) = policy
        .content_length_range()
        .unwrap_or((0, ctx.core().limits().max_object_size));
    let raw: ByteStream = Box::pin(file.map(|chunk| {
        chunk.map_err(|err| StorageError::Body(format!("form upload interrupted: {err}")))
    }));
    let body: ByteStream = Box::pin(SizeLimited {
        inner: raw,
        seen: 0,
        min,
        max,
        done: false,
    });

    let rc = RequestContext {
        tenant_id: principal.tenant_id.clone(),
        user_id: principal.user_id.clone(),
        access_key_id: Some(principal.access_key_id.clone()),
        request_id: ctx.request_id.to_owned(),
    };
    let _permit = ctx.state.governor.admit(TransferClass::Upload).await?;
    let output = ctx
        .core()
        .put_object(
            &rc,
            PutObjectInput {
                bucket: bucket.clone(),
                key: key.clone(),
                body,
                content_length: None,
                attributes,
                tags,
                integrity: PayloadIntegrity {
                    content_md5: None,
                    sha256: None,
                    checksum,
                },
                precondition: WritePrecondition::default(),
            },
        )
        .await?;
    metrics::counter!("jafari_bytes_received_total").increment(output.size);
    metrics::counter!("jafari_post_uploads_total").increment(1);

    let etag = quoted_etag(&output.etag);
    let location = object_location(ctx.headers(), &bucket, &key, ctx.target.virtual_hosted);
    let mut response = Response::builder();
    if let Some(version) = &output.version_id {
        response = response.header("x-amz-version-id", version);
    }
    response = response.header("etag", &etag);

    if let Some(redirect) = redirect {
        let separator = if redirect.contains('?') { '&' } else { '?' };
        let target = format!(
            "{redirect}{separator}bucket={}&key={}&etag={}",
            sigv4::uri_encode(bucket.as_bytes(), true),
            sigv4::uri_encode(key.as_bytes(), true),
            sigv4::uri_encode(etag.as_bytes(), true),
        );
        let target = HeaderValue::from_str(&target)
            .map_err(|_| S3Error::invalid_argument("success_action_redirect is not a valid URL"))?;
        return Ok(response
            .status(StatusCode::SEE_OTHER)
            .header(http::header::LOCATION, target)
            .body(Body::empty())
            .expect("valid response"));
    }
    if let Some(location) = &location
        && let Ok(value) = HeaderValue::from_str(location)
    {
        response = response.header(http::header::LOCATION, value);
    }
    if status == StatusCode::CREATED {
        let mut out = XmlWriter::new();
        out.open("PostResponse");
        out.element_opt("Location", location.as_deref());
        out.element("Bucket", &bucket);
        out.element("Key", &key);
        out.element("ETag", &etag);
        out.close("PostResponse");
        return Ok(response
            .status(status)
            .header(http::header::CONTENT_TYPE, "application/xml")
            .body(Body::from(out.finish()))
            .expect("valid response"));
    }
    Ok(response
        .status(status)
        .body(Body::empty())
        .expect("valid response"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names_lose_client_paths() {
        assert_eq!(base_file_name("photo.jpg"), "photo.jpg");
        assert_eq!(base_file_name("C:\\Users\\me\\photo.jpg"), "photo.jpg");
        assert_eq!(base_file_name("/home/me/photo.jpg"), "photo.jpg");
        assert_eq!(base_file_name(""), "");
    }

    #[tokio::test]
    async fn size_limits_apply_while_streaming() {
        async fn run(chunks: &[&'static [u8]], min: u64, max: u64) -> Result<u64, StorageError> {
            let inner: ByteStream = Box::pin(futures::stream::iter(
                chunks
                    .iter()
                    .map(|c| Ok(Bytes::from_static(c)))
                    .collect::<Vec<_>>(),
            ));
            let mut limited = SizeLimited {
                inner,
                seen: 0,
                min,
                max,
                done: false,
            };
            let mut total = 0;
            while let Some(chunk) = limited.next().await {
                total += chunk?.len() as u64;
            }
            Ok(total)
        }
        assert_eq!(run(&[b"abc", b"de"], 1, 5).await.unwrap(), 5);
        assert!(matches!(
            run(&[b"abc", b"def"], 0, 5).await,
            Err(StorageError::EntityTooLarge { max: 5 })
        ));
        assert!(matches!(
            run(&[b"a"], 2, 5).await,
            Err(StorageError::EntityTooSmall)
        ));
        assert!(matches!(
            run(&[], 1, 5).await,
            Err(StorageError::EntityTooSmall)
        ));
    }
}
