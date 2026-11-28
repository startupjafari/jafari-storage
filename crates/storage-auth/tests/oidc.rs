//! OpenID Connect against an in-process mock provider: discovery, JWKS
//! (with rotation), the code exchange with PKCE, and ID token validation.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use serde_json::{Value, json};
use storage_auth::oidc::{
    DEFAULT_ALGORITHMS, OidcError, OidcProvider, OidcSettings, TokenRejection,
};

const CLIENT_ID: &str = "jafari-console";

/// A signing key with its public JWK.
struct Signer {
    kid: String,
    key: EncodingKey,
    jwk: Value,
}

fn signer(kid: &str) -> Signer {
    let pair = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    let raw = pair.public_key_raw();
    assert_eq!(raw.len(), 65, "uncompressed P-256 point");
    Signer {
        kid: kid.into(),
        key: EncodingKey::from_ec_der(&pair.serialize_der()),
        jwk: json!({
            "kty": "EC",
            "crv": "P-256",
            "x": URL_SAFE_NO_PAD.encode(&raw[1..33]),
            "y": URL_SAFE_NO_PAD.encode(&raw[33..65]),
            "kid": kid,
            "use": "sig",
            "alg": "ES256",
        }),
    }
}

#[derive(Default)]
struct MockState {
    issuer: String,
    jwks: Vec<Value>,
    jwks_fetches: u32,
    /// code -> id_token
    codes: HashMap<String, String>,
    /// (Authorization header, form body) of the last token request.
    last_token_request: Option<(Option<String>, String)>,
}

type Mock = Arc<Mutex<MockState>>;

async fn discovery(State(mock): State<Mock>) -> Json<Value> {
    let issuer = mock.lock().unwrap().issuer.clone();
    Json(json!({
        "issuer": issuer,
        "authorization_endpoint": format!("{issuer}/authorize"),
        "token_endpoint": format!("{issuer}/token"),
        "jwks_uri": format!("{issuer}/jwks"),
        "response_types_supported": ["code"],
    }))
}

async fn jwks(State(mock): State<Mock>) -> Json<Value> {
    let mut mock = mock.lock().unwrap();
    mock.jwks_fetches += 1;
    // One key this library cannot use must not spoil the set.
    let mut keys = vec![json!({ "kty": "unknown-kty", "kid": "odd" })];
    keys.extend(mock.jwks.iter().cloned());
    Json(json!({ "keys": keys }))
}

async fn token(State(mock): State<Mock>, headers: HeaderMap, body: String) -> Response {
    let mut mock = mock.lock().unwrap();
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    mock.last_token_request = Some((auth, body.clone()));
    let code = body
        .split('&')
        .find_map(|pair| pair.strip_prefix("code="))
        .unwrap_or_default()
        .to_owned();
    match mock.codes.remove(&code) {
        Some(id_token) => Json(json!({
            "access_token": "opaque",
            "token_type": "Bearer",
            "id_token": id_token,
        }))
        .into_response(),
        None => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid_grant", "error_description": "echo <script>" })),
        )
            .into_response(),
    }
}

struct Provider {
    mock: Mock,
    issuer: String,
}

