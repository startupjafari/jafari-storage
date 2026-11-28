//! STS on the data plane: `AssumeRoleWithWebIdentity`.
//!
//! A client trades a JSON Web Token from a trusted OpenID Connect provider
//! (the *web identity token*) for temporary S3 credentials that act with
//! the permissions of one RBAC role:
//!
//! 1. The request is the AWS STS Query protocol: `POST /` with an
//!    `application/x-www-form-urlencoded` body (or `GET /?Action=…`), and is
//!    not signed — the token is the credential. [`parse_request`] decodes
//!    and validates it; session policies (`Policy`, `PolicyArns`) and OAuth
//!    `ProviderId` are refused, never ignored.
//! 2. The token is validated like an admin-plane ID token (JWKS discovery
//!    and caching, asymmetric algorithms only, `iss`, `aud`, `exp`, `nbf`).
//! 3. `RoleArn` names an RBAC role: `arn:jafari:iam::<tenant>:role/<name>`
//!    (also `arn:aws:…`, and the bare name). The identity may assume it when
//!    the configured `subject_roles` (by user claim) or `group_roles` (by
//!    group) list it, or — with `use_bindings` — when the role is bound to
//!    the user (`oidc-user`) or one of its groups (`oidc-group`).
//! 4. The credentials are an access key id (`JT…`), a secret (sealed at
//!    rest) and a session token (stored as a SHA-256 hash), valid for
//!    `DurationSeconds` (bounded by the configuration).
//!
//! Responses and errors are the AWS STS XML documents, so AWS SDKs and the
//! CLI work unchanged.

use std::collections::HashMap;
use std::time::Duration;

use storage_core::ports::{MAX_PRINCIPALS_PER_LOOKUP, MetadataStore};
use storage_core::rbac::{PrincipalKind, PrincipalRef};
use storage_core::sts::{MAX_SESSION_NAME, MAX_SNAPSHOT_GROUPS};
use storage_core::types::{TenantId, UserId};

use crate::credentials::{CredentialStore, IssuedSession, NewSession, assumed_role_arn, role_arn};
use crate::oidc::{OidcError, OidcIdentity, OidcProvider, OidcSettings, TokenRejection};
use crate::throttle::KeyRateLimiter;

/// The STS API version every request must name.
pub const API_VERSION: &str = "2011-06-15";
/// XML namespace of STS documents.
pub const XMLNS: &str = "https://sts.amazonaws.com/doc/2011-06-15/";
/// Longest web identity token (AWS: 20,000 characters).
pub const MAX_TOKEN_LEN: usize = 20_000;
const MIN_TOKEN_LEN: usize = 4;
const MAX_ROLE_ARN_LEN: usize = 2048;
/// Most form parameters in one request.
const MAX_PARAMETERS: usize = 32;

/// Settings of the data-plane STS endpoint.
#[derive(Debug, Clone)]
pub struct StsSettings {
    /// The provider whose tokens are accepted (`audiences` required).
    pub oidc: OidcSettings,
    /// Tenant and user the sessions act as (standalone mode: the default
    /// tenant and its root user).
    pub tenant_id: TenantId,
    pub user_id: UserId,
    /// User claim value → roles it may assume.
    pub subject_roles: HashMap<String, Vec<String>>,
    /// Group → roles its members may assume.
    pub group_roles: HashMap<String, Vec<String>>,
    /// Also allow roles bound to the user or its groups (RBAC bindings of
    /// `oidc-user` / `oidc-group` principals). Only sensible when the STS
    /// issuer is the admin plane's provider (one identity namespace).
    pub use_bindings: bool,
    pub min_duration: Duration,
    pub max_duration: Duration,
    pub default_duration: Duration,
    /// Active sessions one subject may hold at once.
    pub max_sessions_per_subject: u32,
    /// Requests per second and burst per client address (0: unlimited).
    pub requests_per_second: u32,
    pub burst: u32,
    /// Largest request body (or query string) read.
    pub max_request_bytes: usize,
}

/// An STS error: the AWS code, HTTP status and message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StsError {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
    /// Short, stable reason for audit entries.
    pub reason: &'static str,
}

