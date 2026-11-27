//! JTP error body (`docs/protocols/JTP-SPEC.md` §2.1).

use axum::Json;
use axum::response::{IntoResponse, Response};
use http::StatusCode;
use serde_json::json;
use storage_core::StorageError;
use storage_s3::S3Error;

#[derive(Debug)]
pub struct JtpError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
    pub retryable: bool,
    pub retry_after: Option<String>,
    pub request_id: Option<String>,
}

impl JtpError {
    pub fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            retryable: status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS,
            retry_after: None,
            request_id: None,
        }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "InvalidArgument", message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, "NotFound", message)
    }

    pub fn conflict(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, code, message)
    }

    pub fn with_request_id(mut self, id: &str) -> Self {
        self.request_id.get_or_insert_with(|| id.to_owned());
        self
    }
}

impl From<S3Error> for JtpError {
    fn from(err: S3Error) -> Self {
        let retry_after = err
            .headers
            .iter()
            .find(|(name, _)| name == http::header::RETRY_AFTER)
            .map(|(_, v)| v.clone());
        Self {
            retryable: err.status.is_server_error() || err.code == "SlowDown",
            retry_after,
            status: err.status,
            code: err.code,
            message: err.message,
            request_id: None,
        }
    }
}

impl From<StorageError> for JtpError {
    fn from(err: StorageError) -> Self {
        S3Error::from(err).into()
    }
}

impl IntoResponse for JtpError {
    fn into_response(self) -> Response {
        let mut response = (
            self.status,
            Json(json!({
                "error": {
                    "code": self.code,
                    "message": self.message,
                    "requestId": self.request_id,
                    "retryable": self.retryable,
                }
            })),
        )
            .into_response();
        if let Some(value) = self.retry_after.and_then(|v| v.parse().ok()) {
            response
                .headers_mut()
                .insert(http::header::RETRY_AFTER, value);
        }
        response
    }
}

pub type JtpResult<T> = Result<T, JtpError>;
