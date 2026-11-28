//! OpenID Connect: admin-plane sign-in and data-plane web identities.
//!
//! The admin listener is the OIDC client (authorization code flow with
//! PKCE, RFC 7636): it sends the browser to the provider, exchanges the
//! returned code for tokens at the token endpoint over a back channel, and
//! validates the ID token here. Tokens never pass through the browser.
//!
//! The data-plane STS endpoint only validates tokens that clients bring
//! (`AssumeRoleWithWebIdentity`): [`OidcProvider::validator`] builds a
//! provider without client settings, and
//! [`OidcProvider::validate_web_identity`] checks a token exactly like an ID
//! token (without a nonce, and `azp` is not tied to a client id).
//!
//! * **Discovery:** `{issuer}/.well-known/openid-configuration`; the
//!   document's `issuer` must equal the configured issuer exactly.
//! * **Keys:** the JWKS is cached. A token whose `kid` is unknown triggers
//!   one refetch (at most every `jwks_min_refresh`), so rotated keys are
//!   picked up at once and removed keys stop working after the next fetch;
//!   the set is also refetched after `jwks_ttl`.
//! * **ID token:** asymmetric algorithms only (never `none` or HMAC), the
//!   header `alg` must be allowed and agree with the key; signature, `iss`,
//!   `aud` (one of the allowed audiences), `exp`, `nbf` and `iat` presence
//!   with a clock-skew leeway, the login's `nonce`, and `azp` when present.
//!
//! JWT and JWK handling is `jsonwebtoken` (RustCrypto backend); nothing
//! cryptographic is implemented here. Provider URLs must use HTTPS, except
//! on loopback addresses (development and tests). Redirects are not
//! followed, and response bodies are size-capped.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use jsonwebtoken::jwk::{AlgorithmParameters, Jwk, PublicKeyUse};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
use serde::Deserialize;
use serde_json::Value;

/// Largest discovery, JWKS or token response read.
const MAX_RESPONSE_BYTES: usize = 256 * 1024;
/// Most keys kept from one JWKS.
const MAX_KEYS: usize = 64;
/// Most groups taken from a token.
pub const MAX_GROUPS: usize = 256;
/// Longest group name or user id taken from a token.
const MAX_CLAIM_LEN: usize = 256;

/// Settings of one OpenID Connect provider.
#[derive(Clone)]
pub struct OidcSettings {
    /// Issuer URL, exactly as the provider writes it into `iss`.
    pub issuer: String,
    pub client_id: String,
    /// For confidential clients (sent with HTTP Basic authentication);
    /// public clients rely on PKCE alone.
    pub client_secret: Option<String>,
    /// Accepted `aud` values (empty: the client id).
    pub audiences: Vec<String>,
    /// The callback URL registered at the provider.
    pub redirect_url: String,
    pub scopes: Vec<String>,
    /// Claim that identifies the user in bindings (`sub` by default).
    pub user_claim: String,
    /// Claim shown as the user's name.
    pub name_claim: String,
    /// Claim (dotted path, e.g. `realm_access.roles`) holding the groups.
    pub groups_claim: Option<String>,
    pub clock_skew: Duration,
    pub algorithms: Vec<Algorithm>,
    pub jwks_ttl: Duration,
    pub jwks_min_refresh: Duration,
    pub timeout: Duration,
    /// Extra CA certificates (PEM) for the provider's TLS.
    pub ca_file: Option<PathBuf>,
}

impl std::fmt::Debug for OidcSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OidcSettings")
            .field("issuer", &self.issuer)
            .field("client_id", &self.client_id)
            .field("redirect_url", &self.redirect_url)
            .finish_non_exhaustive()
    }
}

/// Asymmetric algorithms accepted by default.
pub const DEFAULT_ALGORITHMS: [Algorithm; 9] = [
    Algorithm::RS256,
    Algorithm::RS384,
    Algorithm::RS512,
    Algorithm::PS256,
    Algorithm::PS384,
    Algorithm::PS512,
    Algorithm::ES256,
    Algorithm::ES384,
    Algorithm::EdDSA,
];

