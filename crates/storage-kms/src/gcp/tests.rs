//! Cloud KMS against an in-process emulation of the REST API, the OAuth
//! token endpoint (verifying the service-account JWT) and the metadata
//! server.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, Uri};
use axum::response::Response;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use ring::signature::KeyPair;
use serde_json::{Value, json};

use super::*;
use crate::testing::{fast_retries, reply, serve};

const KEY: &str = "projects/jafari-test/locations/europe-west3/keyRings/jafari/cryptoKeys/kek";
/// A throwaway RSA key generated for these tests only.
const TEST_KEY_PEM: &str = include_str!("test-service-account.pem");
const EMAIL: &str = "jafari@jafari-test.iam.gserviceaccount.com";

#[derive(Default)]
struct Mock {
    /// Public key of the test service account (JWT verification).
    public_key: Vec<u8>,
    tokens: Vec<String>,
    revoked: Vec<String>,
    primary: u64,
    versions: u64,
    /// ciphertext → (version, AAD, plaintext base64)
    ciphertexts: HashMap<String, (u64, String, String)>,
    /// Answer the next N KMS calls with 429 / 503.
    throttle: u32,
    unavailable: u32,
    /// Answer KMS calls with 403.
    deny: bool,
    /// Operations (`encrypt`, `getCryptoKey`, …) that reached the handler.
    calls: Vec<String>,
    token_requests: u32,
    metadata_requests: u32,
    last_claims: Value,
}

type Shared = Arc<Mutex<Mock>>;

fn google_error(status: u16, kind: &str, message: &str) -> Response {
    reply(
        status,
        json!({ "error": { "code": status, "message": message, "status": kind } }),
    )
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
}

fn form(body: &[u8]) -> HashMap<String, String> {
    String::from_utf8_lossy(body)
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(k, v)| {
            (
                k.to_owned(),
                percent_encoding::percent_decode_str(v)
                    .decode_utf8_lossy()
                    .into_owned(),
            )
        })
        .collect()
}

fn issue_token(mock: &mut Mock) -> Response {
    let token = format!("ya29.token-{}", mock.tokens.len());
    mock.tokens.push(token.clone());
    reply(
        200,
        json!({ "access_token": token, "expires_in": 3599, "token_type": "Bearer" }),
    )
}

/// The OAuth token endpoint: verifies the JWT bearer assertion.
fn token_endpoint(mock: &mut Mock, url: &str, body: &[u8]) -> Response {
    mock.token_requests += 1;
    let form = form(body);
    if form.get("grant_type").map(String::as_str)
        != Some("urn:ietf:params:oauth:grant-type:jwt-bearer")
    {
        return reply(400, json!({ "error": "unsupported_grant_type" }));
    }
    let assertion = form.get("assertion").cloned().unwrap_or_default();
    let parts: Vec<&str> = assertion.split('.').collect();
    if parts.len() != 3 {
        return reply(400, json!({ "error": "invalid_grant" }));
    }
    let signature = B64URL.decode(parts[2]).unwrap_or_default();
    let verified = ring::signature::UnparsedPublicKey::new(
        &ring::signature::RSA_PKCS1_2048_8192_SHA256,
        &mock.public_key,
    )
    .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &signature);
    if verified.is_err() {
        return reply(
            400,
            json!({ "error": "invalid_grant", "error_description": "bad signature" }),
        );
    }
    let header: Value = serde_json::from_slice(&B64URL.decode(parts[0]).unwrap()).unwrap();
    let claims: Value = serde_json::from_slice(&B64URL.decode(parts[1]).unwrap()).unwrap();
    let now = chrono::Utc::now().timestamp() as u64;
    let valid = header["alg"] == "RS256"
        && header["kid"] == "test-key-id"
        && claims["iss"] == EMAIL
        && claims["scope"] == auth::SCOPE
        && claims["aud"] == format!("{url}/token")
        && claims["exp"].as_u64().is_some_and(|exp| exp > now);
    mock.last_claims = claims;
    if !valid {
        return reply(
            400,
            json!({ "error": "invalid_grant", "error_description": "claims" }),
        );
    }
    issue_token(mock)
}

