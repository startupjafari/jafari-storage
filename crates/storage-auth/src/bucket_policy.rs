//! Bucket policies: a subset of the IAM policy language, evaluated with S3
//! semantics.
//!
//! ```json
//! { "Version": "2012-10-17",
//!   "Statement": [
//!     { "Sid": "PublicAvatars", "Effect": "Allow", "Principal": "*",
//!       "Action": "s3:GetObject", "Resource": "arn:aws:s3:::media/avatars/*" },
//!     { "Effect": "Deny", "Principal": "*", "Action": "s3:Delete*",
//!       "Resource": "arn:aws:s3:::media/archive/*",
//!       "Condition": { "NotIpAddress": { "aws:SourceIp": "10.0.0.0/8" } } } ] }
//! ```
//!
//! Supported: `Effect` Allow/Deny; `Principal` `"*"` or `{"AWS": …}` with `"*"`,
//! access key ids, role ARNs (`arn:jafari:iam::<tenant>:role/<name>`: every
//! STS session of that role) or assumed-role ARNs
//! (`arn:jafari:sts::<tenant>:assumed-role/<role>/<session name>`);
//! `Action`/`NotAction` and `Resource`/`NotResource` with
//! `*` and `?` wildcards; conditions `String(Not)Equals(IgnoreCase)`,
//! `String(Not)Like`, `(Not)IpAddress`, `Bool` on `aws:SourceIp`,
//! `aws:SecureTransport`, `aws:Referer`, `aws:UserAgent`, `s3:prefix` and
//! `aws:PrincipalArn` (the role ARN of STS sessions; absent for access keys).
//! Everything else (NotPrincipal, other principal types, unknown keys or
//! operators, `…IfExists`) is *rejected* when the policy is stored: silently
//! ignoring part of a security document would grant or deny more than its
//! author intended.
//!
//! Evaluation of one request: an explicit `Deny` wins; otherwise any `Allow`
//! allows; otherwise the policy does not decide ([`Decision::NotApplicable`]).

use std::net::IpAddr;

use serde_json::{Map, Value};
use thiserror::Error;

use crate::policy::S3Action;

/// S3's limit for bucket policy documents.
pub const MAX_POLICY_BYTES: usize = 20 * 1024;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
#[error("{0}")]
pub struct PolicyError(pub String);