impl StsError {
    fn new(
        status: u16,
        code: &'static str,
        reason: &'static str,
        message: impl Into<String>,
    ) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            reason,
        }
    }

    pub fn validation(message: impl Into<String>) -> Self {
        Self::new(400, "ValidationError", "ValidationError", message)
    }

    pub fn missing(name: &str) -> Self {
        Self::validation(format!(
            "1 validation error detected: Value null at '{name}' failed to satisfy constraint: \
             Member must not be null"
        ))
    }

    pub fn access_denied() -> Self {
        Self::new(
            403,
            "AccessDenied",
            "AccessDenied",
            "Not authorized to perform sts:AssumeRoleWithWebIdentity",
        )
    }

    pub fn throttling() -> Self {
        Self::new(400, "Throttling", "Throttling", "Rate exceeded")
    }

    pub fn internal() -> Self {
        Self::new(
            500,
            "InternalFailure",
            "InternalFailure",
            "The request processing has failed because of an unknown error.",
        )
    }

    /// Whether the token was refused (counts as a failed authentication).
    pub fn is_token_failure(&self) -> bool {
        matches!(self.code, "InvalidIdentityToken" | "ExpiredTokenException")
    }

    fn from_oidc(err: &OidcError) -> Self {
        match err {
            OidcError::Token(TokenRejection::Expired) => Self::new(
                400,
                "ExpiredTokenException",
                "TokenExpired",
                "Token expired",
            ),
            OidcError::Token(rejection) => Self::new(
                400,
                "InvalidIdentityToken",
                rejection.as_str(),
                "The web identity token that was passed could not be validated",
            ),
            OidcError::Config(_) | OidcError::Provider(_) | OidcError::Exchange(_) => Self::new(
                400,
                "IDPCommunicationError",
                "OidcProvider",
                "The identity provider could not be reached or answered with an error",
            ),
        }
    }

    /// The `ErrorResponse` document.
    pub fn to_xml(&self, request_id: &str) -> String {
        let kind = if self.status >= 500 {
            "Receiver"
        } else {
            "Sender"
        };
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<ErrorResponse xmlns=\"{XMLNS}\">\
             <Error><Type>{kind}</Type><Code>{}</Code><Message>{}</Message></Error>\
             <RequestId>{}</RequestId></ErrorResponse>",
            escape(self.code),
            escape(&self.message),
            escape(request_id)
        )
    }
}

/// A decoded `AssumeRoleWithWebIdentity` request.
#[derive(Clone, PartialEq, Eq)]
pub struct AssumeRoleRequest {
    pub role_arn: String,
    pub session_name: String,
    pub token: String,
    pub duration_secs: Option<u64>,
}

impl std::fmt::Debug for AssumeRoleRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AssumeRoleRequest")
            .field("role_arn", &self.role_arn)
            .field("session_name", &self.session_name)
            .field("duration_secs", &self.duration_secs)
            .field("token", &"<redacted>")
            .finish()
    }
}

/// `application/x-www-form-urlencoded` component: `+` is a space, `%XX` a
/// byte; the result must be UTF-8.
fn form_decode(raw: &[u8]) -> Result<String, StsError> {
    let plus_as_space: Vec<u8> = raw
        .iter()
        .map(|&b| if b == b'+' { b' ' } else { b })
        .collect();
    percent_encoding::percent_decode(&plus_as_space)
        .decode_utf8()
        .map(|s| s.into_owned())
        .map_err(|_| StsError::validation("request parameters must be UTF-8"))
}