fn kms(mock: &mut Mock, method: &Method, path: &str, headers: &HeaderMap, body: &[u8]) -> Response {
    let token = header(headers, "authorization")
        .strip_prefix("Bearer ")
        .unwrap_or_default()
        .to_owned();
    if !mock.tokens.contains(&token) || mock.revoked.contains(&token) {
        return google_error(
            401,
            "UNAUTHENTICATED",
            "Request had invalid authentication credentials.",
        );
    }
    let Some(rest) = path.strip_prefix("/v1/") else {
        return google_error(404, "NOT_FOUND", "no such path");
    };
    let operation = match (method.as_str(), rest) {
        ("GET", r) if r == KEY => "getCryptoKey",
        ("GET", r) if r.starts_with(&format!("{KEY}/cryptoKeyVersions/")) => "getCryptoKeyVersion",
        ("POST", r) if r == format!("{KEY}:encrypt") => "encrypt",
        ("POST", r) if r == format!("{KEY}:decrypt") => "decrypt",
        ("POST", r) if r == format!("{KEY}/cryptoKeyVersions") => "createCryptoKeyVersion",
        ("POST", r) if r == format!("{KEY}:updatePrimaryVersion") => "updatePrimaryVersion",
        _ => return google_error(404, "NOT_FOUND", "no such resource"),
    };
    mock.calls.push(operation.to_owned());
    if mock.throttle > 0 {
        mock.throttle -= 1;
        return google_error(429, "RESOURCE_EXHAUSTED", "Quota exceeded");
    }
    if mock.unavailable > 0 {
        mock.unavailable -= 1;
        return google_error(503, "UNAVAILABLE", "try again");
    }
    if mock.deny {
        return google_error(
            403,
            "PERMISSION_DENIED",
            "Permission 'cloudkms.cryptoKeyVersions.useToEncrypt' denied",
        );
    }
    let request: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let crc = |field: &str, data: &[u8]| {
        request[field].as_str() == Some(crc32c::crc32c(data).to_string().as_str())
    };
    let version_name = |v: u64| format!("{KEY}/cryptoKeyVersions/{v}");
    match operation {
        "getCryptoKey" => reply(
            200,
            json!({
                "name": KEY,
                "purpose": "ENCRYPT_DECRYPT",
                "primary": { "name": version_name(mock.primary), "state": "ENABLED" },
            }),
        ),
        "getCryptoKeyVersion" => reply(200, json!({ "name": rest, "state": "ENABLED" })),
        "encrypt" => {
            let plaintext = request["plaintext"].as_str().unwrap_or_default().to_owned();
            let aad = request["additionalAuthenticatedData"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            let plaintext_ok = crc("plaintextCrc32c", &B64.decode(&plaintext).unwrap());
            let aad_ok = crc(
                "additionalAuthenticatedDataCrc32c",
                &B64.decode(&aad).unwrap(),
            );
            let raw = format!("gcp-ct-{}", mock.ciphertexts.len());
            let ciphertext = B64.encode(&raw);
            mock.ciphertexts
                .insert(ciphertext.clone(), (mock.primary, aad, plaintext));
            reply(
                200,
                json!({
                    "name": version_name(mock.primary),
                    "ciphertext": ciphertext,
                    "ciphertextCrc32c": crc32c::crc32c(raw.as_bytes()).to_string(),
                    "verifiedPlaintextCrc32c": plaintext_ok,
                    "verifiedAdditionalAuthenticatedDataCrc32c": aad_ok,
                    "protectionLevel": "SOFTWARE",
                }),
            )
        }
        "decrypt" => {
            let ciphertext = request["ciphertext"].as_str().unwrap_or_default();
            let aad = request["additionalAuthenticatedData"]
                .as_str()
                .unwrap_or_default();
            if !crc(
                "ciphertextCrc32c",
                &B64.decode(ciphertext).unwrap_or_default(),
            ) || !crc(
                "additionalAuthenticatedDataCrc32c",
                &B64.decode(aad).unwrap_or_default(),
            ) {
                return google_error(400, "INVALID_ARGUMENT", "checksum mismatch");
            }
            match mock.ciphertexts.get(ciphertext) {
                Some((version, stored_aad, plaintext)) if stored_aad == aad => {
                    let raw = B64.decode(plaintext).unwrap();
                    reply(
                        200,
                        json!({
                            "plaintext": plaintext,
                            "plaintextCrc32c": crc32c::crc32c(&raw).to_string(),
                            "usedPrimary": *version == mock.primary,
                        }),
                    )
                }
                _ => google_error(
                    400,
                    "INVALID_ARGUMENT",
                    "Decryption failed: the ciphertext is invalid.",
                ),
            }
        }
        "createCryptoKeyVersion" => {
            mock.versions += 1;
            reply(
                200,
                json!({ "name": version_name(mock.versions), "state": "PENDING_GENERATION" }),
            )
        }
        "updatePrimaryVersion" => {
            let Some(id) = request["cryptoKeyVersionId"]
                .as_str()
                .and_then(|v| v.parse::<u64>().ok())
                .filter(|v| *v <= mock.versions)
            else {
                return google_error(400, "INVALID_ARGUMENT", "no such version");
            };
            mock.primary = id;
            reply(
                200,
                json!({ "name": KEY, "primary": { "name": version_name(id), "state": "ENABLED" } }),
            )
        }
        _ => unreachable!(),
    }
}

async fn handler(
    State((state, url)): State<(Shared, Arc<Mutex<String>>)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let mut mock = state.lock().unwrap();
    let path = uri.path();
    if method == Method::POST && path == "/token" {
        let url = url.lock().unwrap().clone();
        return token_endpoint(&mut mock, &url, &body);
    }
    if path == "/computeMetadata/v1/instance/service-accounts/default/token" {
        mock.metadata_requests += 1;
        if header(&headers, "metadata-flavor") != "Google" {
            return reply(403, json!({}));
        }
        return issue_token(&mut mock);
    }
    kms(&mut mock, &method, path, &headers, &body)
}

async fn server() -> (Shared, String) {
    use rustls::pki_types::PrivatePkcs8KeyDer;
    use rustls::pki_types::pem::PemObject;
    let der = PrivatePkcs8KeyDer::from_pem_slice(TEST_KEY_PEM.as_bytes()).unwrap();
    let pair = ring::signature::RsaKeyPair::from_pkcs8(der.secret_pkcs8_der()).unwrap();
    let state = Arc::new(Mutex::new(Mock {
        public_key: pair.public_key().as_ref().to_vec(),
        primary: 1,
        versions: 1,
        ..Default::default()
    }));
    let url_cell = Arc::new(Mutex::new(String::new()));
    let router = axum::Router::new()
        .fallback(handler)
        .with_state((state.clone(), url_cell.clone()));
    let url = serve(router).await;
    *url_cell.lock().unwrap() = url.clone();
    (state, url)
}

fn service_account(url: &str) -> GcpCredentials {
    GcpCredentials::Json(Zeroizing::new(
        json!({
            "type": "service_account",
            "project_id": "jafari-test",
            "private_key_id": "test-key-id",
            "private_key": TEST_KEY_PEM,
            "client_email": EMAIL,
            "token_uri": format!("{url}/token"),
        })
        .to_string(),
    ))
}

fn config(url: &str, credentials: GcpCredentials) -> GcpKmsConfig {
    GcpKmsConfig {
        key: KEY.into(),
        endpoint: Some(url.into()),
        credentials,
        metadata_endpoint: None,
        ca_file: None,
        timeout: Duration::from_secs(5),
        retry: fast_retries(3),
    }
}

async fn provider(url: &str) -> GcpKms {
    GcpKms::with_env(
        config(url, service_account(url)),
        Env::from_vars([("X", "1")]),
    )
    .unwrap()
}

#[tokio::test]
async fn wrap_unwrap_with_aad_and_service_account() {
    let (state, url) = server().await;
    let kms = provider(&url).await;
    assert_eq!(kms.check().await.unwrap(), 1);
    kms.health().await.unwrap();
    assert_eq!(kms.current_key_id().await.unwrap(), format!("gcp:{KEY}:v1"));

    let dek = [9u8; 32];
    let wrapped = kms.wrap(&dek, b"blob-1").await.unwrap();
    assert_eq!(wrapped.key_id, format!("gcp:{KEY}:v1"));
    assert_eq!(kms.unwrap(&wrapped, b"blob-1").await.unwrap(), dek);
    let error = kms.unwrap(&wrapped, b"blob-2").await.unwrap_err();
    assert!(matches!(error, StorageError::Internal(_)), "{error}");
    assert!(error.to_string().contains("does not unwrap"), "{error}");

    let mock = state.lock().unwrap();
    // One token for every call (cached), obtained with a valid JWT.
    assert_eq!(mock.token_requests, 1);
    assert_eq!(mock.last_claims["iss"], EMAIL);
    let (_, aad, _) = mock.ciphertexts.values().next().unwrap();
    assert_eq!(B64.decode(aad).unwrap(), b"blob-1");
    assert_eq!(
        mock.calls,
        [
            "getCryptoKey",
            "getCryptoKey",
            "getCryptoKey",
            "encrypt",
            "decrypt",
            "decrypt"
        ]
    );
}

#[tokio::test]
async fn rotation_creates_a_primary_version_and_old_keys_rewrap() {
    let (state, url) = server().await;
    let kms = provider(&url).await;
    let dek = [4u8; 32];
    let old = kms.wrap(&dek, b"blob-a").await.unwrap();

    let rotated = kms.rotate().await.unwrap();
    assert_eq!(rotated, format!("gcp:{KEY}:v2"));
    assert_eq!(kms.current_key_id().await.unwrap(), rotated);
    assert!(
        state
            .lock()
            .unwrap()
            .calls
            .iter()
            .any(|c| c == "getCryptoKeyVersion"),
        "waited for the pending version"
    );

    // Old versions still decrypt; re-wrapping moves the data key to v2.
    assert_ne!(old.key_id, rotated);
    let data_key = kms.unwrap(&old, b"blob-a").await.unwrap();
    let rewrapped = kms.wrap(&data_key, b"blob-a").await.unwrap();
    assert_eq!(rewrapped.key_id, rotated);
    assert_eq!(kms.unwrap(&rewrapped, b"blob-a").await.unwrap(), dek);

    // Key ids of another provider or a malformed key are refused.
    for key_id in [
        "local:1",
        "gcp:projects/x:v1",
        "gcp:projects/a/locations/b/keyRings/c/cryptoKeys/../x:v1",
    ] {
        let foreign = WrappedKey {
            key_id: key_id.into(),
            wrapped: old.wrapped.clone(),
        };
        assert!(kms.unwrap(&foreign, b"blob-a").await.is_err(), "{key_id}");
    }
}

#[tokio::test]
async fn throttling_unavailability_and_expired_tokens_are_retried() {
    let (state, url) = server().await;
    let kms = provider(&url).await;
    let dek = [2u8; 32];
    state.lock().unwrap().throttle = 1;
    state.lock().unwrap().unavailable = 1;
    let wrapped = kms.wrap(&dek, b"b").await.unwrap();
    assert_eq!(state.lock().unwrap().calls.len(), 3);

    // A revoked token is dropped and a new one fetched.
    {
        let mut mock = state.lock().unwrap();
        let current = mock.tokens.last().unwrap().clone();
        mock.revoked.push(current);
    }
    assert_eq!(kms.unwrap(&wrapped, b"b").await.unwrap(), dek);
    assert_eq!(state.lock().unwrap().token_requests, 2);

    // Bounded: three attempts, then "unavailable".
    state.lock().unwrap().calls.clear();
    state.lock().unwrap().unavailable = 10;
    let error = kms.wrap(&dek, b"b").await.unwrap_err();
    assert!(matches!(error, StorageError::Unavailable(_)), "{error}");
    assert_eq!(state.lock().unwrap().calls.len(), 3);

    // Creating a version is not idempotent: a 503 is not retried.
    state.lock().unwrap().calls.clear();
    state.lock().unwrap().unavailable = 1;
    assert!(kms.rotate().await.is_err());
    assert_eq!(state.lock().unwrap().calls, ["createCryptoKeyVersion"]);
    assert_eq!(state.lock().unwrap().versions, 1);

    // Permission errors are final.
    state.lock().unwrap().calls.clear();
    state.lock().unwrap().deny = true;
    let error = kms.wrap(&dek, b"b").await.unwrap_err();
    assert!(error.to_string().contains("PERMISSION_DENIED"), "{error}");
    assert_eq!(state.lock().unwrap().calls.len(), 1);
    assert!(kms.health().await.is_err());
}

#[tokio::test]
async fn metadata_server_and_credential_files() {
    let (state, url) = server().await;
    // Default credentials fall back to the metadata server.
    let mut metadata = config(&url, GcpCredentials::Default);
    metadata.metadata_endpoint = Some(url.clone());
    let kms = GcpKms::with_env(metadata, Env::from_vars([("X", "1")])).unwrap();
    assert_eq!(kms.auth.kind(), "metadata");
    let dek = [5u8; 32];
    let wrapped = kms.wrap(&dek, b"m").await.unwrap();
    assert_eq!(kms.unwrap(&wrapped, b"m").await.unwrap(), dek);
    assert_eq!(state.lock().unwrap().metadata_requests, 1);

    // GCE_METADATA_HOST is honoured.
    let host = url.trim_start_matches("http://").to_owned();
    let kms = GcpKms::with_env(
        config(&url, GcpCredentials::Default),
        Env::from_vars([("GCE_METADATA_HOST", host.as_str())]),
    )
    .unwrap();
    kms.check().await.unwrap();
    assert_eq!(state.lock().unwrap().metadata_requests, 2);

    // GOOGLE_APPLICATION_CREDENTIALS and an explicit file.
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("sa.json");
    let GcpCredentials::Json(json) = service_account(&url) else {
        unreachable!()
    };
    std::fs::write(&file, json.as_bytes()).unwrap();
    let kms = GcpKms::with_env(
        config(&url, GcpCredentials::Default),
        Env::from_vars([("GOOGLE_APPLICATION_CREDENTIALS", file.to_str().unwrap())]),
    )
    .unwrap();
    assert_eq!(kms.auth.kind(), "service_account");
    kms.check().await.unwrap();
    let kms = GcpKms::with_env(
        config(&url, GcpCredentials::File(file.clone())),
        Env::from_vars([("X", "1")]),
    )
    .unwrap();
    assert_eq!(kms.auth.kind(), "service_account");

    // Unsupported or broken credentials are refused at construction.
    for bad in [
        json!({ "type": "external_account" }),
        json!({ "type": "service_account", "client_email": EMAIL, "private_key": "nope" }),
        json!({ "type": "authorized_user", "client_id": "x" }),
    ] {
        let error = GcpKms::with_env(
            config(&url, GcpCredentials::Json(Zeroizing::new(bad.to_string()))),
            Env::from_vars([("X", "1")]),
        )
        .unwrap_err();
        assert!(!error.to_string().contains("PRIVATE KEY"), "{error}");
    }
    // Debug output never shows the credentials.
    let debug = format!("{:?}", config(&url, service_account(&url)));
    assert!(!debug.contains("PRIVATE KEY"), "{debug}");
}

#[test]
fn key_names_and_ids_are_validated() {
    assert!(valid_key_name(KEY));
    assert!(valid_key_name(
        "projects/example.com:proj/locations/global/keyRings/r/cryptoKeys/k"
    ));
    for bad in [
        "projects/p/locations/l/keyRings/r",
        "projects/p/locations/l/keyRings/r/cryptoKeys/k/cryptoKeyVersions/1",
        "projects/p/locations/l/keyRings/r/cryptoKeys/k?x=1",
        "projects/../locations/l/keyRings/r/cryptoKeys/k",
        "projects/p/locations/l/keyRings//cryptoKeys/k",
    ] {
        assert!(!valid_key_name(bad), "{bad}");
    }
    assert_eq!(parse_key_id(&format!("gcp:{KEY}:v12")).unwrap(), (KEY, 12));
    assert!(
        GcpKms::with_env(
            config("http://x", GcpCredentials::Default),
            Env::from_vars([("X", "1")])
        )
        .is_ok()
    );
    let mut bad = config("http://x", GcpCredentials::Default);
    bad.key = "keyRings/r".into();
    assert!(GcpKms::with_env(bad, Env::from_vars([("X", "1")])).is_err());
}