/// Parse an algorithm name, refusing symmetric ones.
pub fn parse_algorithm(name: &str) -> Option<Algorithm> {
    DEFAULT_ALGORITHMS
        .into_iter()
        .find(|a| format!("{a:?}").eq_ignore_ascii_case(name))
}

/// Why an ID token was refused (also the audit reason).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenRejection {
    Malformed,
    /// `alg` not allowed, or not the key's algorithm.
    Algorithm,
    /// No key with the token's `kid`, even after refetching the JWKS.
    UnknownKey,
    Signature,
    Issuer,
    Audience,
    Expired,
    NotYetValid,
    Nonce,
    /// `azp` names another client.
    AuthorizedParty,
    /// The user claim is missing or not a usable string.
    User,
}

impl TokenRejection {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Malformed => "MalformedToken",
            Self::Algorithm => "TokenAlgorithm",
            Self::UnknownKey => "UnknownSigningKey",
            Self::Signature => "InvalidSignature",
            Self::Issuer => "WrongIssuer",
            Self::Audience => "WrongAudience",
            Self::Expired => "TokenExpired",
            Self::NotYetValid => "TokenNotYetValid",
            Self::Nonce => "NonceMismatch",
            Self::AuthorizedParty => "WrongAuthorizedParty",
            Self::User => "MissingUserClaim",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum OidcError {
    /// The configuration cannot work (bad URL, insecure scheme, …).
    #[error("OIDC configuration: {0}")]
    Config(String),
    /// Discovery or JWKS could not be fetched or understood.
    #[error("OIDC provider: {0}")]
    Provider(String),
    /// The token endpoint refused the code or answered nonsense.
    #[error("OIDC code exchange: {0}")]
    Exchange(String),
    #[error("ID token rejected: {}", .0.as_str())]
    Token(TokenRejection),
}

impl OidcError {
    /// Short, stable reason for audit entries and metrics.
    pub fn reason(&self) -> &'static str {
        match self {
            Self::Config(_) => "OidcConfig",
            Self::Provider(_) => "OidcProvider",
            Self::Exchange(_) => "CodeExchange",
            Self::Token(rejection) => rejection.as_str(),
        }
    }
}

type Result<T> = std::result::Result<T, OidcError>;

/// Who signed in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OidcIdentity {
    /// The `sub` claim.
    pub subject: String,
    /// The configured user claim (what `oidc-user` bindings name).
    pub user: String,
    /// Display name (name claim, falling back to the user).
    pub name: String,
    pub groups: Vec<String>,
    /// `exp` of the ID token.
    pub expires_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProviderMetadata {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub jwks_uri: String,
}

struct KeySet {
    by_kid: HashMap<String, Jwk>,
    /// Keys without `kid` (usable only when they are the only key).
    unnamed: Vec<Jwk>,
    fetched_at: Instant,
}

pub struct OidcProvider {
    settings: OidcSettings,
    http: reqwest::Client,
    metadata: RwLock<Option<(Instant, Arc<ProviderMetadata>)>>,
    keys: RwLock<Option<Arc<KeySet>>>,
    /// One JWKS refetch at a time.
    refresh: tokio::sync::Mutex<()>,
}

