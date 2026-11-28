//! S3 error documents and the mapping from domain / auth errors.

use axum::body::Body;
use axum::response::Response;
use http::{HeaderName, HeaderValue, StatusCode};
use storage_auth::sigv4::AuthError;
use storage_core::StorageError;

use crate::xml::XmlWriter;

#[derive(Debug, Clone)]
pub struct S3Error {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
    pub resource: Option<String>,
    /// Extra elements in the error document (e.g. `<BucketName>`).
    pub fields: Vec<(&'static str, String)>,
    pub headers: Vec<(HeaderName, String)>,
}

impl S3Error {
    pub fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            resource: None,
            fields: Vec::new(),
            headers: Vec::new(),
        }
    }

    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "InvalidArgument", message)
    }

    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "InvalidRequest", message)
    }

    pub fn malformed_xml(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "MalformedXML", message)
    }

    pub fn not_implemented(what: &str) -> Self {
        Self::new(
            StatusCode::NOT_IMPLEMENTED,
            "NotImplemented",
            format!("{what} is not implemented by Jafari Storage yet"),
        )
    }

    pub fn access_denied(message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, "AccessDenied", message)
    }

    pub fn internal() -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "InternalError",
            "We encountered an internal error. Please try again.",
        )
    }

    fn field(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.fields.push((name, value.into()));
        self
    }

    fn header(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.headers
            .push((HeaderName::from_static(name), value.into()));
        self
    }

    pub fn with_resource(mut self, resource: String) -> Self {
        if self.resource.is_none() {
            self.resource = Some(resource);
        }
        self
    }

    pub fn into_response(self, request_id: &str, is_head: bool) -> Response {
        let mut builder = Response::builder().status(self.status);
        for (name, value) in &self.headers {
            if let Ok(value) = HeaderValue::from_str(value) {
                builder = builder.header(name, value);
            }
        }
        // HEAD responses and 304 carry no body.
        if is_head || self.status == StatusCode::NOT_MODIFIED {
            return builder.body(Body::empty()).expect("valid error response");
        }
        let mut xml = XmlWriter::new();
        xml.open("Error");
        xml.element("Code", self.code);
        xml.element("Message", &self.message);
        for (name, value) in &self.fields {
            xml.element(name, value);
        }
        if let Some(resource) = &self.resource {
            xml.element("Resource", resource);
        }
        xml.element("RequestId", request_id);
        xml.close("Error");
        builder
            .header(http::header::CONTENT_TYPE, "application/xml")
            .body(Body::from(xml.finish()))
            .expect("valid error response")
    }
}