/// Decode and validate a request: the form body of a `POST`, or the query
/// string of a `GET`.
pub fn parse_request(form: &[u8]) -> Result<AssumeRoleRequest, StsError> {
    let mut params: Vec<(String, String)> = Vec::new();
    for pair in form.split(|&b| b == b'&').filter(|p| !p.is_empty()) {
        if params.len() == MAX_PARAMETERS {
            return Err(StsError::validation("too many request parameters"));
        }
        let (name, value) = match pair.iter().position(|&b| b == b'=') {
            Some(i) => (&pair[..i], &pair[i + 1..]),
            None => (pair, &[][..]),
        };
        let name = form_decode(name)?;
        if params.iter().any(|(n, _)| *n == name) {
            return Err(StsError::validation(format!(
                "parameter {name} is given more than once"
            )));
        }
        params.push((name, form_decode(value)?));
    }
    let get = |name: &str| {
        params
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    };
    match get("Action") {
        None | Some("") => {
            return Err(StsError::new(
                400,
                "MissingAction",
                "MissingAction",
                "Missing Action",
            ));
        }
        Some("AssumeRoleWithWebIdentity") => {}
        Some(other) => {
            return Err(StsError::new(
                400,
                "InvalidAction",
                "InvalidAction",
                format!(
                    "Could not find operation {} for version {}",
                    truncate(other, 64),
                    API_VERSION
                ),
            ));
        }
    }
    if get("Version") != Some(API_VERSION) {
        return Err(StsError::new(
            400,
            "InvalidAction",
            "InvalidAction",
            format!("Version must be {API_VERSION}"),
        ));
    }
    for (name, _) in &params {
        match name.as_str() {
            "Action" | "Version" | "RoleArn" | "RoleSessionName" | "WebIdentityToken"
            | "DurationSeconds" => {}
            "Policy" => {
                return Err(StsError::validation(
                    "session policies (Policy) are not supported; scope the role instead",
                ));
            }
            other if other.starts_with("PolicyArns.") => {
                return Err(StsError::validation(
                    "managed session policies (PolicyArns) are not supported",
                ));
            }
            "ProviderId" => {
                return Err(StsError::validation(
                    "ProviderId (OAuth 2.0 access tokens) is not supported; use an OpenID Connect ID token",
                ));
            }
            other => {
                return Err(StsError::validation(format!(
                    "unknown parameter {}",
                    truncate(other, 64)
                )));
            }
        }
    }
    let role_arn = get("RoleArn").ok_or_else(|| StsError::missing("roleArn"))?;
    if role_arn.is_empty() || role_arn.len() > MAX_ROLE_ARN_LEN {
        return Err(StsError::validation(format!(
            "RoleArn must be 1 to {MAX_ROLE_ARN_LEN} characters"
        )));
    }
    let session_name =
        get("RoleSessionName").ok_or_else(|| StsError::missing("roleSessionName"))?;
    validate_session_name(session_name)?;
    let token = get("WebIdentityToken").ok_or_else(|| StsError::missing("webIdentityToken"))?;
    if !(MIN_TOKEN_LEN..=MAX_TOKEN_LEN).contains(&token.len()) {
        return Err(StsError::validation(format!(
            "WebIdentityToken must be {MIN_TOKEN_LEN} to {MAX_TOKEN_LEN} characters"
        )));
    }
    let duration_secs = get("DurationSeconds")
        .map(|raw| {
            raw.parse::<u64>()
                .map_err(|_| StsError::validation("DurationSeconds must be a whole number"))
        })
        .transpose()?;
    Ok(AssumeRoleRequest {
        role_arn: role_arn.to_owned(),
        session_name: session_name.to_owned(),
        token: token.to_owned(),
        duration_secs,
    })
}

fn truncate(value: &str, max: usize) -> String {
    value.chars().take(max).collect()
}

/// `RoleSessionName`: 2 to 64 characters of `[\w+=,.@-]`.
pub fn validate_session_name(name: &str) -> Result<(), StsError> {
    let ok = (2..=MAX_SESSION_NAME).contains(&name.len())
        && name.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'=' | b',' | b'.' | b'@' | b'-')
        });
    if ok {
        Ok(())
    } else {
        Err(StsError::validation(
            "RoleSessionName must be 2 to 64 characters of letters, digits and _+=,.@-",
        ))
    }
}

/// The role a `RoleArn` names: `arn:jafari:iam::<tenant>:role/<name>`,
/// `arn:aws:iam::<tenant>:role/<name>` (the account part, when present,
/// must be the tenant) or the bare role name.
pub fn parse_role_arn(raw: &str, tenant: &TenantId) -> Result<String, StsError> {
    let invalid = || {
        StsError::validation("RoleArn must be arn:jafari:iam::<tenant>:role/<name> or a role name")
    };
    let name = if let Some(rest) = raw.strip_prefix("arn:") {
        let mut parts = rest.splitn(5, ':');
        let (Some(partition), Some(service), Some(region), Some(account), Some(resource)) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            return Err(invalid());
        };
        if !matches!(partition, "jafari" | "aws") || service != "iam" || !region.is_empty() {
            return Err(invalid());
        }
        if !account.is_empty() && account != tenant.as_str() {
            // Another tenant's role: as if it did not exist.
            return Err(StsError::access_denied());
        }
        resource.strip_prefix("role/").ok_or_else(invalid)?
    } else {
        raw
    };
    storage_core::rbac::validate_role_name(name).map_err(|_| invalid())?;
    Ok(name.to_owned())
}

/// Minimal XML text escaping.
fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

