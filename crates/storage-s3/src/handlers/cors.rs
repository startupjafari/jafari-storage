//! Get/Put/DeleteBucketCors.

use axum::body::Body;
use axum::response::Response;
use http::StatusCode;
use storage_core::bucket::cors::{CorsConfiguration, CorsRule};

use super::{Call, empty_response, xml_response};
use crate::auth::{prepare_payload, read_small_body};
use crate::error::S3Error;
use crate::xml::{self, CorsConfigurationXml, XmlWriter};

/// S3 caps the configuration document at 64 KiB.
const MAX_CORS_DOCUMENT: usize = 64 * 1024;

pub async fn get_bucket_cors(call: Call<'_>) -> Result<Response, S3Error> {
    let config = call
        .ctx
        .core()
        .get_bucket_cors(call.rc, call.ctx.target.bucket())
        .await?
        .ok_or_else(|| {
            S3Error::new(
                StatusCode::NOT_FOUND,
                "NoSuchCORSConfiguration",
                "The CORS configuration does not exist",
            )
        })?;
    let mut out = XmlWriter::new();
    out.root("CORSConfiguration");
    for rule in &config.rules {
        out.open("CORSRule");
        out.element_opt("ID", rule.id.as_deref());
        for (name, values) in [
            ("AllowedHeader", &rule.allowed_headers),
            ("AllowedMethod", &rule.allowed_methods),
            ("AllowedOrigin", &rule.allowed_origins),
            ("ExposeHeader", &rule.expose_headers),
        ] {
            for value in values {
                out.element(name, value);
            }
        }
        if let Some(max_age) = rule.max_age_seconds {
            out.element("MaxAgeSeconds", &max_age.to_string());
        }
        out.close("CORSRule");
    }
    out.close("CORSConfiguration");
    Ok(xml_response(StatusCode::OK, out.finish()))
}

pub async fn put_bucket_cors(call: Call<'_>, body: Body) -> Result<Response, S3Error> {
    let payload = prepare_payload(body, call.ctx.headers(), call.auth)?;
    let body = read_small_body(payload, MAX_CORS_DOCUMENT).await?;
    let document: CorsConfigurationXml = xml::parse(&body)?;
    let config = CorsConfiguration {
        rules: document
            .rules
            .into_iter()
            .map(|rule| CorsRule {
                id: rule.id.filter(|id| !id.is_empty()),
                allowed_origins: rule.allowed_origins,
                allowed_methods: rule.allowed_methods,
                allowed_headers: rule.allowed_headers,
                expose_headers: rule.expose_headers,
                max_age_seconds: rule.max_age_seconds,
            })
            .collect(),
    };
    call.ctx
        .core()
        .put_bucket_cors(call.rc, call.ctx.target.bucket(), &config)
        .await?;
    Ok(empty_response(StatusCode::OK))
}

pub async fn delete_bucket_cors(call: Call<'_>) -> Result<Response, S3Error> {
    call.ctx
        .core()
        .delete_bucket_cors(call.rc, call.ctx.target.bucket())
        .await?;
    Ok(empty_response(StatusCode::NO_CONTENT))
}
