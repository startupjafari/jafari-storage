//! POST policy documents for browser-based uploads.
//!
//! A policy is a base64-encoded JSON document:
//!
//! ```json
//! { "expiration": "2026-12-01T12:00:00.000Z",
//!   "conditions": [
//!     {"bucket": "media"},
//!     ["starts-with", "$key", "posts/123/"],
//!     ["content-length-range", 1, 10485760],
//!     {"x-amz-credential": "…"}, {"x-amz-algorithm": "AWS4-HMAC-SHA256"},
//!     {"x-amz-date": "…"} ] }
//! ```
//!
//! Rules (Amazon S3 semantics):
//! * every condition must hold; a condition on a field the form does not
//!   contain is evaluated against the empty string,
//! * every form field — except `x-amz-signature`, `file`, `policy` and
//!   `x-ignore-*` — must be covered by a condition,
//! * field names are case-insensitive, values case-sensitive.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use chrono::{DateTime, Utc};
use serde_json::Value;
use thiserror::Error;

/// Largest policy document accepted (base64 text).
pub const MAX_POLICY_BYTES: usize = 20 * 1024;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum PolicyError {
    #[error("Invalid Policy: {0}")]
    Malformed(String),
    #[error("Invalid according to Policy: Policy expired.")]
    Expired,
    #[error("Invalid according to Policy: Policy Condition failed: {0}")]
    ConditionFailed(String),
    #[error("Invalid according to Policy: Extra input fields: {0}")]
    ExtraField(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Condition {
    /// Field equals the value exactly.
    Eq { field: String, value: String },
    /// Field starts with the prefix (an empty prefix allows any value).
    StartsWith { field: String, prefix: String },
    /// Inclusive bounds of the uploaded file's size.
    ContentLengthRange { min: u64, max: u64 },
}

impl Condition {
    fn field(&self) -> Option<&str> {
        match self {
            Self::Eq { field, .. } | Self::StartsWith { field, .. } => Some(field),
            Self::ContentLengthRange { .. } => None,
        }
    }

    fn describe(&self) -> String {
        match self {
            Self::Eq { field, value } => format!("[\"eq\", \"${field}\", \"{value}\"]"),
            Self::StartsWith { field, prefix } => {
                format!("[\"starts-with\", \"${field}\", \"{prefix}\"]")
            }
            Self::ContentLengthRange { min, max } => {
                format!("[\"content-length-range\", {min}, {max}]")
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostPolicy {
    pub expiration: DateTime<Utc>,
    pub conditions: Vec<Condition>,
}

fn malformed(message: impl Into<String>) -> PolicyError {
    PolicyError::Malformed(message.into())
}

/// `"$key"` → `key`; names are compared lower-cased.
fn field_name(raw: &str) -> Result<String, PolicyError> {
    let name = raw
        .strip_prefix('$')
        .ok_or_else(|| malformed(format!("condition field '{raw}' must start with '$'")))?;
    if name.is_empty() {
        return Err(malformed("condition field name is empty"));
    }
    Ok(name.to_ascii_lowercase())
}

fn length_bound(value: &Value) -> Result<u64, PolicyError> {
    match value {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
    .ok_or_else(|| malformed("content-length-range bounds must be non-negative integers"))
}

fn parse_condition(value: &Value) -> Result<Condition, PolicyError> {
    match value {
        Value::Object(map) => {
            let mut entries = map.iter();
            let (Some((name, value)), None) = (entries.next(), entries.next()) else {
                return Err(malformed("an object condition must have exactly one field"));
            };
            let value = value.as_str().ok_or_else(|| {
                malformed(format!("the value of condition '{name}' must be a string"))
            })?;
            Ok(Condition::Eq {
                field: name.to_ascii_lowercase(),
                value: value.to_owned(),
            })
        }
        Value::Array(items) => {
            let op = items
                .first()
                .and_then(Value::as_str)
                .ok_or_else(|| malformed("a condition array must start with an operator"))?
                .to_ascii_lowercase();
            if items.len() != 3 {
                return Err(malformed(format!(
                    "condition '{op}' needs exactly two arguments"
                )));
            }
            if op == "content-length-range" {
                let (min, max) = (length_bound(&items[1])?, length_bound(&items[2])?);
                if min > max {
                    return Err(malformed(
                        "content-length-range minimum exceeds its maximum",
                    ));
                }
                return Ok(Condition::ContentLengthRange { min, max });
            }
            let (Some(field), Some(value)) = (items[1].as_str(), items[2].as_str()) else {
                return Err(malformed(format!(
                    "condition '{op}' needs string arguments"
                )));
            };
            let field = field_name(field)?;
            match op.as_str() {
                "eq" => Ok(Condition::Eq {
                    field,
                    value: value.to_owned(),
                }),
                "starts-with" => Ok(Condition::StartsWith {
                    field,
                    prefix: value.to_owned(),
                }),
                other => Err(malformed(format!("unknown condition operator '{other}'"))),
            }
        }
        _ => Err(malformed("conditions must be objects or arrays")),
    }
}

/// Form fields that never need a covering condition.
fn exempt(field: &str) -> bool {
    matches!(field, "x-amz-signature" | "file" | "policy") || field.starts_with("x-ignore-")
}

impl PostPolicy {
    /// Decode the `policy` form field.
    pub fn decode(policy_base64: &str) -> Result<Self, PolicyError> {
        if policy_base64.len() > MAX_POLICY_BYTES {
            return Err(malformed("the policy document is too large"));
        }
        let raw = BASE64
            .decode(policy_base64.trim())
            .map_err(|_| malformed("the policy is not valid base64"))?;
        let document: Value =
            serde_json::from_slice(&raw).map_err(|_| malformed("the policy is not valid JSON"))?;
        let expiration = document
            .get("expiration")
            .and_then(Value::as_str)
            .ok_or_else(|| malformed("the policy must contain an expiration"))?;
        let expiration = DateTime::parse_from_rfc3339(expiration)
            .map_err(|_| malformed("the policy expiration is not an ISO 8601 UTC timestamp"))?
            .with_timezone(&Utc);
        let conditions = document
            .get("conditions")
            .and_then(Value::as_array)
            .ok_or_else(|| malformed("the policy must contain a conditions array"))?
            .iter()
            .map(parse_condition)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            expiration,
            conditions,
        })
    }

    /// Check expiry, every field condition and field coverage.
    ///
    /// `fields` are the form fields preceding the file, with lower-cased
    /// names. `bucket` is the bucket addressed by the request URL.
    pub fn check(
        &self,
        fields: &[(String, String)],
        bucket: &str,
        now: DateTime<Utc>,
    ) -> Result<(), PolicyError> {
        if now > self.expiration {
            return Err(PolicyError::Expired);
        }
        let value_of = |field: &str| -> &str {
            if field == "bucket" {
                return bucket;
            }
            fields
                .iter()
                .find(|(name, _)| name == field)
                .map_or("", |(_, value)| value.as_str())
        };
        for condition in &self.conditions {
            let holds = match condition {
                Condition::Eq { field, value } => value_of(field) == value,
                Condition::StartsWith { field, prefix } => {
                    value_of(field).starts_with(prefix.as_str())
                }
                Condition::ContentLengthRange { .. } => true,
            };
            if !holds {
                return Err(PolicyError::ConditionFailed(condition.describe()));
            }
        }
        for (name, _) in fields {
            if exempt(name) {
                continue;
            }
            if !self
                .conditions
                .iter()
                .any(|c| c.field() == Some(name.as_str()))
            {
                return Err(PolicyError::ExtraField(name.clone()));
            }
        }
        Ok(())
    }

    /// The allowed file size: the intersection of all `content-length-range`
    /// conditions, or `None` when the policy sets no bound.
    pub fn content_length_range(&self) -> Option<(u64, u64)> {
        self.conditions.iter().fold(None, |acc, c| match c {
            Condition::ContentLengthRange { min, max } => Some(match acc {
                None => (*min, *max),
                Some((lo, hi)) => ((*min).max(lo), (*max).min(hi)),
            }),
            _ => acc,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(json: &str) -> String {
        BASE64.encode(json)
    }

    fn at(ts: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(ts).unwrap().into()
    }

    fn fields(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    const POLICY: &str = r#"{
        "expiration": "2026-12-01T12:00:00.000Z",
        "conditions": [
            {"bucket": "media"},
            ["starts-with", "$key", "posts/123/"],
            ["starts-with", "$Content-Type", "image/"],
            ["eq", "$success_action_status", "201"],
            ["content-length-range", 1, "1048576"],
            ["content-length-range", 0, 524288],
            {"x-amz-credential": "AK/20261201/us-east-1/s3/aws4_request"},
            {"x-amz-algorithm": "AWS4-HMAC-SHA256"},
            {"x-amz-date": "20261201T000000Z"}
        ]
    }"#;

    fn valid_fields() -> Vec<(String, String)> {
        fields(&[
            ("key", "posts/123/${filename}"),
            ("content-type", "image/png"),
            ("success_action_status", "201"),
            ("x-amz-credential", "AK/20261201/us-east-1/s3/aws4_request"),
            ("x-amz-algorithm", "AWS4-HMAC-SHA256"),
            ("x-amz-date", "20261201T000000Z"),
            ("policy", "…"),
            ("x-amz-signature", "…"),
            ("x-ignore-tracking", "1"),
        ])
    }

    #[test]
    fn accepts_a_matching_form() {
        let policy = PostPolicy::decode(&encode(POLICY)).unwrap();
        assert_eq!(policy.conditions.len(), 9);
        assert_eq!(policy.content_length_range(), Some((1, 524_288)));
        policy
            .check(&valid_fields(), "media", at("2026-12-01T11:00:00Z"))
            .unwrap();
    }

    #[test]
    fn rejects_violations() {
        let policy = PostPolicy::decode(&encode(POLICY)).unwrap();
        let now = at("2026-12-01T11:00:00Z");

        assert_eq!(
            policy.check(&valid_fields(), "media", at("2026-12-01T12:00:01Z")),
            Err(PolicyError::Expired)
        );
        assert!(matches!(
            policy.check(&valid_fields(), "other", now),
            Err(PolicyError::ConditionFailed(c)) if c.contains("$bucket")
        ));

        let mut wrong_key = valid_fields();
        wrong_key[0].1 = "posts/999/x".into();
        assert!(matches!(
            policy.check(&wrong_key, "media", now),
            Err(PolicyError::ConditionFailed(c)) if c.contains("$key")
        ));

        // A field with a condition that is missing from the form.
        let missing: Vec<_> = valid_fields()
            .into_iter()
            .filter(|(k, _)| k != "success_action_status")
            .collect();
        assert!(matches!(
            policy.check(&missing, "media", now),
            Err(PolicyError::ConditionFailed(_))
        ));

        // A field the policy does not mention.
        let mut extra = valid_fields();
        extra.push(("x-amz-meta-owner".into(), "mallory".into()));
        assert_eq!(
            policy.check(&extra, "media", now),
            Err(PolicyError::ExtraField("x-amz-meta-owner".into()))
        );
    }

    #[test]
    fn starts_with_empty_allows_anything() {
        let policy = PostPolicy::decode(&encode(
            r#"{"expiration":"2030-01-01T00:00:00Z","conditions":[["starts-with","$key",""]]}"#,
        ))
        .unwrap();
        policy
            .check(
                &fields(&[("key", "any/thing")]),
                "b",
                at("2029-01-01T00:00:00Z"),
            )
            .unwrap();
        assert_eq!(policy.content_length_range(), None);
    }

    #[test]
    fn malformed_documents() {
        for doc in [
            "not base64 !!!".to_owned(),
            encode("not json"),
            encode(r#"{"conditions":[]}"#),
            encode(r#"{"expiration":"tomorrow","conditions":[]}"#),
            encode(r#"{"expiration":"2030-01-01T00:00:00Z"}"#),
            encode(r#"{"expiration":"2030-01-01T00:00:00Z","conditions":[{"a":"1","b":"2"}]}"#),
            encode(r#"{"expiration":"2030-01-01T00:00:00Z","conditions":[["eq","key","x"]]}"#),
            encode(
                r#"{"expiration":"2030-01-01T00:00:00Z","conditions":[["matches","$key","x"]]}"#,
            ),
            encode(
                r#"{"expiration":"2030-01-01T00:00:00Z","conditions":[["content-length-range",10,1]]}"#,
            ),
            encode(
                r#"{"expiration":"2030-01-01T00:00:00Z","conditions":[["content-length-range",-1,1]]}"#,
            ),
            encode(r#"{"expiration":"2030-01-01T00:00:00Z","conditions":["eq"]}"#),
            "A".repeat(MAX_POLICY_BYTES + 4),
        ] {
            assert!(
                matches!(PostPolicy::decode(&doc), Err(PolicyError::Malformed(_))),
                "{doc} must be rejected"
            );
        }
    }
}