/// Temporary credentials and the facts the response reports.
#[derive(Debug)]
pub struct Assumed {
    pub issued: IssuedSession,
    pub identity: OidcIdentity,
    /// The accepted `aud` of the token.
    pub audience: String,
    pub provider: String,
    pub role_arn: String,
    pub assumed_role_arn: String,
}

impl Assumed {
    /// The `AssumeRoleWithWebIdentityResponse` document.
    pub fn to_xml(&self, request_id: &str) -> String {
        let session = &self.issued.session;
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <AssumeRoleWithWebIdentityResponse xmlns=\"{XMLNS}\">\
             <AssumeRoleWithWebIdentityResult>\
             <SubjectFromWebIdentityToken>{}</SubjectFromWebIdentityToken>\
             <Audience>{}</Audience>\
             <AssumedRoleUser><Arn>{}</Arn><AssumedRoleId>{}</AssumedRoleId></AssumedRoleUser>\
             <Credentials>\
             <AccessKeyId>{}</AccessKeyId>\
             <SecretAccessKey>{}</SecretAccessKey>\
             <SessionToken>{}</SessionToken>\
             <Expiration>{}</Expiration>\
             </Credentials>\
             <Provider>{}</Provider>\
             </AssumeRoleWithWebIdentityResult>\
             <ResponseMetadata><RequestId>{}</RequestId></ResponseMetadata>\
             </AssumeRoleWithWebIdentityResponse>",
            escape(&self.identity.subject),
            escape(&self.audience),
            escape(&self.assumed_role_arn),
            escape(&format!("{}:{}", session.role, session.session_name)),
            escape(&session.access_key_id),
            escape(&self.issued.secret),
            escape(&self.issued.token),
            session.expires_at.format("%Y-%m-%dT%H:%M:%SZ"),
            escape(&self.provider),
            escape(request_id),
        )
    }
}

/// The data-plane STS service.
pub struct StsService {
    provider: OidcProvider,
    settings: StsSettings,
    limiter: Option<KeyRateLimiter>,
}

impl std::fmt::Debug for StsService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StsService")
            .field("issuer", &self.settings.oidc.issuer)
            .finish_non_exhaustive()
    }
}

impl StsService {
    pub fn new(settings: StsSettings) -> Result<Self, OidcError> {
        if settings.min_duration.is_zero()
            || settings.min_duration > settings.max_duration
            || !(settings.min_duration..=settings.max_duration).contains(&settings.default_duration)
        {
            return Err(OidcError::Config(
                "durations must satisfy 0 < min <= default <= max".into(),
            ));
        }
        if settings.max_sessions_per_subject == 0 {
            return Err(OidcError::Config(
                "max_sessions_per_subject must be at least 1".into(),
            ));
        }
        Ok(Self {
            provider: OidcProvider::validator(settings.oidc.clone())?,
            limiter: KeyRateLimiter::new(settings.requests_per_second, settings.burst),
            settings,
        })
    }

    pub fn settings(&self) -> &StsSettings {
        &self.settings
    }

    /// Per-address rate limit. On refusal, how long to wait.
    pub fn check_rate(&self, client: &str) -> Result<(), Duration> {
        match &self.limiter {
            Some(limiter) => limiter.check(client),
            None => Ok(()),
        }
    }

    /// Roles the identity may assume (configuration, and bindings when
    /// enabled), sorted and deduplicated.
    pub async fn assumable_roles(
        &self,
        identity: &OidcIdentity,
        meta: &dyn MetadataStore,
    ) -> storage_core::Result<Vec<String>> {
        let mut roles: Vec<String> = self
            .settings
            .subject_roles
            .get(&identity.user)
            .into_iter()
            .chain(
                identity
                    .groups
                    .iter()
                    .filter_map(|g| self.settings.group_roles.get(g)),
            )
            .flatten()
            .cloned()
            .collect();
        if self.settings.use_bindings {
            let mut principals = vec![PrincipalRef::new(PrincipalKind::OidcUser, &identity.user)];
            principals.extend(
                identity
                    .groups
                    .iter()
                    .take(MAX_PRINCIPALS_PER_LOOKUP - 1)
                    .map(|g| PrincipalRef::new(PrincipalKind::OidcGroup, g)),
            );
            roles.extend(
                meta.permissions_for(&principals)
                    .await?
                    .into_iter()
                    .map(|(role, _)| role),
            );
        }
        roles.sort();
        roles.dedup();
        Ok(roles)
    }

