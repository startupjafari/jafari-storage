//! Entry points for fuzz targets (`fuzz/`), enabled by the `fuzzing`
//! feature. Each function feeds untrusted bytes through the same parsing
//! and validation code a request takes, and must never panic.

use http::{HeaderMap, HeaderName, HeaderValue, Method, Uri};
use storage_core::bucket::cors::{CorsConfiguration, CorsRule};
use storage_core::bucket::lifecycle::LifecycleConfiguration;
use storage_core::storage_class::StorageClasses;

use crate::handlers::lifecycle::convert_rule;
use crate::request::{Operation, Target};
use crate::{headers, xml};

/// Every XML request document the S3 API accepts, plus the conversions and
/// validations that follow parsing.
pub fn xml_bodies(data: &[u8]) {
    let _ = xml::parse::<xml::CreateBucketConfiguration>(data);
    let _ = xml::parse::<xml::VersioningConfiguration>(data);
    let _ = xml::parse::<xml::Delete>(data);
    let _ = xml::parse::<xml::CompleteMultipartUpload>(data);
    let _ = xml::parse::<xml::Tagging>(data);
    if let Ok(document) = xml::parse::<xml::RestoreRequestXml>(data) {
        let _ = document.into_request();
    }
    if let Ok(document) = xml::parse::<xml::CorsConfigurationXml>(data) {
        let config = CorsConfiguration {
            rules: document
                .rules
                .into_iter()
                .map(|rule| CorsRule {
                    id: rule.id,
                    allowed_origins: rule.allowed_origins,
                    allowed_methods: rule.allowed_methods,
                    allowed_headers: rule.allowed_headers,
                    expose_headers: rule.expose_headers,
                    max_age_seconds: rule.max_age_seconds,
                })
                .collect(),
        };
        if config.validate().is_ok() {
            let _ = config.find_rule("https://app.example.com", "PUT", &["content-type".into()]);
        }
    }
    if let Ok(document) = xml::parse::<xml::LifecycleConfigurationXml>(data) {
        let rules: Result<Vec<_>, _> = document.rules.into_iter().map(convert_rule).collect();
        if let Ok(rules) = rules {
            let config = LifecycleConfiguration { rules };
            if config.validate().is_ok() {
                // Transition targets against the default and the strictest
                // storage-class configuration.
                let _ = config.check_storage_classes(&StorageClasses::default());
                let _ = config.check_storage_classes(&StorageClasses::standard_only());
            }
        }
    }
}

/// Request routing: a URI with query string, a method and headers
/// (including `Host`, for virtual-hosted style), as `Target::from_request`
/// and `Operation::identify` see them.
pub fn request_target(method: &[u8], uri: &str, headers: &HeaderMap) {
    let Ok(uri) = uri.parse::<Uri>() else {
        return;
    };
    let domains = ["s3.example.com".to_owned(), "localhost".to_owned()];
    if let Some(host) = crate::request::request_host(&uri, headers) {
        let _ = crate::request::virtual_host_bucket(host, &domains);
        let _ = crate::request::normalize_virtual_host_domain(host);
    }
    let Ok(target) = Target::from_request(&uri, headers, &domains) else {
        return;
    };
    let method = Method::from_bytes(method).unwrap_or(Method::GET);
    let _ = Operation::identify(&method, &target, headers);
    let _ = headers::version_id(&target.query);
}

/// Header parsers: ranges, conditions, preconditions, metadata and tags.
pub fn request_headers(headers: &HeaderMap) {
    if let Some(range) = headers::range(headers) {
        for size in [0, 1, 1000, u64::MAX] {
            let _ = range.resolve(size);
        }
    }
    let _ = headers::read_conditions(headers);
    let _ = headers::copy_source_conditions(headers);
    let _ = headers::copy_source_range(headers);
    let _ = headers::write_precondition(headers);
    let _ = headers::object_attributes(headers);
    let _ = headers::tagging_header(headers);
    let _ = headers::wants_restore_status(headers);
    let _ = headers::reject_unsupported_write_headers(headers);
}

/// Build a header map from `name: value` lines, skipping invalid ones.
pub fn header_map(raw: &str) -> HeaderMap {
    let mut map = HeaderMap::new();
    for line in raw.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(name.trim().as_bytes()),
            HeaderValue::from_str(value.trim()),
        ) {
            map.append(name, value);
        }
    }
    map
}