fn is_loopback_host(host: &str) -> bool {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// HTTPS, or HTTP on a loopback host.
pub fn check_url(what: &str, url: &str) -> Result<()> {
    let parsed: http::Uri = url
        .parse()
        .map_err(|_| OidcError::Config(format!("{what} '{url}' is not a URL")))?;
    let host = parsed
        .host()
        .ok_or_else(|| OidcError::Config(format!("{what} '{url}' has no host")))?;
    match parsed.scheme_str() {
        Some("https") => Ok(()),
        Some("http") if is_loopback_host(host) => Ok(()),
        _ => Err(OidcError::Config(format!(
            "{what} '{url}' must use https (http is only allowed on loopback)"
        ))),
    }
}

fn tls_config(ca_file: Option<&PathBuf>) -> Result<rustls::ClientConfig> {
    let config = |e: String| OidcError::Config(format!("ca_file: {e}"));
    let mut roots = rustls::RootCertStore::empty();
    for cert in rustls_native_certs::load_native_certs().certs {
        let _ = roots.add(cert);
    }
    if let Some(path) = ca_file {
        use rustls::pki_types::CertificateDer;
        use rustls::pki_types::pem::PemObject;
        for cert in CertificateDer::pem_file_iter(path).map_err(|e| config(e.to_string()))? {
            roots
                .add(cert.map_err(|e| config(e.to_string()))?)
                .map_err(|e| config(e.to_string()))?;
        }
    }
    Ok(rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|e| OidcError::Config(e.to_string()))?
    .with_root_certificates(roots)
    .with_no_client_auth())
}