    /// Validate the token, check the role and issue temporary credentials.
    /// Refusals carry the user claim when the token was valid (audit).
    pub async fn assume_role_with_web_identity(
        &self,
        request: &AssumeRoleRequest,
        credentials: &CredentialStore,
        meta: &dyn MetadataStore,
    ) -> Result<Assumed, (StsError, Option<String>)> {
        let settings = &self.settings;
        let duration = match request.duration_secs {
            None => settings.default_duration,
            Some(secs) => {
                let wanted = Duration::from_secs(secs);
                if wanted < settings.min_duration || wanted > settings.max_duration {
                    return Err((
                        StsError::validation(format!(
                            "DurationSeconds must be between {} and {}",
                            settings.min_duration.as_secs(),
                            settings.max_duration.as_secs()
                        )),
                        None,
                    ));
                }
                wanted
            }
        };
        let role = parse_role_arn(&request.role_arn, &settings.tenant_id).map_err(|e| (e, None))?;
        let (identity, audience) = self
            .provider
            .validate_web_identity(&request.token)
            .await
            .map_err(|e| {
                if !matches!(e, OidcError::Token(_)) {
                    tracing::warn!(error = %e, "STS: identity provider unavailable");
                }
                (StsError::from_oidc(&e), None)
            })?;
        let internal = |e: storage_core::StorageError, identity: &OidcIdentity| {
            tracing::error!(error = %e, "STS: metadata error");
            (StsError::internal(), Some(identity.user.clone()))
        };
        let allowed = self
            .assumable_roles(&identity, meta)
            .await
            .map_err(|e| internal(e, &identity))?;
        let exists = meta
            .get_role(&role)
            .await
            .map_err(|e| internal(e, &identity))?
            .is_some();
        if !exists || !allowed.contains(&role) {
            return Err((StsError::access_denied(), Some(identity.user)));
        }
        let mut groups = identity.groups.clone();
        groups.truncate(MAX_SNAPSHOT_GROUPS);
        let issued = credentials
            .issue_session(NewSession {
                tenant_id: settings.tenant_id.clone(),
                user_id: settings.user_id.clone(),
                role: role.clone(),
                issuer: settings.oidc.issuer.clone(),
                subject: identity.subject.clone(),
                user: identity.user.clone(),
                groups,
                session_name: request.session_name.clone(),
                duration: chrono::Duration::from_std(duration)
                    .unwrap_or_else(|_| chrono::Duration::hours(1)),
                max_active_per_subject: settings.max_sessions_per_subject,
            })
            .await
            .map_err(|e| internal(e, &identity))?;
        let Some(issued) = issued else {
            return Err((
                StsError::new(
                    403,
                    "AccessDenied",
                    "TooManySessions",
                    "Too many active sessions for this identity; wait for some to expire",
                ),
                Some(identity.user),
            ));
        };
        Ok(Assumed {
            role_arn: role_arn(&settings.tenant_id, &role),
            assumed_role_arn: assumed_role_arn(
                &settings.tenant_id,
                &role,
                &issued.session.session_name,
            ),
            provider: settings.oidc.issuer.clone(),
            issued,
            identity,
            audience,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(pairs: &[(&str, &str)]) -> Vec<u8> {
        pairs
            .iter()
            .map(|(k, v)| {
                format!(
                    "{}={}",
                    k,
                    percent_encoding::utf8_percent_encode(v, percent_encoding::NON_ALPHANUMERIC)
                )
            })
            .collect::<Vec<_>>()
            .join("&")
            .into_bytes()
    }

    fn valid() -> Vec<(&'static str, &'static str)> {
        vec![
            ("Action", "AssumeRoleWithWebIdentity"),
            ("Version", "2011-06-15"),
            ("RoleArn", "arn:jafari:iam::ten_default:role/uploader"),
            ("RoleSessionName", "ci-run.42@example"),
            ("WebIdentityToken", "eyJhbGciOi.payload.sig"),
            ("DurationSeconds", "900"),
        ]
    }

    #[test]
    fn parses_a_valid_request() {
        let request = parse_request(&form(&valid())).unwrap();
        assert_eq!(
            request.role_arn,
            "arn:jafari:iam::ten_default:role/uploader"
        );
        assert_eq!(request.session_name, "ci-run.42@example");
        assert_eq!(request.token, "eyJhbGciOi.payload.sig");
        assert_eq!(request.duration_secs, Some(900));
        assert!(
            !format!("{request:?}").contains("payload"),
            "tokens are redacted"
        );
        // `+` decodes to a space (and then fails the session name rules).
        let raw = b"Action=AssumeRoleWithWebIdentity&Version=2011-06-15&RoleArn=r1&RoleSessionName=a+b&WebIdentityToken=tttt";
        assert_eq!(parse_request(raw).unwrap_err().code, "ValidationError");
    }

    #[test]
    fn refuses_what_it_cannot_honour() {
        let code = |pairs: Vec<(&str, &str)>| parse_request(&form(&pairs)).unwrap_err().code;
        let with = |extra: (&'static str, &'static str)| {
            let mut pairs = valid();
            pairs.push(extra);
            pairs
        };
        let without = |name: &str| {
            valid()
                .into_iter()
                .filter(|(k, _)| *k != name)
                .collect::<Vec<_>>()
        };
        assert_eq!(code(with(("Policy", "{}"))), "ValidationError");
        assert_eq!(
            code(with(("PolicyArns.member.1.arn", "x"))),
            "ValidationError"
        );
        assert_eq!(
            code(with(("ProviderId", "graph.facebook.com"))),
            "ValidationError"
        );
        assert_eq!(code(with(("Surprise", "1"))), "ValidationError");
        assert_eq!(code(with(("RoleArn", "again"))), "ValidationError");
        assert_eq!(code(without("Action")), "MissingAction");
        assert_eq!(code(without("Version")), "InvalidAction");
        assert_eq!(code(without("RoleArn")), "ValidationError");
        assert_eq!(code(without("WebIdentityToken")), "ValidationError");
        let mut other = valid();
        other[0].1 = "AssumeRole";
        assert_eq!(code(other), "InvalidAction");
        let mut bad = valid();
        bad[5].1 = "-1";
        assert_eq!(code(bad), "ValidationError");
        let mut short = valid();
        short[3].1 = "x";
        assert_eq!(code(short), "ValidationError");
        let long = "t".repeat(MAX_TOKEN_LEN + 1);
        let mut huge = valid();
        huge[4].1 = &long;
        assert_eq!(code(huge), "ValidationError");
        let many = (0..40)
            .map(|i| format!("P{i}=1"))
            .collect::<Vec<_>>()
            .join("&");
        assert_eq!(
            parse_request(many.as_bytes()).unwrap_err().code,
            "ValidationError"
        );
        assert_eq!(
            parse_request(b"Action=%FF").unwrap_err().code,
            "ValidationError"
        );
    }

    #[test]
    fn role_arns() {
        let tenant = TenantId::from_raw("ten_default");
        let ok = |raw: &str| parse_role_arn(raw, &tenant).unwrap();
        assert_eq!(ok("arn:jafari:iam::ten_default:role/uploader"), "uploader");
        assert_eq!(ok("arn:jafari:iam:::role/uploader"), "uploader");
        assert_eq!(ok("arn:aws:iam::ten_default:role/read-only"), "read-only");
        assert_eq!(ok("uploader"), "uploader");
        let code = |raw: &str| parse_role_arn(raw, &tenant).unwrap_err().code;
        assert_eq!(
            code("arn:jafari:iam::ten_other:role/uploader"),
            "AccessDenied"
        );
        assert_eq!(code("arn:jafari:s3:::bucket"), "ValidationError");
        assert_eq!(
            code("arn:jafari:iam:eu:ten_default:role/x"),
            "ValidationError"
        );
        assert_eq!(
            code("arn:jafari:iam::ten_default:user/x"),
            "ValidationError"
        );
        assert_eq!(
            code("arn:jafari:iam::ten_default:role/path/x"),
            "ValidationError"
        );
        assert_eq!(code("Not A Role"), "ValidationError");
        assert_eq!(code("arn:gcp:iam::ten_default:role/x"), "ValidationError");
    }

    #[test]
    fn documents_escape_their_values() {
        let err = StsError::validation("a <b> & 'c'");
        let xml = err.to_xml("req-1");
        assert!(xml.contains("<Code>ValidationError</Code>"));
        assert!(xml.contains("<Type>Sender</Type>"));
        assert!(xml.contains("a &lt;b&gt; &amp; &apos;c&apos;"));
        assert!(
            StsError::internal()
                .to_xml("r")
                .contains("<Type>Receiver</Type>")
        );
    }
}
