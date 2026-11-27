//! Bucket CORS configuration: validation and rule matching.
//!
//! The rules follow Amazon S3 semantics: the first rule whose allowed origin,
//! allowed method and (for preflight requests) allowed headers all match the
//! request wins. Origins and headers may contain at most one `*` wildcard.
//! Origins and methods are matched case-sensitively, header names
//! case-insensitively.
//!
//! Turning a matched rule into HTTP headers is the protocol layer's job.

use serde::{Deserialize, Serialize};

use crate::errors::{Result, StorageError};

/// Most rules a bucket may hold (S3 limit).
pub const MAX_CORS_RULES: usize = 100;
/// Longest rule id S3 accepts.
pub const MAX_CORS_RULE_ID: usize = 255;
/// Methods a rule may allow.
pub const CORS_METHODS: [&str; 5] = ["GET", "PUT", "POST", "DELETE", "HEAD"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CorsConfiguration {
    pub rules: Vec<CorsRule>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CorsRule {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub allowed_origins: Vec<String>,
    pub allowed_methods: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_headers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expose_headers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_age_seconds: Option<u32>,
}

/// A rule that matched a request, plus the origin value to send back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CorsMatch<'a> {
    pub rule: &'a CorsRule,
    /// `true` when the rule allows any origin (`*`): the response then
    /// carries `Access-Control-Allow-Origin: *` and no credentials flag.
    pub any_origin: bool,
}

fn invalid(message: String) -> StorageError {
    StorageError::InvalidRequest(message)
}

/// Every value ends up in a response header, so only visible ASCII is
/// accepted (no spaces, no control characters).
fn check_token(kind: &str, value: &str) -> Result<()> {
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(invalid(format!(
            "{kind} \"{value}\" must be non-empty visible ASCII without spaces"
        )));
    }
    Ok(())
}

fn check_wildcards(kind: &str, value: &str) -> Result<()> {
    if value.matches('*').count() > 1 {
        return Err(invalid(format!(
            "{kind} \"{value}\" can not have more than one wildcard."
        )));
    }
    Ok(())
}

impl CorsConfiguration {
    pub fn validate(&self) -> Result<()> {
        if self.rules.is_empty() || self.rules.len() > MAX_CORS_RULES {
            return Err(StorageError::MalformedXml(format!(
                "a CORS configuration must contain between 1 and {MAX_CORS_RULES} rules"
            )));
        }
        for rule in &self.rules {
            rule.validate()?;
        }
        Ok(())
    }

    /// The first rule allowing `origin` to use `method` with the given
    /// (lower-cased) request headers. Actual (non-preflight) requests pass no
    /// headers: S3 checks `AllowedHeader` only during preflight.
    pub fn find_rule<'a>(
        &'a self,
        origin: &str,
        method: &str,
        request_headers: &[String],
    ) -> Option<CorsMatch<'a>> {
        self.rules
            .iter()
            .find_map(|rule| rule.matches(origin, method, request_headers))
    }
}

impl CorsRule {
    pub fn validate(&self) -> Result<()> {
        if let Some(id) = &self.id
            && id.len() > MAX_CORS_RULE_ID
        {
            return Err(invalid(format!(
                "a CORS rule ID can be at most {MAX_CORS_RULE_ID} characters"
            )));
        }
        if self.allowed_origins.is_empty() || self.allowed_methods.is_empty() {
            return Err(StorageError::MalformedXml(
                "every CORS rule needs at least one AllowedOrigin and one AllowedMethod".into(),
            ));
        }
        for origin in &self.allowed_origins {
            check_token("AllowedOrigin", origin)?;
            check_wildcards("AllowedOrigin", origin)?;
        }
        for method in &self.allowed_methods {
            if !CORS_METHODS.contains(&method.as_str()) {
                return Err(invalid(format!(
                    "Found unsupported HTTP method in CORS config. Unsupported method is {method}"
                )));
            }
        }
        for header in &self.allowed_headers {
            check_token("AllowedHeader", header)?;
            check_wildcards("AllowedHeader", header)?;
        }
        for header in &self.expose_headers {
            check_token("ExposeHeader", header)?;
            if header.contains('*') {
                return Err(invalid(format!(
                    "ExposeHeader \"{header}\" contains wildcard. We currently do not support wildcard for ExposeHeader."
                )));
            }
        }
        Ok(())
    }

    fn matches<'a>(
        &'a self,
        origin: &str,
        method: &str,
        request_headers: &[String],
    ) -> Option<CorsMatch<'a>> {
        let matched_origin = self
            .allowed_origins
            .iter()
            .find(|pattern| wildcard_match(pattern, origin, false))?;
        if !self.allowed_methods.iter().any(|m| m == method) {
            return None;
        }
        let headers_allowed = request_headers.iter().all(|header| {
            self.allowed_headers
                .iter()
                .any(|pattern| wildcard_match(pattern, header, true))
        });
        headers_allowed.then_some(CorsMatch {
            rule: self,
            any_origin: matched_origin == "*",
        })
    }
}