fn err(message: impl Into<String>) -> PolicyError {
    PolicyError(message.into())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    Allow,
    Deny,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Deny,
    NotApplicable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Principals {
    Anyone,
    Keys(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Patterns {
    negated: bool,
    patterns: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConditionKey {
    SourceIp,
    SecureTransport,
    Referer,
    UserAgent,
    Prefix,
    PrincipalArn,
}

impl ConditionKey {
    fn parse(raw: &str) -> Result<Self, PolicyError> {
        Ok(match raw.to_ascii_lowercase().as_str() {
            "aws:sourceip" => Self::SourceIp,
            "aws:securetransport" => Self::SecureTransport,
            "aws:referer" => Self::Referer,
            "aws:useragent" => Self::UserAgent,
            "s3:prefix" => Self::Prefix,
            "aws:principalarn" => Self::PrincipalArn,
            _ => {
                return Err(err(format!(
                    "Policy has an unsupported condition key: {raw}"
                )));
            }
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StringOp {
    Equals,
    NotEquals,
    EqualsIgnoreCase,
    NotEqualsIgnoreCase,
    Like,
    NotLike,
}

impl StringOp {
    fn negated(self) -> bool {
        matches!(
            self,
            Self::NotEquals | Self::NotEqualsIgnoreCase | Self::NotLike
        )
    }

    fn matches(self, pattern: &str, value: &str) -> bool {
        match self {
            Self::Equals | Self::NotEquals => pattern == value,
            Self::EqualsIgnoreCase | Self::NotEqualsIgnoreCase => {
                pattern.eq_ignore_ascii_case(value)
            }
            Self::Like | Self::NotLike => glob(pattern, value, false),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Condition {
    String {
        op: StringOp,
        key: ConditionKey,
        values: Vec<String>,
    },
    Ip {
        negated: bool,
        networks: Vec<Cidr>,
    },
    Bool {
        key: ConditionKey,
        value: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Statement {
    effect: Effect,
    principals: Principals,
    actions: Patterns,
    resources: Patterns,
    conditions: Vec<Condition>,
}

/// A validated bucket policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BucketPolicy {
    statements: Vec<Statement>,
}

/// What the policy is evaluated against.
#[derive(Debug, Clone)]
pub struct RequestFacts<'a> {
    /// Access key id of the caller; `None` for anonymous requests.
    pub access_key_id: Option<&'a str>,
    /// STS sessions: the role ARN and the assumed-role ARN.
    pub role_arn: Option<&'a str>,
    pub session_arn: Option<&'a str>,
    pub action: S3Action,
    /// `arn:aws:s3:::bucket` or `arn:aws:s3:::bucket/key`.
    pub resource: &'a str,
    pub source_ip: Option<IpAddr>,
    pub secure_transport: bool,
    pub referer: Option<&'a str>,
    pub user_agent: Option<&'a str>,
    /// `prefix` of list requests.
    pub prefix: Option<&'a str>,
}

/// The resource ARN of a bucket, or of an object in it.
pub fn resource_arn(bucket: &str, key: Option<&str>) -> String {
    match key {
        Some(key) => format!("arn:aws:s3:::{bucket}/{key}"),
        None => format!("arn:aws:s3:::{bucket}"),
    }
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

/// A string or an array of strings, as IAM allows almost everywhere.
fn strings(value: &Value, what: &str) -> Result<Vec<String>, PolicyError> {
    let list = match value {
        Value::String(s) => vec![s.clone()],
        Value::Array(items) => items
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| err(format!("{what} must contain only strings")))
            })
            .collect::<Result<_, _>>()?,
        _ => {
            return Err(err(format!(
                "{what} must be a string or an array of strings"
            )));
        }
    };
    if list.is_empty() {
        return Err(err(format!("{what} must not be empty")));
    }
    Ok(list)
}

fn pick<'a>(
    statement: &'a Map<String, Value>,
    positive: &str,
    negative: &str,
) -> Result<(bool, &'a Value), PolicyError> {
    match (statement.get(positive), statement.get(negative)) {
        (Some(v), None) => Ok((false, v)),
        (None, Some(v)) => Ok((true, v)),
        (Some(_), Some(_)) => Err(err(format!(
            "a statement may not contain both {positive} and {negative}"
        ))),
        (None, None) => Err(err(format!("Missing required field {positive}"))),
    }
}

fn parse_principal(value: &Value) -> Result<Principals, PolicyError> {
    if value.as_str() == Some("*") {
        return Ok(Principals::Anyone);
    }
    let Value::Object(map) = value else {
        return Err(err("Principal must be \"*\" or {\"AWS\": …}"));
    };
    let mut keys = None;
    for (kind, ids) in map {
        if kind != "AWS" {
            return Err(err(format!("Unsupported principal type: {kind}")));
        }
        keys = Some(strings(ids, "Principal.AWS")?);
    }
    let keys = keys.ok_or_else(|| err("Principal must not be empty"))?;
    if keys.iter().any(|k| k == "*") {
        return Ok(Principals::Anyone);
    }
    for key in &keys {
        let arn = is_role_arn(key) || is_assumed_role_arn(key);
        if key.is_empty() || key.contains(['*', '?']) || (!arn && key.contains([':', '/'])) {
            return Err(err(format!(
                "Invalid principal \"{key}\": use \"*\", an access key id or a role ARN"
            )));
        }
    }
    Ok(Principals::Keys(keys))
}

/// `arn:jafari:iam::<tenant>:role/<name>`.
fn is_role_arn(raw: &str) -> bool {
    raw.strip_prefix("arn:jafari:iam::")
        .and_then(|rest| rest.split_once(":role/"))
        .is_some_and(|(tenant, name)| {
            !tenant.is_empty() && !tenant.contains(':') && !name.is_empty() && !name.contains('/')
        })
}

/// `arn:jafari:sts::<tenant>:assumed-role/<role>/<session name>`.
fn is_assumed_role_arn(raw: &str) -> bool {
    raw.strip_prefix("arn:jafari:sts::")
        .and_then(|rest| rest.split_once(":assumed-role/"))
        .and_then(|(tenant, rest)| Some((tenant, rest.split_once('/')?)))
        .is_some_and(|(tenant, (role, session))| {
            !tenant.is_empty()
                && !tenant.contains(':')
                && !role.is_empty()
                && !session.is_empty()
                && !session.contains('/')
        })
}

fn parse_actions(value: &Value, negated: bool) -> Result<Patterns, PolicyError> {
    let patterns = strings(value, "Action")?;
    for action in &patterns {
        // Byte-wise prefix check: slicing the string at byte 3 would panic
        // inside a multi-byte character (found by the `bucket_policy` fuzz
        // target).
        let valid = action == "*"
            || action.len() > 3
                && action.as_bytes()[..3].eq_ignore_ascii_case(b"s3:")
                && action.as_bytes()[3..]
                    .iter()
                    .all(|&b| b.is_ascii_alphanumeric() || b == b'*' || b == b'?');
        if !valid {
            return Err(err(format!("Policy has invalid action: {action}")));
        }
    }
    Ok(Patterns { negated, patterns })
}

fn parse_resources(value: &Value, negated: bool, bucket: &str) -> Result<Patterns, PolicyError> {
    let patterns = strings(value, "Resource")?;
    for resource in &patterns {
        let rest = resource
            .strip_prefix("arn:aws:s3:::")
            .ok_or_else(|| err(format!("Policy has invalid resource: {resource}")))?;
        let resource_bucket = rest.split_once('/').map_or(rest, |(b, _)| b);
        // A bucket policy may only talk about its own bucket.
        if resource_bucket != bucket {
            return Err(err(format!(
                "Policy has invalid resource: {resource} (must be within arn:aws:s3:::{bucket})"
            )));
        }
    }
    Ok(Patterns { negated, patterns })
}

fn parse_conditions(value: &Value) -> Result<Vec<Condition>, PolicyError> {
    let Value::Object(operators) = value else {
        return Err(err("Condition must be an object"));
    };
    let mut conditions = Vec::new();
    for (operator, entries) in operators {
        let Value::Object(entries) = entries else {
            return Err(err(format!("Condition {operator} must be an object")));
        };
        for (raw_key, values) in entries {
            let key = ConditionKey::parse(raw_key)?;
            let values = strings(values, &format!("Condition {operator}.{raw_key}"))?;
            let string_op = match operator.as_str() {
                "StringEquals" => Some(StringOp::Equals),
                "StringNotEquals" => Some(StringOp::NotEquals),
                "StringEqualsIgnoreCase" => Some(StringOp::EqualsIgnoreCase),
                "StringNotEqualsIgnoreCase" => Some(StringOp::NotEqualsIgnoreCase),
                "StringLike" => Some(StringOp::Like),
                "StringNotLike" => Some(StringOp::NotLike),
                _ => None,
            };
            let condition = match (operator.as_str(), string_op, key) {
                (_, Some(_), ConditionKey::SourceIp | ConditionKey::SecureTransport) => {
                    return Err(err(format!(
                        "Condition key {raw_key} cannot be used with {operator}"
                    )));
                }
                (_, Some(op), key) => Condition::String { op, key, values },
                ("IpAddress" | "NotIpAddress", _, ConditionKey::SourceIp) => Condition::Ip {
                    negated: operator == "NotIpAddress",
                    networks: values
                        .iter()
                        .map(|v| Cidr::parse(v))
                        .collect::<Result<_, _>>()?,
                },
                ("Bool", _, ConditionKey::SecureTransport) => {
                    let [value] = values.as_slice() else {
                        return Err(err("Bool conditions take exactly one value"));
                    };
                    Condition::Bool {
                        key,
                        value: match value.to_ascii_lowercase().as_str() {
                            "true" => true,
                            "false" => false,
                            _ => return Err(err("Bool conditions take \"true\" or \"false\"")),
                        },
                    }
                }
                _ => {
                    return Err(err(format!(
                        "Policy has an unsupported condition: {operator} on {raw_key}"
                    )));
                }
            };
            conditions.push(condition);
        }
    }
    Ok(conditions)
}

const STATEMENT_FIELDS: &[&str] = &[
    "Sid",
    "Effect",
    "Principal",
    "Action",
    "NotAction",
    "Resource",
    "NotResource",
    "Condition",
];

fn parse_statement(value: &Value, bucket: &str) -> Result<Statement, PolicyError> {
    let Value::Object(statement) = value else {
        return Err(err("each Statement must be an object"));
    };
    for field in statement.keys() {
        if field == "NotPrincipal" {
            return Err(err("NotPrincipal is not supported"));
        }
        if !STATEMENT_FIELDS.contains(&field.as_str()) {
            return Err(err(format!("Unknown field {field}")));
        }
    }
    if let Some(sid) = statement.get("Sid")
        && !sid.is_string()
    {
        return Err(err("Sid must be a string"));
    }
    let effect = match statement.get("Effect").and_then(Value::as_str) {
        Some("Allow") => Effect::Allow,
        Some("Deny") => Effect::Deny,
        _ => return Err(err("Effect must be \"Allow\" or \"Deny\"")),
    };
    let principals = parse_principal(
        statement
            .get("Principal")
            .ok_or_else(|| err("Missing required field Principal"))?,
    )?;
    let (negated, actions) = pick(statement, "Action", "NotAction")?;
    let actions = parse_actions(actions, negated)?;
    let (negated, resources) = pick(statement, "Resource", "NotResource")?;
    let resources = parse_resources(resources, negated, bucket)?;
    let conditions = statement
        .get("Condition")
        .map(parse_conditions)
        .transpose()?
        .unwrap_or_default();
    Ok(Statement {
        effect,
        principals,
        actions,
        resources,
        conditions,
    })
}

impl BucketPolicy {
    /// Parse and validate the policy of `bucket`.
    pub fn parse(bucket: &str, document: &str) -> Result<Self, PolicyError> {
        if document.len() > MAX_POLICY_BYTES {
            return Err(err(format!(
                "Policies must be no larger than {MAX_POLICY_BYTES} bytes"
            )));
        }
        let value: Value = serde_json::from_str(document)
            .map_err(|e| err(format!("Policies must be valid JSON: {e}")))?;
        let Value::Object(root) = value else {
            return Err(err("The policy must be a JSON object"));
        };
        for field in root.keys() {
            if !matches!(field.as_str(), "Version" | "Id" | "Statement") {
                return Err(err(format!("Unknown field {field}")));
            }
        }
        match root.get("Version").map(|v| v.as_str()) {
            None | Some(Some("2012-10-17" | "2008-10-17")) => {}
            _ => return Err(err("The policy Version must be 2012-10-17 or 2008-10-17")),
        }
        let statements = match root.get("Statement") {
            Some(Value::Array(items)) => items
                .iter()
                .map(|s| parse_statement(s, bucket))
                .collect::<Result<Vec<_>, _>>()?,
            Some(single @ Value::Object(_)) => vec![parse_statement(single, bucket)?],
            _ => return Err(err("Missing required field Statement")),
        };
        if statements.is_empty() {
            return Err(err("Missing required field Statement"));
        }
        Ok(Self { statements })
    }

    /// Whether any statement grants something to anonymous callers.
    pub fn is_public(&self) -> bool {
        self.statements.iter().any(|s| {
            s.effect == Effect::Allow
                && s.principals == Principals::Anyone
                && s.conditions.is_empty()
        })
    }

    pub fn evaluate(&self, facts: &RequestFacts<'_>) -> Decision {
        let mut allowed = false;
        for statement in &self.statements {
            if statement.applies(facts) {
                match statement.effect {
                    Effect::Deny => return Decision::Deny,
                    Effect::Allow => allowed = true,
                }
            }
        }
        if allowed {
            Decision::Allow
        } else {
            Decision::NotApplicable
        }
    }
}

impl Patterns {
    fn matches(&self, value: &str, ignore_case: bool) -> bool {
        self.patterns.iter().any(|p| glob(p, value, ignore_case)) != self.negated
    }
}

impl Statement {
    fn applies(&self, facts: &RequestFacts<'_>) -> bool {
        let principal = match &self.principals {
            Principals::Anyone => true,
            Principals::Keys(keys) => [facts.access_key_id, facts.role_arn, facts.session_arn]
                .into_iter()
                .flatten()
                .any(|id| keys.iter().any(|k| k == id)),
        };
        principal
            && self.actions.matches(facts.action.as_str(), true)
            && self.resources.matches(facts.resource, false)
            && self.conditions.iter().all(|c| c.holds(facts))
    }
}

impl Condition {
    fn holds(&self, facts: &RequestFacts<'_>) -> bool {
        match self {
            Self::String { op, key, values } => {
                let actual = match key {
                    ConditionKey::Referer => facts.referer,
                    ConditionKey::UserAgent => facts.user_agent,
                    ConditionKey::Prefix => facts.prefix,
                    ConditionKey::PrincipalArn => facts.role_arn,
                    ConditionKey::SourceIp | ConditionKey::SecureTransport => None,
                };
                // Negated operators hold when the key is absent (IAM rules).
                match actual {
                    None => op.negated(),
                    Some(actual) => values.iter().any(|v| op.matches(v, actual)) != op.negated(),
                }
            }
            Self::Ip { negated, networks } => match facts.source_ip {
                None => *negated,
                Some(ip) => networks.iter().any(|n| n.contains(ip)) != *negated,
            },
            Self::Bool { value, .. } => facts.secure_transport == *value,
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers: wildcards and CIDR blocks
// ---------------------------------------------------------------------------

/// `*` matches any sequence (also empty), `?` exactly one character.
fn glob(pattern: &str, value: &str, ignore_case: bool) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let v: Vec<char> = value.chars().collect();
    let eq = |a: char, b: char| {
        if ignore_case {
            a.eq_ignore_ascii_case(&b)
        } else {
            a == b
        }
    };
    // Iterative matcher with single-star backtracking: O(len(p) * len(v)).
    let (mut pi, mut vi) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while vi < v.len() {
        if pi < p.len() && (p[pi] == '?' || (p[pi] != '*' && eq(p[pi], v[vi]))) {
            pi += 1;
            vi += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, vi));
            pi += 1;
        } else if let Some((sp, sv)) = star {
            pi = sp + 1;
            vi = sv + 1;
            star = Some((sp, sv + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Cidr {
    network: IpAddr,
    prefix: u8,
}

impl Cidr {
    fn parse(raw: &str) -> Result<Self, PolicyError> {
        let invalid = || err(format!("Invalid IP address or CIDR block: {raw}"));
        let (address, prefix) = match raw.split_once('/') {
            Some((a, p)) => (a, Some(p.parse::<u8>().map_err(|_| invalid())?)),
            None => (raw, None),
        };
        let network: IpAddr = address.trim().parse().map_err(|_| invalid())?;
        let max = if network.is_ipv4() { 32 } else { 128 };
        let prefix = prefix.unwrap_or(max);
        if prefix > max {
            return Err(invalid());
        }
        Ok(Self { network, prefix })
    }

    fn contains(&self, ip: IpAddr) -> bool {
        // IPv4-mapped IPv6 peers compare as IPv4.
        let ip = match ip {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
            v4 => v4,
        };
        match (self.network, ip) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => {
                let mask = u32::MAX
                    .checked_shl(32 - u32::from(self.prefix))
                    .unwrap_or(0);
                u32::from(net) & mask == u32::from(ip) & mask
            }
            (IpAddr::V6(net), IpAddr::V6(ip)) => {
                let mask = u128::MAX
                    .checked_shl(128 - u32::from(self.prefix))
                    .unwrap_or(0);
                u128::from(net) & mask == u128::from(ip) & mask
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts<'a>(key: Option<&'a str>, action: S3Action, resource: &'a str) -> RequestFacts<'a> {
        RequestFacts {
            access_key_id: key,
            role_arn: None,
            session_arn: None,
            action,
            resource,
            source_ip: Some("203.0.113.9".parse().unwrap()),
            secure_transport: false,
            referer: None,
            user_agent: None,
            prefix: None,
        }
    }

    #[test]
    fn globbing() {
        assert!(glob("s3:Get*", "s3:GetObjectVersion", false));
        assert!(glob("S3:get*", "s3:GetObject", true));
        assert!(!glob("s3:Get*", "s3:PutObject", false));
        assert!(glob(
            "arn:aws:s3:::b/*/avatar-?.png",
            "arn:aws:s3:::b/u/1/avatar-7.png",
            false
        ));
        assert!(!glob(
            "arn:aws:s3:::b/*/avatar-?.png",
            "arn:aws:s3:::b/u/avatar-77.png",
            false
        ));
        assert!(glob("*", "", false));
        assert!(glob("a*b*c", "aXXbYYbc", false));
        assert!(!glob("a*b*c", "aXXbYY", false));
        assert!(glob("ключ/*", "ключ/файл", false));
    }

    #[test]
    fn cidr_blocks() {
        let net = Cidr::parse("10.0.0.0/8").unwrap();
        assert!(net.contains("10.200.1.2".parse().unwrap()));
        assert!(!net.contains("11.0.0.1".parse().unwrap()));
        assert!(net.contains("::ffff:10.1.1.1".parse().unwrap()));
        let host = Cidr::parse("192.0.2.7").unwrap();
        assert!(host.contains("192.0.2.7".parse().unwrap()));
        assert!(!host.contains("192.0.2.8".parse().unwrap()));
        assert!(
            Cidr::parse("0.0.0.0/0")
                .unwrap()
                .contains("8.8.8.8".parse().unwrap())
        );
        let v6 = Cidr::parse("2001:db8::/32").unwrap();
        assert!(v6.contains("2001:db8:1::1".parse().unwrap()));
        assert!(!v6.contains("2001:db9::1".parse().unwrap()));
        for bad in ["10.0.0.0/33", "10.0.0/8", "nope", "::/129"] {
            assert!(Cidr::parse(bad).is_err(), "{bad}");
        }
    }

    const POLICY: &str = r#"{
      "Version": "2012-10-17",
      "Statement": [
        { "Sid": "PublicAvatars", "Effect": "Allow", "Principal": "*",
          "Action": ["s3:GetObject"], "Resource": "arn:aws:s3:::media/avatars/*" },
        { "Sid": "Uploader", "Effect": "Allow", "Principal": {"AWS": ["JSUPLOADER"]},
          "Action": "s3:PutObject", "Resource": "arn:aws:s3:::media/uploads/*" },
        { "Sid": "ProtectArchive", "Effect": "Deny", "Principal": {"AWS": "*"},
          "Action": "s3:Delete*", "Resource": "arn:aws:s3:::media/archive/*",
          "Condition": { "NotIpAddress": { "aws:SourceIp": ["10.0.0.0/8"] } } }
      ]
    }"#;

    #[test]
    fn evaluation() {
        let policy = BucketPolicy::parse("media", POLICY).unwrap();
        assert!(policy.is_public());
        let arn = |k: &str| resource_arn("media", Some(k));

        let a = arn("avatars/1.png");
        assert_eq!(
            policy.evaluate(&facts(None, S3Action::GetObject, &a)),
            Decision::Allow
        );
        assert_eq!(
            policy.evaluate(&facts(None, S3Action::PutObject, &a)),
            Decision::NotApplicable
        );
        let other = arn("private/1.png");
        assert_eq!(
            policy.evaluate(&facts(None, S3Action::GetObject, &other)),
            Decision::NotApplicable
        );

        let u = arn("uploads/x");
        assert_eq!(
            policy.evaluate(&facts(Some("JSUPLOADER"), S3Action::PutObject, &u)),
            Decision::Allow
        );
        assert_eq!(
            policy.evaluate(&facts(Some("JSOTHER"), S3Action::PutObject, &u)),
            Decision::NotApplicable
        );
        assert_eq!(
            policy.evaluate(&facts(None, S3Action::PutObject, &u)),
            Decision::NotApplicable
        );

        // Deny from outside 10/8, nothing from inside.
        let d = arn("archive/2025.zip");
        assert_eq!(
            policy.evaluate(&facts(Some("JSOWNER"), S3Action::DeleteObject, &d)),
            Decision::Deny
        );
        assert_eq!(
            policy.evaluate(&facts(Some("JSOWNER"), S3Action::DeleteObjectVersion, &d)),
            Decision::Deny
        );
        let mut inside = facts(Some("JSOWNER"), S3Action::DeleteObject, &d);
        inside.source_ip = Some("10.1.2.3".parse().unwrap());
        assert_eq!(policy.evaluate(&inside), Decision::NotApplicable);
        // Unknown source address: NotIpAddress holds, so deny applies.
        let mut unknown = facts(Some("JSOWNER"), S3Action::DeleteObject, &d);
        unknown.source_ip = None;
        assert_eq!(policy.evaluate(&unknown), Decision::Deny);
    }

    #[test]
    fn sts_sessions_match_role_principals_and_principal_arn() {
        let policy = BucketPolicy::parse(
            "b",
            r#"{"Version":"2012-10-17","Statement":[
                {"Effect":"Allow","Principal":{"AWS":"arn:jafari:iam::ten_default:role/ci"},
                 "Action":"s3:PutObject","Resource":"arn:aws:s3:::b/builds/*"},
                {"Effect":"Allow","Principal":{"AWS":"arn:jafari:sts::ten_default:assumed-role/ci/nightly"},
                 "Action":"s3:DeleteObject","Resource":"arn:aws:s3:::b/builds/*"},
                {"Effect":"Deny","Principal":"*","Action":"s3:GetObject","Resource":"arn:aws:s3:::b/secret/*",
                 "Condition":{"StringNotEquals":{"aws:PrincipalArn":"arn:jafari:iam::ten_default:role/auditor"}}}
            ]}"#,
        )
        .unwrap();
        let build = resource_arn("b", Some("builds/1.tar"));
        let session = |role: &'static str, arn: &'static str, action, resource| RequestFacts {
            role_arn: Some(role),
            session_arn: Some(arn),
            ..facts(Some("JTSESSION"), action, resource)
        };
        let ci = "arn:jafari:iam::ten_default:role/ci";
        let nightly = "arn:jafari:sts::ten_default:assumed-role/ci/nightly";
        let adhoc = "arn:jafari:sts::ten_default:assumed-role/ci/adhoc";
        assert_eq!(
            policy.evaluate(&session(ci, adhoc, S3Action::PutObject, &build)),
            Decision::Allow
        );
        assert_eq!(
            policy.evaluate(&session(ci, adhoc, S3Action::DeleteObject, &build)),
            Decision::NotApplicable
        );
        assert_eq!(
            policy.evaluate(&session(ci, nightly, S3Action::DeleteObject, &build)),
            Decision::Allow
        );
        assert_eq!(
            policy.evaluate(&facts(Some("JSKEY"), S3Action::PutObject, &build)),
            Decision::NotApplicable,
            "access keys are not role sessions"
        );
        let secret = resource_arn("b", Some("secret/x"));
        let auditor = "arn:jafari:iam::ten_default:role/auditor";
        let auditing = "arn:jafari:sts::ten_default:assumed-role/auditor/s1";
        assert_eq!(
            policy.evaluate(&session(ci, adhoc, S3Action::GetObject, &secret)),
            Decision::Deny
        );
        assert_eq!(
            policy.evaluate(&session(auditor, auditing, S3Action::GetObject, &secret)),
            Decision::NotApplicable
        );
        assert_eq!(
            policy.evaluate(&facts(Some("JSKEY"), S3Action::GetObject, &secret)),
            Decision::Deny,
            "a negated condition holds when the key is absent"
        );
        for bad in [
            "arn:jafari:iam::ten_default:role/*",
            "arn:jafari:iam::ten_default:user/x",
            "arn:jafari:iam:::role/x",
            "arn:jafari:sts::ten_default:assumed-role/ci",
            "arn:aws:iam::123456789012:role/x",
        ] {
            let document = format!(
                r#"{{"Version":"2012-10-17","Statement":[{{"Effect":"Allow","Principal":{{"AWS":"{bad}"}},"Action":"s3:GetObject","Resource":"arn:aws:s3:::b/*"}}]}}"#
            );
            assert!(BucketPolicy::parse("b", &document).is_err(), "{bad}");
        }
    }

    #[test]
    fn deny_wins_and_not_fields_invert() {
        let policy = BucketPolicy::parse(
            "b",
            r#"{"Statement":[
                {"Effect":"Allow","Principal":"*","Action":"s3:*","Resource":"arn:aws:s3:::b/*"},
                {"Effect":"Deny","Principal":"*","NotAction":["s3:GetObject","s3:ListBucket"],
                 "NotResource":"arn:aws:s3:::b/writable/*"}
            ]}"#,
        )
        .unwrap();
        let r = resource_arn("b", Some("x"));
        assert_eq!(
            policy.evaluate(&facts(None, S3Action::GetObject, &r)),
            Decision::Allow
        );
        assert_eq!(
            policy.evaluate(&facts(None, S3Action::PutObject, &r)),
            Decision::Deny
        );
        let w = resource_arn("b", Some("writable/x"));
        assert_eq!(
            policy.evaluate(&facts(None, S3Action::PutObject, &w)),
            Decision::Allow
        );
        // The bucket ARN itself is not matched by "b/*".
        let bucket = resource_arn("b", None);
        assert_eq!(
            policy.evaluate(&facts(None, S3Action::ListBucket, &bucket)),
            Decision::NotApplicable
        );
    }

    #[test]
    fn string_and_bool_conditions() {
        let policy = BucketPolicy::parse(
            "b",
            r#"{"Statement":[
                {"Effect":"Allow","Principal":"*","Action":"s3:GetObject","Resource":"arn:aws:s3:::b/*",
                 "Condition":{"StringLike":{"aws:Referer":["https://*.studenthub.test/*"]},
                              "Bool":{"aws:SecureTransport":"true"}}},
                {"Effect":"Allow","Principal":"*","Action":"s3:ListBucket","Resource":"arn:aws:s3:::b",
                 "Condition":{"StringEquals":{"s3:prefix":["public/",""]}}},
                {"Effect":"Deny","Principal":"*","Action":"s3:*","Resource":"arn:aws:s3:::b/*",
                 "Condition":{"StringNotEqualsIgnoreCase":{"aws:UserAgent":"good-bot"}}}
            ]}"#,
        )
        .unwrap();
        let obj = resource_arn("b", Some("k"));
        let mut f = facts(None, S3Action::GetObject, &obj);
        f.user_agent = Some("GOOD-BOT");
        f.referer = Some("https://app.studenthub.test/feed");
        f.secure_transport = true;
        assert_eq!(policy.evaluate(&f), Decision::Allow);
        f.secure_transport = false;
        assert_eq!(policy.evaluate(&f), Decision::NotApplicable);
        f.secure_transport = true;
        f.referer = Some("https://evil.test/");
        assert_eq!(policy.evaluate(&f), Decision::NotApplicable);
        f.referer = None;
        assert_eq!(policy.evaluate(&f), Decision::NotApplicable);
        // Missing user agent: the negated condition holds, so the deny applies.
        f.referer = Some("https://app.studenthub.test/feed");
        f.user_agent = None;
        assert_eq!(policy.evaluate(&f), Decision::Deny);

        let bucket = resource_arn("b", None);
        let mut list = facts(None, S3Action::ListBucket, &bucket);
        list.prefix = Some("public/");
        assert_eq!(policy.evaluate(&list), Decision::Allow);
        list.prefix = Some("private/");
        assert_eq!(policy.evaluate(&list), Decision::NotApplicable);
        list.prefix = None;
        assert_eq!(policy.evaluate(&list), Decision::NotApplicable);
        assert!(!policy.is_public(), "every public grant is conditional");
    }

    #[test]
    fn rejects_what_it_cannot_honour() {
        let statement = |body: &str| format!(r#"{{"Version":"2012-10-17","Statement":[{body}]}}"#);
        let base = r#""Effect":"Allow","Principal":"*","Action":"s3:GetObject","Resource":"arn:aws:s3:::b/*""#;
        assert!(BucketPolicy::parse("b", &statement(&format!("{{{base}}}"))).is_ok());
        for bad in [
            "not json".to_owned(),
            "[]".to_owned(),
            r#"{"Version":"2012-10-17"}"#.to_owned(),
            r#"{"Version":"2012-10-17","Statement":[]}"#.to_owned(),
            r#"{"Version":"2020-01-01","Statement":{"Effect":"Allow","Principal":"*","Action":"s3:GetObject","Resource":"arn:aws:s3:::b/*"}}"#.to_owned(),
            statement(r#"{"Effect":"Maybe","Principal":"*","Action":"s3:GetObject","Resource":"arn:aws:s3:::b/*"}"#),
            statement(r#"{"Effect":"Allow","Action":"s3:GetObject","Resource":"arn:aws:s3:::b/*"}"#),
            statement(r#"{"Effect":"Allow","NotPrincipal":{"AWS":"x"},"Action":"s3:GetObject","Resource":"arn:aws:s3:::b/*"}"#),
            statement(r#"{"Effect":"Allow","Principal":{"Service":"x"},"Action":"s3:GetObject","Resource":"arn:aws:s3:::b/*"}"#),
            statement(r#"{"Effect":"Allow","Principal":{"AWS":"arn:aws:iam::1:root"},"Action":"s3:GetObject","Resource":"arn:aws:s3:::b/*"}"#),
            statement(r#"{"Effect":"Allow","Principal":"*","Action":"ec2:RunInstances","Resource":"arn:aws:s3:::b/*"}"#),
            statement(r#"{"Effect":"Allow","Principal":"*","Action":"s3:GetObject","NotAction":"s3:PutObject","Resource":"arn:aws:s3:::b/*"}"#),
            statement(r#"{"Effect":"Allow","Principal":"*","Action":"s3:GetObject","Resource":"arn:aws:s3:::other/*"}"#),
            statement(r#"{"Effect":"Allow","Principal":"*","Action":"s3:GetObject","Resource":"*"}"#),
            statement(r#"{"Effect":"Allow","Principal":"*","Action":"s3:GetObject"}"#),
            statement(&format!(r#"{{{base},"Condition":{{"DateLessThan":{{"aws:CurrentTime":"2030-01-01"}}}}}}"#)),
            statement(&format!(r#"{{{base},"Condition":{{"StringEqualsIfExists":{{"aws:Referer":"x"}}}}}}"#)),
            statement(&format!(r#"{{{base},"Condition":{{"StringEquals":{{"aws:SourceIp":"1.2.3.4"}}}}}}"#)),
            statement(&format!(r#"{{{base},"Condition":{{"IpAddress":{{"aws:SourceIp":"1.2.3.4/40"}}}}}}"#)),
            statement(&format!(r#"{{{base},"Condition":{{"Bool":{{"aws:SecureTransport":"yes"}}}}}}"#)),
            statement(&format!(r#"{{{base},"Extra":1}}"#)),
            format!(r#"{{"Statement":{{{base}}},"Extra":1}}"#),
            " ".repeat(MAX_POLICY_BYTES + 1),
        ] {
            assert!(BucketPolicy::parse("b", &bad).is_err(), "must reject: {bad}");
        }
    }

    /// Regression (fuzzing): a multi-byte character where `s3:` ends used to
    /// panic instead of being rejected.
    #[test]
    fn non_ascii_actions_are_rejected_not_panicking() {
        for action in [
            "s3\u{1ba}etObject",
            "\u{1ba}3:GetObject",
            "s3:Get\u{e9}",
            "\u{e9}\u{e9}",
        ] {
            let doc = format!(
                r#"{{"Version":"2012-10-17","Statement":[{{"Effect":"Allow","Principal":"*","Action":"{action}","Resource":"arn:aws:s3:::b/*"}}]}}"#
            );
            assert!(BucketPolicy::parse("b", &doc).is_err(), "{action}");
        }
    }
}