impl Provider {
    async fn start(keys: &[&Signer]) -> Self {
        let mock: Mock = Arc::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let issuer = format!("http://{}", listener.local_addr().unwrap());
        {
            let mut state = mock.lock().unwrap();
            state.issuer = issuer.clone();
            state.jwks = keys.iter().map(|k| k.jwk.clone()).collect();
        }
        let app = Router::new()
            .route("/.well-known/openid-configuration", get(discovery))
            .route("/jwks", get(jwks))
            .route("/token", post(token))
            .with_state(mock.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { mock, issuer }
    }

    fn settings(&self) -> OidcSettings {
        OidcSettings {
            issuer: self.issuer.clone(),
            client_id: CLIENT_ID.into(),
            client_secret: None,
            audiences: Vec::new(),
            redirect_url: "http://127.0.0.1:9001/admin/v1/auth/oidc/callback".into(),
            scopes: vec!["openid".into(), "profile".into()],
            user_claim: "sub".into(),
            name_claim: "preferred_username".into(),
            groups_claim: Some("realm_access.roles".into()),
            clock_skew: Duration::from_secs(30),
            algorithms: DEFAULT_ALGORITHMS.to_vec(),
            jwks_ttl: Duration::from_secs(3600),
            jwks_min_refresh: Duration::ZERO,
            timeout: Duration::from_secs(5),
            ca_file: None,
        }
    }

    fn claims(&self) -> Value {
        let now = chrono::Utc::now().timestamp();
        json!({
            "iss": self.issuer,
            "sub": "user-123",
            "aud": CLIENT_ID,
            "iat": now,
            "nbf": now,
            "exp": now + 300,
            "nonce": "n-1",
            "preferred_username": "alice",
            "realm_access": { "roles": ["storage-admins", "staff"] },
        })
    }

    fn set_keys(&self, keys: &[&Signer]) {
        self.mock.lock().unwrap().jwks = keys.iter().map(|k| k.jwk.clone()).collect();
    }

    fn fetches(&self) -> u32 {
        self.mock.lock().unwrap().jwks_fetches
    }
}

fn sign(signer: &Signer, claims: &Value) -> String {
    let mut header = Header::new(Algorithm::ES256);
    header.kid = Some(signer.kid.clone());
    encode(&header, claims, &signer.key).unwrap()
}

fn rejection(result: Result<storage_auth::oidc::OidcIdentity, OidcError>) -> TokenRejection {
    match result {
        Err(OidcError::Token(rejection)) => rejection,
        other => panic!("expected a token rejection, got {other:?}"),
    }
}

#[tokio::test]
async fn valid_token_yields_the_identity_and_groups() {
    let key = signer("k1");
    let idp = Provider::start(&[&key]).await;
    let oidc = OidcProvider::new(idp.settings()).unwrap();
    let identity = oidc
        .validate_id_token(&sign(&key, &idp.claims()), Some("n-1"))
        .await
        .unwrap();
    assert_eq!(identity.subject, "user-123");
    assert_eq!(identity.user, "user-123");
    assert_eq!(identity.name, "alice");
    assert_eq!(identity.groups, ["storage-admins", "staff"]);
}

#[tokio::test]
async fn issuer_audience_time_and_nonce_are_enforced() {
    let key = signer("k1");
    let idp = Provider::start(&[&key]).await;
    let oidc = OidcProvider::new(idp.settings()).unwrap();
    let check = |mutate: &dyn Fn(&mut Value)| {
        let mut claims = idp.claims();
        mutate(&mut claims);
        sign(&key, &claims)
    };
    let now = chrono::Utc::now().timestamp();

    let wrong_issuer = check(&|c| c["iss"] = json!("https://evil.example.com"));
    assert_eq!(
        rejection(oidc.validate_id_token(&wrong_issuer, None).await),
        TokenRejection::Issuer
    );
    let wrong_audience = check(&|c| c["aud"] = json!("another-client"));
    assert_eq!(
        rejection(oidc.validate_id_token(&wrong_audience, None).await),
        TokenRejection::Audience
    );
    let expired = check(&|c| c["exp"] = json!(now - 120));
    assert_eq!(
        rejection(oidc.validate_id_token(&expired, None).await),
        TokenRejection::Expired
    );
    // Within the clock-skew leeway (30 s) an expired token still passes.
    let barely = check(&|c| c["exp"] = json!(now - 10));
    assert!(oidc.validate_id_token(&barely, None).await.is_ok());
    let early = check(&|c| c["nbf"] = json!(now + 600));
    assert_eq!(
        rejection(oidc.validate_id_token(&early, None).await),
        TokenRejection::NotYetValid
    );
    let token = sign(&key, &idp.claims());
    assert_eq!(
        rejection(oidc.validate_id_token(&token, Some("other-nonce")).await),
        TokenRejection::Nonce
    );
    let other_party = check(&|c| {
        c["aud"] = json!([CLIENT_ID, "api"]);
        c["azp"] = json!("api");
    });
    assert_eq!(
        rejection(oidc.validate_id_token(&other_party, None).await),
        TokenRejection::AuthorizedParty
    );
    // Accepted audiences can be configured.
    let mut settings = idp.settings();
    settings.audiences = vec!["another-client".into()];
    let other = OidcProvider::new(settings).unwrap();
    assert!(other.validate_id_token(&wrong_audience, None).await.is_ok());
    assert_eq!(
        rejection(other.validate_id_token(&token, None).await),
        TokenRejection::Audience
    );
}

#[tokio::test]
async fn forged_and_unsigned_tokens_are_refused() {
    let key = signer("k1");
    let idp = Provider::start(&[&key]).await;
    let oidc = OidcProvider::new(idp.settings()).unwrap();
    // A key the provider never published, under a known kid.
    let impostor = Signer {
        kid: "k1".into(),
        ..signer("k1")
    };
    assert_eq!(
        rejection(
            oidc.validate_id_token(&sign(&impostor, &idp.claims()), None)
                .await
        ),
        TokenRejection::Signature
    );
    // An unknown kid, even after refetching the JWKS.
    let unknown = signer("k9");
    assert_eq!(
        rejection(
            oidc.validate_id_token(&sign(&unknown, &idp.claims()), None)
                .await
        ),
        TokenRejection::UnknownKey
    );
    // HMAC with a guessable secret and `alg: none` are never accepted.
    let mut hs = Header::new(Algorithm::HS256);
    hs.kid = Some("k1".into());
    let hmac = encode(
        &hs,
        &idp.claims(),
        &EncodingKey::from_secret(b"secret").unwrap(),
    )
    .unwrap();
    assert_eq!(
        rejection(oidc.validate_id_token(&hmac, None).await),
        TokenRejection::Algorithm
    );
    let payload = URL_SAFE_NO_PAD.encode(idp.claims().to_string());
    let none = format!(
        "{}.{payload}.",
        URL_SAFE_NO_PAD.encode(r#"{"alg":"none","kid":"k1"}"#)
    );
    assert_eq!(
        rejection(oidc.validate_id_token(&none, None).await),
        TokenRejection::Malformed
    );
    assert_eq!(
        rejection(oidc.validate_id_token("not-a-jwt", None).await),
        TokenRejection::Malformed
    );
}

#[tokio::test]
async fn rotated_keys_are_picked_up_and_retired_keys_refused() {
    let old = signer("2025");
    let idp = Provider::start(&[&old]).await;
    let oidc = OidcProvider::new(idp.settings()).unwrap();
    assert!(
        oidc.validate_id_token(&sign(&old, &idp.claims()), None)
            .await
            .is_ok()
    );
    let fetches = idp.fetches();
    // Cached: no refetch for a known key.
    assert!(
        oidc.validate_id_token(&sign(&old, &idp.claims()), None)
            .await
            .is_ok()
    );
    assert_eq!(idp.fetches(), fetches);

    // The provider rotates: a token under the new kid triggers a refetch.
    let new = signer("2026");
    idp.set_keys(&[&new]);
    assert!(
        oidc.validate_id_token(&sign(&new, &idp.claims()), None)
            .await
            .is_ok()
    );
    assert_eq!(idp.fetches(), fetches + 1);
    // The retired key is gone from the refreshed set.
    assert_eq!(
        rejection(
            oidc.validate_id_token(&sign(&old, &idp.claims()), None)
                .await
        ),
        TokenRejection::UnknownKey
    );
}

#[tokio::test]
async fn unknown_kids_refetch_at_most_once_per_interval() {
    let key = signer("k1");
    let idp = Provider::start(&[&key]).await;
    let mut settings = idp.settings();
    settings.jwks_min_refresh = Duration::from_secs(3600);
    let oidc = OidcProvider::new(settings).unwrap();
    assert!(
        oidc.validate_id_token(&sign(&key, &idp.claims()), None)
            .await
            .is_ok()
    );
    let fetches = idp.fetches();
    let stranger = signer("nope");
    for _ in 0..5 {
        let _ = oidc
            .validate_id_token(&sign(&stranger, &idp.claims()), None)
            .await;
    }
    assert_eq!(
        idp.fetches(),
        fetches,
        "random kids cannot hammer the provider"
    );
}

#[tokio::test]
async fn code_exchange_sends_the_verifier_and_client_secret() {
    let key = signer("k1");
    let idp = Provider::start(&[&key]).await;
    let mut settings = idp.settings();
    settings.client_secret = Some("s3cr:et".into());
    let oidc = OidcProvider::new(settings).unwrap();

    let url = oidc
        .authorization_url("st ate", "n-1", "challenge")
        .await
        .unwrap();
    assert!(url.starts_with(&format!("{}/authorize?response_type=code", idp.issuer)));
    for part in [
        "client_id=jafari-console",
        "state=st%20ate",
        "nonce=n-1",
        "code_challenge=challenge",
        "code_challenge_method=S256",
        "scope=openid%20profile",
        "redirect_uri=http%3A%2F%2F127.0.0.1%3A9001%2Fadmin%2Fv1%2Fauth%2Foidc%2Fcallback",
    ] {
        assert!(url.contains(part), "{part} in {url}");
    }

    idp.mock
        .lock()
        .unwrap()
        .codes
        .insert("code-1".into(), sign(&key, &idp.claims()));
    let identity = oidc
        .exchange_code("code-1", "verifier-1", "n-1")
        .await
        .unwrap();
    assert_eq!(identity.name, "alice");
    let (auth, body) = idp.mock.lock().unwrap().last_token_request.clone().unwrap();
    assert!(body.contains("grant_type=authorization_code"));
    assert!(body.contains("code_verifier=verifier-1"));
    assert!(
        !body.contains("client_id"),
        "confidential clients use basic auth"
    );
    let expected = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode("jafari-console:s3cr%3Aet")
    );
    assert_eq!(auth.as_deref(), Some(expected.as_str()));

    // Codes are single-use at the provider; errors carry only the code.
    match oidc.exchange_code("code-1", "verifier-1", "n-1").await {
        Err(OidcError::Exchange(message)) => {
            assert!(message.contains("invalid_grant"));
            assert!(!message.contains("script"));
        }
        other => panic!("expected an exchange error, got {other:?}"),
    }
}

#[tokio::test]
async fn discovery_must_name_the_configured_issuer() {
    let key = signer("k1");
    let idp = Provider::start(&[&key]).await;
    let mut settings = idp.settings();
    settings.issuer = format!("{}/", idp.issuer);
    let oidc = OidcProvider::new(settings).unwrap();
    assert!(matches!(
        oidc.validate_id_token(&sign(&key, &idp.claims()), None)
            .await,
        Err(OidcError::Provider(_))
    ));
    let mut insecure = idp.settings();
    insecure.issuer = "http://id.example.com".into();
    assert!(matches!(
        OidcProvider::new(insecure),
        Err(OidcError::Config(_))
    ));
}