/// Match `value` against `pattern`, which may contain one `*` standing for
/// any (possibly empty) sequence of characters.
fn wildcard_match(pattern: &str, value: &str, ignore_case: bool) -> bool {
    let (pattern, value) = if ignore_case {
        (pattern.to_ascii_lowercase(), value.to_ascii_lowercase())
    } else {
        (pattern.to_owned(), value.to_owned())
    };
    match pattern.split_once('*') {
        None => pattern == value,
        Some((prefix, suffix)) => {
            value.len() >= prefix.len() + suffix.len()
                && value.starts_with(prefix)
                && value.ends_with(suffix)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(origins: &[&str], methods: &[&str], headers: &[&str]) -> CorsRule {
        CorsRule {
            id: None,
            allowed_origins: origins.iter().map(|s| s.to_string()).collect(),
            allowed_methods: methods.iter().map(|s| s.to_string()).collect(),
            allowed_headers: headers.iter().map(|s| s.to_string()).collect(),
            expose_headers: vec!["ETag".into()],
            max_age_seconds: Some(600),
        }
    }

    fn headers(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn wildcards() {
        assert!(wildcard_match("*", "https://a.example", false));
        assert!(wildcard_match(
            "https://*.example.com",
            "https://app.example.com",
            false
        ));
        assert!(!wildcard_match(
            "https://*.example.com",
            "https://example.com",
            false
        ));
        assert!(!wildcard_match(
            "https://*.example.com",
            "http://app.example.com",
            false
        ));
        assert!(wildcard_match("x-amz-*", "x-amz-date", true));
        assert!(wildcard_match("Content-Type", "content-type", true));
        assert!(!wildcard_match(
            "https://A.example",
            "https://a.example",
            false
        ));
        // The prefix and suffix may not overlap.
        assert!(!wildcard_match("ab*ba", "aba", false));
    }

    #[test]
    fn first_matching_rule_wins() {
        let config = CorsConfiguration {
            rules: vec![
                rule(&["https://admin.example"], &["PUT", "DELETE"], &["*"]),
                rule(
                    &["https://*.example"],
                    &["GET", "PUT"],
                    &["content-type", "x-amz-*"],
                ),
                rule(&["*"], &["GET"], &[]),
            ],
        };
        config.validate().unwrap();

        let m = config
            .find_rule("https://admin.example", "PUT", &[])
            .unwrap();
        assert_eq!(m.rule.allowed_methods, ["PUT", "DELETE"]);
        assert!(!m.any_origin);

        let m = config
            .find_rule(
                "https://app.example",
                "PUT",
                &headers(&["content-type", "x-amz-date"]),
            )
            .unwrap();
        assert_eq!(m.rule.allowed_origins, ["https://*.example"]);

        // A header outside the allowed list fails the second rule; the third
        // does not allow PUT.
        assert!(
            config
                .find_rule("https://app.example", "PUT", &headers(&["authorization"]))
                .is_none()
        );

        let m = config
            .find_rule("https://elsewhere.test", "GET", &[])
            .unwrap();
        assert!(m.any_origin);
        assert!(
            config
                .find_rule("https://elsewhere.test", "GET", &headers(&["x"]))
                .is_none()
        );
        assert!(
            config
                .find_rule("https://elsewhere.test", "POST", &[])
                .is_none()
        );
    }

    #[test]
    fn validation() {
        let ok = CorsConfiguration {
            rules: vec![rule(&["*"], &["GET"], &[])],
        };
        ok.validate().unwrap();

        let empty = CorsConfiguration { rules: vec![] };
        assert!(empty.validate().is_err());

        let too_many = CorsConfiguration {
            rules: vec![rule(&["*"], &["GET"], &[]); MAX_CORS_RULES + 1],
        };
        assert!(too_many.validate().is_err());

        for bad in [
            rule(&[], &["GET"], &[]),
            rule(&["*"], &[], &[]),
            rule(&["*"], &["PATCH"], &[]),
            rule(&["*"], &["get"], &[]),
            rule(&["https://*.*.example"], &["GET"], &[]),
            rule(&["https://a.example\r\nx: y"], &["GET"], &[]),
            rule(&["*"], &["GET"], &["x-*-*"]),
            rule(&["*"], &["GET"], &["has space"]),
        ] {
            let config = CorsConfiguration {
                rules: vec![bad.clone()],
            };
            assert!(config.validate().is_err(), "{bad:?} must be rejected");
        }

        let mut wildcard_expose = rule(&["*"], &["GET"], &[]);
        wildcard_expose.expose_headers = vec!["x-amz-*".into()];
        assert!(
            CorsConfiguration {
                rules: vec![wildcard_expose]
            }
            .validate()
            .is_err()
        );

        let mut long_id = rule(&["*"], &["GET"], &[]);
        long_id.id = Some("x".repeat(MAX_CORS_RULE_ID + 1));
        assert!(
            CorsConfiguration {
                rules: vec![long_id]
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn round_trips_through_json() {
        let config = CorsConfiguration {
            rules: vec![rule(&["https://*.example"], &["GET", "PUT"], &["*"])],
        };
        let json = serde_json::to_string(&config).unwrap();
        assert_eq!(
            serde_json::from_str::<CorsConfiguration>(&json).unwrap(),
            config
        );
    }
}