async fn read_capped(mut response: reqwest::Response) -> std::result::Result<Vec<u8>, String> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
        if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
            return Err(format!("response larger than {MAX_RESPONSE_BYTES} bytes"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Everything but RFC 3986 unreserved characters is percent-encoded.
const FORM: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

fn form_component(value: &str) -> String {
    percent_encoding::utf8_percent_encode(value, FORM).to_string()
}

/// `application/x-www-form-urlencoded` (also used for query strings).
fn form_encode(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", form_component(k), form_component(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// A claim by dotted path (`realm_access.roles`).
fn claim<'a>(claims: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.')
        .try_fold(claims, |value, part| value.as_object()?.get(part))
}

fn usable(value: &str) -> bool {
    !value.is_empty()
        && value.chars().count() <= MAX_CLAIM_LEN
        && !value.chars().any(char::is_control)
}

/// Groups from a claim that holds an array of strings or one string.
pub fn groups_from(claims: &Value, path: &str) -> Vec<String> {
    let mut groups = Vec::new();
    match claim(claims, path) {
        Some(Value::Array(items)) => {
            for item in items {
                if let Some(group) = item.as_str().filter(|g| usable(g))
                    && !groups.iter().any(|g| g == group)
                {
                    groups.push(group.to_owned());
                    if groups.len() == MAX_GROUPS {
                        break;
                    }
                }
            }
        }
        Some(Value::String(group)) if usable(group) => groups.push(group.clone()),
        _ => {}
    }
    groups
}

fn family_matches(jwk: &Jwk, alg: Algorithm) -> bool {
    use jsonwebtoken::jwk::EllipticCurve;
    match (&jwk.algorithm, alg) {
        (
            AlgorithmParameters::RSA(_),
            Algorithm::RS256
            | Algorithm::RS384
            | Algorithm::RS512
            | Algorithm::PS256
            | Algorithm::PS384
            | Algorithm::PS512,
        ) => true,
        (AlgorithmParameters::EllipticCurve(ec), Algorithm::ES256) => {
            ec.curve == EllipticCurve::P256
        }
        (AlgorithmParameters::EllipticCurve(ec), Algorithm::ES384) => {
            ec.curve == EllipticCurve::P384
        }
        (AlgorithmParameters::OctetKeyPair(_), Algorithm::EdDSA) => true,
        _ => false,
    }
}

impl OidcProvider {
    /// The admin plane's OIDC client.
    pub fn new(settings: OidcSettings) -> Result<Self> {
        check_url("redirect_url", &settings.redirect_url)?;
        if settings.client_id.is_empty() {
            return Err(OidcError::Config("client_id is required".into()));
        }
        Self::build(settings)
    }

    /// A token validator only (no client: `client_id`, `client_secret`,
    /// `redirect_url` and `scopes` are ignored). `audiences` must name the
    /// accepted `aud` values.
    pub fn validator(mut settings: OidcSettings) -> Result<Self> {
        if settings.audiences.is_empty() || settings.audiences.iter().any(String::is_empty) {
            return Err(OidcError::Config(
                "audiences must list the accepted aud values".into(),
            ));
        }
        settings.client_id.clear();
        settings.client_secret = None;
        settings.redirect_url.clear();
        settings.scopes.clear();
        Self::build(settings)
    }

    fn build(settings: OidcSettings) -> Result<Self> {
        check_url("issuer", &settings.issuer)?;
        if settings.algorithms.is_empty()
            || settings
                .algorithms
                .iter()
                .any(|a| !DEFAULT_ALGORITHMS.contains(a))
        {
            return Err(OidcError::Config(
                "algorithms must be a non-empty list of asymmetric JWS algorithms".into(),
            ));
        }
        if jsonwebtoken::crypto::CryptoProvider::try_get_default().is_none() {
            return Err(OidcError::Config(
                "no JWT crypto provider is available in this build".into(),
            ));
        }
        let http = reqwest::Client::builder()
            .use_preconfigured_tls(tls_config(settings.ca_file.as_ref())?)
            .timeout(settings.timeout)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| OidcError::Config(e.to_string()))?;
        Ok(Self {
            settings,
            http,
            metadata: RwLock::new(None),
            keys: RwLock::new(None),
            refresh: tokio::sync::Mutex::new(()),
        })
    }

    pub fn settings(&self) -> &OidcSettings {
        &self.settings
    }

    fn audiences(&self) -> Vec<String> {
        if self.settings.audiences.is_empty() {
            vec![self.settings.client_id.clone()]
        } else {
            self.settings.audiences.clone()
        }
    }

    async fn get_json(&self, what: &str, url: &str) -> Result<Value> {
        let provider = |e: String| OidcError::Provider(format!("{what}: {e}"));
        let response = self
            .http
            .get(url)
            .header("accept", "application/json")
            .send()
            .await
            .map_err(|e| provider(e.to_string()))?;
        if !response.status().is_success() {
            return Err(provider(format!("HTTP {}", response.status().as_u16())));
        }
        let body = read_capped(response).await.map_err(provider)?;
        serde_json::from_slice(&body).map_err(|e| provider(e.to_string()))
    }

    /// The provider's metadata (cached for `jwks_ttl`).
    pub async fn metadata(&self) -> Result<Arc<ProviderMetadata>> {
        if let Some((at, metadata)) = self
            .metadata
            .read()
            .expect("oidc metadata poisoned")
            .as_ref()
            && at.elapsed() < self.settings.jwks_ttl
        {
            return Ok(metadata.clone());
        }
        let url = format!(
            "{}/.well-known/openid-configuration",
            self.settings.issuer.trim_end_matches('/')
        );
        let document = self.get_json("discovery", &url).await?;
        let metadata: ProviderMetadata = serde_json::from_value(document)
            .map_err(|e| OidcError::Provider(format!("discovery: {e}")))?;
        if metadata.issuer != self.settings.issuer {
            return Err(OidcError::Provider(format!(
                "discovery names issuer '{}', expected '{}'",
                metadata.issuer, self.settings.issuer
            )));
        }
        for (what, url) in [
            ("authorization_endpoint", &metadata.authorization_endpoint),
            ("token_endpoint", &metadata.token_endpoint),
            ("jwks_uri", &metadata.jwks_uri),
        ] {
            check_url(what, url).map_err(|e| OidcError::Provider(e.to_string()))?;
        }
        let metadata = Arc::new(metadata);
        *self.metadata.write().expect("oidc metadata poisoned") =
            Some((Instant::now(), metadata.clone()));
        Ok(metadata)
    }

    /// Where to send the browser.
    pub async fn authorization_url(
        &self,
        state: &str,
        nonce: &str,
        code_challenge: &str,
    ) -> Result<String> {
        let metadata = self.metadata().await?;
        let scopes = self.settings.scopes.join(" ");
        let query: Vec<(&str, &str)> = vec![
            ("response_type", "code"),
            ("client_id", &self.settings.client_id),
            ("redirect_uri", &self.settings.redirect_url),
            ("scope", &scopes),
            ("state", state),
            ("nonce", nonce),
            ("code_challenge", code_challenge),
            ("code_challenge_method", "S256"),
        ];
        let encoded = form_encode(&query);
        let separator = if metadata.authorization_endpoint.contains('?') {
            '&'
        } else {
            '?'
        };
        Ok(format!(
            "{}{separator}{encoded}",
            metadata.authorization_endpoint
        ))
    }

    /// Exchange an authorization code (with its PKCE verifier) for the ID
    /// token, and validate it against the login's nonce.
    pub async fn exchange_code(
        &self,
        code: &str,
        code_verifier: &str,
        nonce: &str,
    ) -> Result<OidcIdentity> {
        let metadata = self.metadata().await?;
        let mut form = vec![
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", self.settings.redirect_url.as_str()),
            ("code_verifier", code_verifier),
        ];
        let mut request = self
            .http
            .post(&metadata.token_endpoint)
            .header("accept", "application/json");
        match &self.settings.client_secret {
            // client_secret_basic: both parts form-urlencoded (RFC 6749 §2.3.1).
            Some(secret) => {
                request = request.basic_auth(
                    form_component(&self.settings.client_id),
                    Some(form_component(secret)),
                );
            }
            None => form.push(("client_id", self.settings.client_id.as_str())),
        }
        let exchange = |e: String| OidcError::Exchange(e);
        let response = request
            .header("content-type", "application/x-www-form-urlencoded")
            .body(form_encode(&form))
            .send()
            .await
            .map_err(|e| exchange(e.to_string()))?;
        let status = response.status();
        let body = read_capped(response).await.map_err(exchange)?;
        if !status.is_success() {
            // The error code only (RFC 6749 §5.2); descriptions may echo input.
            let code = serde_json::from_slice::<Value>(&body)
                .ok()
                .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_owned))
                .unwrap_or_default();
            return Err(exchange(format!("HTTP {} {code}", status.as_u16())));
        }
        let tokens: Value = serde_json::from_slice(&body).map_err(|e| exchange(e.to_string()))?;
        let id_token = tokens
            .get("id_token")
            .and_then(Value::as_str)
            .ok_or_else(|| exchange("the response has no id_token".into()))?;
        self.validate_id_token(id_token, Some(nonce)).await
    }

    async fn fetch_keys(&self) -> Result<Arc<KeySet>> {
        let metadata = self.metadata().await?;
        let document = self.get_json("jwks", &metadata.jwks_uri).await?;
        let entries = document
            .get("keys")
            .and_then(Value::as_array)
            .ok_or_else(|| OidcError::Provider("jwks: no keys array".into()))?;
        let mut set = KeySet {
            by_kid: HashMap::new(),
            unnamed: Vec::new(),
            fetched_at: Instant::now(),
        };
        // Keys this library cannot use (other key types, encryption keys)
        // are skipped one by one rather than failing the whole set.
        for entry in entries.iter().take(MAX_KEYS) {
            let Ok(jwk) = serde_json::from_value::<Jwk>(entry.clone()) else {
                continue;
            };
            if matches!(jwk.algorithm, AlgorithmParameters::OctetKey(_))
                || matches!(&jwk.common.public_key_use, Some(u) if *u != PublicKeyUse::Signature)
            {
                continue;
            }
            match jwk.common.key_id.clone() {
                Some(kid) => {
                    set.by_kid.insert(kid, jwk);
                }
                None => set.unnamed.push(jwk),
            }
        }
        let set = Arc::new(set);
        *self.keys.write().expect("oidc keys poisoned") = Some(set.clone());
        tracing::debug!(
            keys = set.by_kid.len() + set.unnamed.len(),
            "fetched the OIDC JWKS"
        );
        Ok(set)
    }

    fn cached_keys(&self) -> Option<Arc<KeySet>> {
        self.keys.read().expect("oidc keys poisoned").clone()
    }

    fn pick(set: &KeySet, kid: Option<&str>) -> Option<Jwk> {
        match kid {
            Some(kid) => set.by_kid.get(kid).cloned(),
            None => {
                let mut all = set.by_kid.values().chain(set.unnamed.iter());
                match (all.next(), all.next()) {
                    (Some(only), None) => Some(only.clone()),
                    _ => None,
                }
            }
        }
    }

    /// The key for `kid`, refetching the JWKS when it is unknown (at most
    /// every `jwks_min_refresh`) or the cached set is older than `jwks_ttl`.
    async fn key_for(&self, kid: Option<&str>) -> Result<Jwk> {
        if let Some(set) = self.cached_keys()
            && set.fetched_at.elapsed() < self.settings.jwks_ttl
            && let Some(jwk) = Self::pick(&set, kid)
        {
            return Ok(jwk);
        }
        let _guard = self.refresh.lock().await;
        // Another request may have refreshed while we waited.
        let set = match self.cached_keys() {
            Some(set)
                if set.fetched_at.elapsed() < self.settings.jwks_min_refresh
                    || (set.fetched_at.elapsed() < self.settings.jwks_ttl
                        && Self::pick(&set, kid).is_some()) =>
            {
                set
            }
            _ => self.fetch_keys().await?,
        };
        Self::pick(&set, kid).ok_or(OidcError::Token(TokenRejection::UnknownKey))
    }

    /// Validate an ID token; `nonce` must match when given.
    pub async fn validate_id_token(
        &self,
        token: &str,
        nonce: Option<&str>,
    ) -> Result<OidcIdentity> {
        self.validate(token, nonce)
            .await
            .map(|(identity, _)| identity)
    }

    /// Validate a web identity token (STS): signature, issuer, audience,
    /// expiry as for ID tokens; no nonce. Returns the identity and the
    /// accepted audience the token names.
    pub async fn validate_web_identity(&self, token: &str) -> Result<(OidcIdentity, String)> {
        self.validate(token, None).await
    }

    async fn validate(&self, token: &str, nonce: Option<&str>) -> Result<(OidcIdentity, String)> {
        let reject = OidcError::Token;
        let header = decode_header(token).map_err(|_| reject(TokenRejection::Malformed))?;
        if !self.settings.algorithms.contains(&header.alg) {
            return Err(reject(TokenRejection::Algorithm));
        }
        let jwk = self.key_for(header.kid.as_deref()).await?;
        if !family_matches(&jwk, header.alg)
            || jwk
                .common
                .key_algorithm
                .is_some_and(|alg| format!("{alg:?}") != format!("{:?}", header.alg))
        {
            return Err(reject(TokenRejection::Algorithm));
        }
        let key = DecodingKey::from_jwk(&jwk).map_err(|_| reject(TokenRejection::UnknownKey))?;
        let mut validation = Validation::new(header.alg);
        validation.leeway = self.settings.clock_skew.as_secs();
        validation.validate_nbf = true;
        validation.set_issuer(&[&self.settings.issuer]);
        validation.set_audience(&self.audiences());
        validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        let claims = decode::<Value>(token, &key, &validation)
            .map_err(|e| {
                use jsonwebtoken::errors::ErrorKind as K;
                reject(match e.kind() {
                    K::InvalidSignature => TokenRejection::Signature,
                    K::InvalidIssuer => TokenRejection::Issuer,
                    K::InvalidAudience => TokenRejection::Audience,
                    K::ExpiredSignature => TokenRejection::Expired,
                    K::ImmatureSignature => TokenRejection::NotYetValid,
                    K::InvalidAlgorithm | K::InvalidAlgorithmName => TokenRejection::Algorithm,
                    K::MissingRequiredClaim(claim) if claim == "iss" => TokenRejection::Issuer,
                    K::MissingRequiredClaim(claim) if claim == "aud" => TokenRejection::Audience,
                    K::MissingRequiredClaim(claim) if claim == "sub" => TokenRejection::User,
                    _ => TokenRejection::Malformed,
                })
            })?
            .claims;
        if claims.get("iat").and_then(Value::as_i64).is_none() {
            return Err(reject(TokenRejection::Malformed));
        }
        if let Some(expected) = nonce
            && claims.get("nonce").and_then(Value::as_str) != Some(expected)
        {
            return Err(reject(TokenRejection::Nonce));
        }
        // A validator has no client id: `azp` then names the client that
        // requested the token, which the audience check already covers.
        if let Some(azp) = claims.get("azp").and_then(Value::as_str)
            && !self.settings.client_id.is_empty()
            && azp != self.settings.client_id
        {
            return Err(reject(TokenRejection::AuthorizedParty));
        }
        let audiences = self.audiences();
        let audience = match claims.get("aud") {
            Some(Value::String(aud)) => Some(aud.as_str()),
            Some(Value::Array(auds)) => auds
                .iter()
                .filter_map(Value::as_str)
                .find(|aud| audiences.iter().any(|a| a == aud)),
            _ => None,
        }
        .filter(|aud| audiences.iter().any(|a| a == aud))
        .ok_or(reject(TokenRejection::Audience))?
        .to_owned();
        let text = |path: &str| {
            claim(&claims, path)
                .and_then(Value::as_str)
                .filter(|v| usable(v))
                .map(str::to_owned)
        };
        let subject = text("sub").ok_or(reject(TokenRejection::User))?;
        let user = text(&self.settings.user_claim).ok_or(reject(TokenRejection::User))?;
        let name = text(&self.settings.name_claim).unwrap_or_else(|| user.clone());
        let groups = self
            .settings
            .groups_claim
            .as_deref()
            .map(|path| groups_from(&claims, path))
            .unwrap_or_default();
        let expires_at = claims
            .get("exp")
            .and_then(Value::as_i64)
            .and_then(|exp| chrono::DateTime::from_timestamp(exp, 0))
            .ok_or(reject(TokenRejection::Malformed))?;
        Ok((
            OidcIdentity {
                subject,
                user,
                name,
                groups,
                expires_at,
            },
            audience,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls_must_be_https_except_on_loopback() {
        assert!(check_url("issuer", "https://id.example.com/realms/x").is_ok());
        assert!(check_url("issuer", "http://127.0.0.1:8080").is_ok());
        assert!(check_url("issuer", "http://localhost/x").is_ok());
        assert!(check_url("issuer", "http://[::1]:9/").is_ok());
        assert!(check_url("issuer", "http://id.example.com").is_err());
        assert!(check_url("issuer", "ftp://id.example.com").is_err());
        assert!(check_url("issuer", "not a url").is_err());
    }

    #[test]
    fn group_claims() {
        let claims = json!({
            "groups": ["ops", "ops", "", 7, "dev"],
            "realm_access": { "roles": ["storage-admin"] },
            "team": "media",
        });
        assert_eq!(groups_from(&claims, "groups"), ["ops", "dev"]);
        assert_eq!(
            groups_from(&claims, "realm_access.roles"),
            ["storage-admin"]
        );
        assert_eq!(groups_from(&claims, "team"), ["media"]);
        assert!(groups_from(&claims, "missing.path").is_empty());
    }

    #[test]
    fn only_asymmetric_algorithms_parse() {
        assert_eq!(parse_algorithm("rs256"), Some(Algorithm::RS256));
        assert_eq!(parse_algorithm("EdDSA"), Some(Algorithm::EdDSA));
        assert_eq!(parse_algorithm("HS256"), None);
        assert_eq!(parse_algorithm("none"), None);
    }
}