impl From<StorageError> for S3Error {
    fn from(err: StorageError) -> Self {
        use StorageError as E;
        let msg = err.to_string();
        match err {
            E::NoSuchBucket { bucket } => {
                Self::new(StatusCode::NOT_FOUND, "NoSuchBucket", msg).field("BucketName", bucket)
            }
            E::NoSuchKey {
                key,
                delete_marker_version,
                ..
            } => {
                let mut e = Self::new(StatusCode::NOT_FOUND, "NoSuchKey", msg).field("Key", key);
                if let Some(version) = delete_marker_version {
                    e = e
                        .header("x-amz-delete-marker", "true")
                        .header("x-amz-version-id", version);
                }
                e
            }
            E::NoSuchVersion {
                key, version_id, ..
            } => Self::new(StatusCode::NOT_FOUND, "NoSuchVersion", msg)
                .field("Key", key)
                .field("VersionId", version_id),
            E::NoSuchUpload { upload_id } => {
                Self::new(StatusCode::NOT_FOUND, "NoSuchUpload", msg).field("UploadId", upload_id)
            }
            E::MethodNotAllowed {
                delete_marker_version,
            } => {
                let mut e = Self::new(StatusCode::METHOD_NOT_ALLOWED, "MethodNotAllowed", msg);
                if let Some(version) = delete_marker_version {
                    e = e
                        .header("x-amz-delete-marker", "true")
                        .header("x-amz-version-id", version);
                }
                e
            }
            E::BucketAlreadyExists { bucket } => {
                Self::new(StatusCode::CONFLICT, "BucketAlreadyExists", msg)
                    .field("BucketName", bucket)
            }
            E::BucketAlreadyOwnedByYou { bucket } => {
                Self::new(StatusCode::CONFLICT, "BucketAlreadyOwnedByYou", msg)
                    .field("BucketName", bucket)
            }
            E::BucketNotEmpty { bucket } => {
                Self::new(StatusCode::CONFLICT, "BucketNotEmpty", msg).field("BucketName", bucket)
            }
            E::InvalidLocationConstraint(_) => {
                Self::new(StatusCode::BAD_REQUEST, "InvalidLocationConstraint", msg)
            }
            E::InvalidBucketName { bucket, .. } => {
                Self::new(StatusCode::BAD_REQUEST, "InvalidBucketName", msg)
                    .field("BucketName", bucket)
            }
            E::KeyTooLong => Self::new(StatusCode::BAD_REQUEST, "KeyTooLongError", msg),
            E::InvalidArgument(_) => Self::invalid_argument(msg),
            E::InvalidRequest(_) => Self::invalid_request(msg),
            E::InvalidVersionId => Self::invalid_argument("Invalid version id specified"),
            E::MetadataTooLarge => Self::new(StatusCode::BAD_REQUEST, "MetadataTooLarge", msg),
            E::InvalidTag(_) => Self::new(StatusCode::BAD_REQUEST, "InvalidTag", msg),
            E::MalformedXml(_) => Self::malformed_xml(msg),
            E::InvalidStorageClass(_) => Self::new(
                StatusCode::BAD_REQUEST,
                "InvalidStorageClass",
                "The storage class you specified is not valid",
            ),
            E::InvalidObjectState { storage_class, .. } => {
                Self::new(StatusCode::FORBIDDEN, "InvalidObjectState", msg)
                    .field("StorageClass", storage_class)
            }
            E::RestoreAlreadyInProgress => Self::new(
                StatusCode::CONFLICT,
                "RestoreAlreadyInProgress",
                "Object restore is already in progress",
            ),
            E::EntityTooLarge { max } => Self::new(StatusCode::BAD_REQUEST, "EntityTooLarge", msg)
                .field("MaxSizeAllowed", max.to_string()),
            E::EntityTooSmall => Self::new(StatusCode::BAD_REQUEST, "EntityTooSmall", msg),
            E::IncompleteBody { .. } | E::Body(_) => {
                Self::new(StatusCode::BAD_REQUEST, "IncompleteBody", msg)
            }
            E::BadDigest | E::ChecksumMismatch { .. } => {
                Self::new(StatusCode::BAD_REQUEST, "BadDigest", msg)
            }
            E::ContentSha256Mismatch => {
                Self::new(StatusCode::BAD_REQUEST, "XAmzContentSHA256Mismatch", msg)
            }
            E::PayloadSignatureMismatch => {
                Self::new(StatusCode::FORBIDDEN, "SignatureDoesNotMatch", msg)
            }
            E::MalformedBody(_) => Self::invalid_request(msg),
            E::InvalidPart(_) => Self::new(StatusCode::BAD_REQUEST, "InvalidPart", msg),
            E::InvalidPartOrder => Self::new(StatusCode::BAD_REQUEST, "InvalidPartOrder", msg),
            E::PreconditionFailed => {
                Self::new(StatusCode::PRECONDITION_FAILED, "PreconditionFailed", msg)
            }
            E::NotModified {
                etag,
                last_modified,
            } => Self::new(StatusCode::NOT_MODIFIED, "NotModified", msg)
                .header("etag", format!("\"{etag}\""))
                .header("last-modified", crate::xml::http_date(last_modified)),
            E::InvalidRange { object_size } => {
                Self::new(StatusCode::RANGE_NOT_SATISFIABLE, "InvalidRange", msg)
                    .field("ActualObjectSize", object_size.to_string())
                    .header("content-range", format!("bytes */{object_size}"))
            }
            E::AccessDenied(_) => Self::access_denied("Access Denied"),
            E::InsufficientStorage => Self::new(
                StatusCode::INSUFFICIENT_STORAGE,
                "XJafariStorageFull",
                "Storage backend has reached its minimum free space threshold",
            ),
            // Same code and status as Ceph RGW.
            E::QuotaExceeded { .. } => Self::new(StatusCode::FORBIDDEN, "QuotaExceeded", msg),
            E::SlowDown => Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "SlowDown",
                "Please reduce your request rate.",
            )
            .header("retry-after", "1"),
            E::NotImplemented(what) => Self::not_implemented(what),
            // The detail (peer or backend address) stays in the server log.
            E::Unavailable(_) => Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "ServiceUnavailable",
                "A copy of the data is temporarily unreachable; please retry.",
            )
            .header("retry-after", "1"),
            E::Integrity { .. }
            | E::BlobUnavailable { .. }
            | E::Io(_)
            | E::Metadata(_)
            | E::Internal(_) => Self::internal(),
        }
    }
}

impl From<AuthError> for S3Error {
    fn from(err: AuthError) -> Self {
        let msg = err.to_string();
        match err {
            AuthError::Malformed(_) => {
                Self::new(StatusCode::BAD_REQUEST, "AuthorizationHeaderMalformed", msg)
            }
            AuthError::Unsupported(_) => Self::invalid_request(msg),
            AuthError::InvalidAccessKeyId => {
                Self::new(StatusCode::FORBIDDEN, "InvalidAccessKeyId", msg)
            }
            AuthError::SignatureDoesNotMatch => {
                Self::new(StatusCode::FORBIDDEN, "SignatureDoesNotMatch", msg)
            }
            AuthError::RequestTimeTooSkewed => {
                Self::new(StatusCode::FORBIDDEN, "RequestTimeTooSkewed", msg)
            }
            AuthError::Expired => Self::access_denied("Request has expired"),
            AuthError::WrongRegion { expected, .. } => {
                Self::new(StatusCode::BAD_REQUEST, "AuthorizationHeaderMalformed", msg)
                    .field("Region", expected.clone())
                    .header("x-amz-bucket-region", expected)
            }
            AuthError::MissingContentSha256 => Self::invalid_request(msg),
            AuthError::InvalidContentSha256 => Self::invalid_argument(msg),
            AuthError::AccessDenied(_) => Self::access_denied(msg),
            AuthError::InvalidToken => Self::new(
                StatusCode::BAD_REQUEST,
                "InvalidToken",
                "The provided token is malformed or otherwise invalid.",
            ),
            AuthError::ExpiredToken => Self::new(
                StatusCode::BAD_REQUEST,
                "ExpiredToken",
                "The provided token has expired.",
            ),
        }
    }
}
