//! AWS KMS against an in-process emulation of the KMS JSON 1.1 API, STS,
//! the container credentials endpoint and IMDSv2. Every KMS request's
//! SigV4 signature is recomputed by the mock from what it received.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use super::*;
use crate::testing::{fast_retries, reply, serve};

const REGION: &str = "eu-test-1";
const ACCOUNT: &str = "111122223333";

fn arn(key: &str) -> String {
    format!("arn:aws:kms:{REGION}:{ACCOUNT}:key/{key}")
}

#[derive(Default)]
struct Mock {
    /// access key id → (secret, session token)
    identities: HashMap<String, (String, Option<String>)>,
    /// key ARN → enabled
    keys: HashMap<String, bool>,
    aliases: HashMap<String, String>,
    /// ciphertext → (key ARN, encryption context, plaintext base64)
    ciphertexts: HashMap<String, (String, Value, String)>,
    rotations: u32,
    /// Answer the next N KMS calls with a throttling error / a 500.
    throttle: u32,
    fail: u32,
    /// Answer KMS calls with AccessDeniedException.
    deny: bool,
    /// (target, access key id) of every KMS call that reached the handler.
    calls: Vec<(String, String)>,
    /// Lifetime of IMDS credentials, seconds.
    imds_ttl: i64,
    credential_fetches: HashMap<&'static str, u32>,
    sts_bodies: Vec<String>,
}

type Shared = Arc<Mutex<Mock>>;

fn mock() -> Shared {
    let mut m = Mock {
        imds_ttl: 3600,
        ..Default::default()
    };
    m.identities
        .insert("AKIDCONFIG".into(), ("config-secret".into(), None));
    for (id, secret, token) in [
        ("AKIDENV", "env-secret", Some("env-token")),
        ("AKIDPROFILE", "profile-secret", None),
        ("ASIAWEB", "web-secret", Some("web-token")),
        ("ASIAECS", "ecs-secret", Some("ecs-token")),
        ("ASIAIMDS", "imds-secret", Some("imds-token")),
    ] {
        m.identities
            .insert(id.into(), (secret.into(), token.map(str::to_owned)));
    }
    m.keys.insert(arn("k1"), true);
    m.keys.insert(arn("k2"), true);
    m.aliases.insert("alias/jafari".into(), arn("k1"));
    Arc::new(Mutex::new(m))
}

fn aws_error(status: u16, kind: &str, message: &str) -> Response {
    reply(
        status,
        json!({ "__type": format!("com.amazonaws.kms#{kind}"), "message": message }),
    )
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
}

/// Recompute the SigV4 signature from the received request; returns the
/// access key id.
fn verify_signature(mock: &Mock, headers: &HeaderMap, body: &[u8]) -> Result<String, String> {
    let authorization = header(headers, "authorization");
    let credential = authorization
        .strip_prefix("AWS4-HMAC-SHA256 Credential=")
        .ok_or("not a SigV4 Authorization header")?;
    let (akid, rest) = credential.split_once('/').ok_or("no credential scope")?;
    let scope = rest.split(',').next().unwrap_or_default();
    let date = &header(headers, "x-amz-date")[..8];
    if scope != format!("{date}/{REGION}/kms/aws4_request") {
        return Err(format!("wrong credential scope {scope}"));
    }
    let signed_headers = authorization
        .split("SignedHeaders=")
        .nth(1)
        .and_then(|s| s.split(',').next())
        .unwrap_or_default();
    for required in ["content-type", "host", "x-amz-date", "x-amz-target"] {
        if !signed_headers.split(';').any(|h| h == required) {
            return Err(format!("{required} is not signed"));
        }
    }
    let (secret, token) = mock.identities.get(akid).ok_or("unknown access key")?;
    if token.as_deref()
        != headers
            .get("x-amz-security-token")
            .and_then(|v| v.to_str().ok())
    {
        return Err("wrong or missing session token".into());
    }
    let time =
        chrono::NaiveDateTime::parse_from_str(header(headers, "x-amz-date"), "%Y%m%dT%H%M%SZ")
            .map_err(|e| e.to_string())?
            .and_utc();
    let identity =
        aws_credential_types::Credentials::new(akid, secret.as_str(), token.clone(), None, "mock")
            .into();
    let params = v4::SigningParams::builder()
        .identity(&identity)
        .region(REGION)
        .name("kms")
        .time(time.into())
        .settings(SigningSettings::default())
        .build()
        .unwrap()
        .into();
    let host = header(headers, "host");
    let url = format!("http://{host}/");
    let signable = SignableRequest::new(
        "POST",
        &url,
        [
            ("host", host),
            ("content-type", header(headers, "content-type")),
            ("x-amz-target", header(headers, "x-amz-target")),
        ]
        .into_iter(),
        SignableBody::Bytes(body),
    )
    .unwrap();
    let (instructions, _) = sign(signable, &params).unwrap().into_parts();
    let expected = instructions
        .headers()
        .find(|(name, _)| *name == "authorization")
        .map(|(_, v)| v.to_owned())
        .unwrap_or_default();
    if expected != authorization {
        return Err("signature mismatch".into());
    }
    Ok(akid.to_owned())
}

fn resolve(mock: &Mock, key_id: &str) -> Option<String> {
    if let Some(alias) = key_id.split(":alias/").nth(1) {
        return mock.aliases.get(&format!("alias/{alias}")).cloned();
    }
    if key_id.starts_with("alias/") {
        return mock.aliases.get(key_id).cloned();
    }
    if key_id.starts_with("arn:") {
        return mock.keys.contains_key(key_id).then(|| key_id.to_owned());
    }
    let arn = arn(key_id);
    mock.keys.contains_key(&arn).then_some(arn)
}

fn kms(mock: &mut Mock, headers: &HeaderMap, body: &[u8]) -> Response {
    if header(headers, "content-type") != "application/x-amz-json-1.1" {
        return aws_error(400, "SerializationException", "wrong content type");
    }
    let akid = match verify_signature(mock, headers, body) {
        Ok(akid) => akid,
        Err(e) => return aws_error(400, "InvalidSignatureException", &e),
    };
    let target = header(headers, "x-amz-target").to_owned();
    mock.calls.push((target.clone(), akid));
    if mock.throttle > 0 {
        mock.throttle -= 1;
        return aws_error(400, "ThrottlingException", "Rate exceeded");
    }
    if mock.fail > 0 {
        mock.fail -= 1;
        return aws_error(500, "KMSInternalException", "internal");
    }
    if mock.deny {
        return aws_error(400, "AccessDeniedException", "not allowed");
    }
    let request: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let key_param = request["KeyId"].as_str().unwrap_or_default();
    match target.as_str() {
        "TrentService.Encrypt" => {
            let Some(arn) = resolve(mock, key_param) else {
                return aws_error(400, "NotFoundException", "no such key");
            };
            if !mock.keys[&arn] {
                return aws_error(400, "DisabledException", "key is disabled");
            }
            let ciphertext = B64.encode(format!("ct-{}", mock.ciphertexts.len()));
            mock.ciphertexts.insert(
                ciphertext.clone(),
                (
                    arn.clone(),
                    request["EncryptionContext"].clone(),
                    request["Plaintext"].as_str().unwrap_or_default().to_owned(),
                ),
            );
            reply(
                200,
                json!({ "CiphertextBlob": ciphertext, "KeyId": arn, "EncryptionAlgorithm": "SYMMETRIC_DEFAULT" }),
            )
        }
        "TrentService.Decrypt" => {
            let ciphertext = request["CiphertextBlob"].as_str().unwrap_or_default();
            let Some((arn, context, plaintext)) = mock.ciphertexts.get(ciphertext).cloned() else {
                return aws_error(400, "InvalidCiphertextException", "");
            };
            if context != request["EncryptionContext"] {
                return aws_error(400, "InvalidCiphertextException", "");
            }
            if !key_param.is_empty() && resolve(mock, key_param).as_deref() != Some(arn.as_str()) {
                return aws_error(400, "IncorrectKeyException", "wrong key");
            }
            reply(200, json!({ "Plaintext": plaintext, "KeyId": arn }))
        }
        "TrentService.DescribeKey" => {
            let Some(arn) = resolve(mock, key_param) else {
                return aws_error(400, "NotFoundException", "no such key");
            };
            let enabled = mock.keys[&arn];
            reply(
                200,
                json!({ "KeyMetadata": {
                    "Arn": arn,
                    "Enabled": enabled,
                    "KeyState": if enabled { "Enabled" } else { "Disabled" },
                    "KeyUsage": "ENCRYPT_DECRYPT",
                    "KeySpec": "SYMMETRIC_DEFAULT",
                }}),
            )
        }
        "TrentService.RotateKeyOnDemand" => {
            mock.rotations += 1;
            reply(200, json!({ "KeyId": key_param }))
        }
        other => aws_error(400, "UnknownOperationException", other),
    }
}

fn temporary(id: &str, secret: &str, token: &str, ttl: i64) -> Value {
    json!({
        "Code": "Success",
        "AccessKeyId": id,
        "SecretAccessKey": secret,
        "Token": token,
        "Expiration": (chrono::Utc::now() + chrono::Duration::seconds(ttl)).to_rfc3339(),
    })
}

async fn handler(
    State(state): State<Shared>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let mut mock = state.lock().unwrap();
    let path = uri.path();
    match (method.as_str(), path) {
        ("POST", "/") => kms(&mut mock, &headers, &body),
        ("POST", "/sts/") => {
            *mock.credential_fetches.entry("sts").or_default() += 1;
            let form = String::from_utf8_lossy(&body).into_owned();
            mock.sts_bodies.push(form);
            let expiration = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
            format!(
                "<AssumeRoleWithWebIdentityResponse xmlns=\"https://sts.amazonaws.com/doc/2011-06-15/\">\
                 <AssumeRoleWithWebIdentityResult><Credentials>\
                 <AccessKeyId>ASIAWEB</AccessKeyId><SecretAccessKey>web-secret</SecretAccessKey>\
                 <SessionToken>web-token</SessionToken><Expiration>{expiration}</Expiration>\
                 </Credentials><SubjectFromWebIdentityToken>system:serviceaccount:jafari</SubjectFromWebIdentityToken>\
                 </AssumeRoleWithWebIdentityResult></AssumeRoleWithWebIdentityResponse>"
            )
            .into_response()
        }
        ("GET", "/ecs/credentials") => {
            *mock.credential_fetches.entry("ecs").or_default() += 1;
            if header(&headers, "authorization") != "pod-identity-token" {
                return reply(401, json!({}));
            }
            reply(200, temporary("ASIAECS", "ecs-secret", "ecs-token", 3600))
        }
        ("PUT", "/latest/api/token") => {
            if header(&headers, "x-aws-ec2-metadata-token-ttl-seconds").is_empty() {
                return reply(400, json!({}));
            }
            "imds-session".into_response()
        }
        ("GET", "/latest/meta-data/iam/security-credentials/") => {
            if header(&headers, "x-aws-ec2-metadata-token") != "imds-session" {
                return reply(401, json!({}));
            }
            "jafari-role\n".into_response()
        }
        ("GET", "/latest/meta-data/iam/security-credentials/jafari-role") => {
            if header(&headers, "x-aws-ec2-metadata-token") != "imds-session" {
                return reply(401, json!({}));
            }
            *mock.credential_fetches.entry("imds").or_default() += 1;
            let ttl = mock.imds_ttl;
            reply(200, temporary("ASIAIMDS", "imds-secret", "imds-token", ttl))
        }
        _ => reply(404, json!({ "message": "not found" })),
    }
}

async fn server() -> (Shared, String) {
    let state = mock();
    let router = axum::Router::new()
        .fallback(handler)
        .with_state(state.clone());
    (state, serve(router).await)
}

fn config(url: &str, credentials: AwsCredentialsConfig) -> AwsKmsConfig {
    AwsKmsConfig {
        key_id: "alias/jafari".into(),
        region: Some(REGION.into()),
        endpoint: Some(url.into()),
        credentials,
        ca_file: None,
        timeout: Duration::from_secs(5),
        retry: fast_retries(3),
    }
}

fn static_keys() -> AwsCredentialsConfig {
    AwsCredentialsConfig {
        access_key_id: Some("AKIDCONFIG".into()),
        secret_access_key: Some(Zeroizing::new("config-secret".into())),
        ..Default::default()
    }
}

/// Only what a test sets: no HOME, no AWS_* from the machine running it.
fn isolated(vars: &[(&str, &str)]) -> Env {
    let mut all = vec![("AWS_EC2_METADATA_DISABLED", "true")];
    all.extend_from_slice(vars);
    Env::from_vars(all.iter().map(|(k, v)| (*k, *v)))
}

async fn provider(url: &str) -> AwsKms {
    AwsKms::with_env(config(url, static_keys()), isolated(&[])).unwrap()
}

#[tokio::test]
async fn wrap_unwrap_with_context_and_signature() {
    let (state, url) = server().await;
    let kms = provider(&url).await;
    assert_eq!(kms.check().await.unwrap(), arn("k1"));
    kms.health().await.unwrap();
    let current = kms.current_key_id().await.unwrap();
    assert_eq!(current, format!("aws:{}", arn("k1")));

    let dek = [7u8; 32];
    let wrapped = kms.wrap(&dek, b"blob-1").await.unwrap();
    assert_eq!(wrapped.key_id, current, "the key ARN, not the alias");
    assert_eq!(kms.unwrap(&wrapped, b"blob-1").await.unwrap(), dek);

    // Encryption context binds the data key to its blob.
    let other = kms.unwrap(&wrapped, b"blob-2").await.unwrap_err();
    assert!(matches!(other, StorageError::Internal(_)), "{other}");
    assert!(other.to_string().contains("does not unwrap"), "{other}");
    {
        let mock = state.lock().unwrap();
        let (_, context, _) = mock.ciphertexts.values().next().unwrap();
        assert_eq!(context, &json!({ "jafari:blob": "blob-1" }));
        let targets: Vec<&str> = mock.calls.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(
            targets,
            [
                "TrentService.DescribeKey",
                "TrentService.DescribeKey",
                "TrentService.DescribeKey",
                "TrentService.Encrypt",
                "TrentService.Decrypt",
                "TrentService.Decrypt",
            ]
        );
        assert!(mock.calls.iter().all(|(_, akid)| akid == "AKIDCONFIG"));
    }

    // A tampered or foreign key id is refused before any call.
    let foreign = WrappedKey {
        key_id: "vault:jafari:v1".into(),
        wrapped: wrapped.wrapped.clone(),
    };
    assert!(kms.unwrap(&foreign, b"blob-1").await.is_err());
}

#[tokio::test]
async fn rotation_keeps_the_id_and_retargeting_the_alias_rewraps() {
    let (state, url) = server().await;
    let kms = provider(&url).await;
    let dek = [3u8; 32];
    let old = kms.wrap(&dek, b"blob-a").await.unwrap();

    // On-demand rotation: same key, new backing material, nothing to re-wrap.
    let rotated = kms.rotate().await.unwrap();
    assert_eq!(rotated, old.key_id);
    assert_eq!(state.lock().unwrap().rotations, 1);
    assert_eq!(kms.unwrap(&old, b"blob-a").await.unwrap(), dek);

    // Pointing the alias at another key changes the current key id; old data
    // keys still unwrap under their own key and re-wrap under the new one.
    state
        .lock()
        .unwrap()
        .aliases
        .insert("alias/jafari".into(), arn("k2"));
    let current = kms.current_key_id().await.unwrap();
    assert_eq!(current, format!("aws:{}", arn("k2")));
    assert_ne!(old.key_id, current);
    let data_key = kms.unwrap(&old, b"blob-a").await.unwrap();
    let rewrapped = kms.wrap(&data_key, b"blob-a").await.unwrap();
    assert_eq!(rewrapped.key_id, current);
    assert_eq!(kms.unwrap(&rewrapped, b"blob-a").await.unwrap(), dek);

    // A disabled key fails the health check.
    state.lock().unwrap().keys.insert(arn("k2"), false);
    let error = kms.health().await.unwrap_err();
    assert!(error.to_string().contains("not enabled"), "{error}");
}

#[tokio::test]
async fn throttling_and_server_errors_are_retried_within_bounds() {
    let (state, url) = server().await;
    let kms = provider(&url).await;
    let dek = [1u8; 32];

    state.lock().unwrap().throttle = 2;
    let wrapped = kms.wrap(&dek, b"b").await.unwrap();
    state.lock().unwrap().fail = 2;
    assert_eq!(kms.unwrap(&wrapped, b"b").await.unwrap(), dek);
    assert_eq!(state.lock().unwrap().calls.len(), 6);

    // Three attempts at most, then a retryable "unavailable" error.
    state.lock().unwrap().calls.clear();
    state.lock().unwrap().throttle = 5;
    let error = kms.wrap(&dek, b"b").await.unwrap_err();
    assert!(matches!(error, StorageError::Unavailable(_)), "{error}");
    assert!(error.to_string().contains("ThrottlingException"), "{error}");
    assert_eq!(state.lock().unwrap().calls.len(), 3);

    // Rotation is not idempotent: a 500 is not retried.
    {
        let mut mock = state.lock().unwrap();
        mock.throttle = 0;
        mock.calls.clear();
    }
    let arn = kms.check().await.unwrap();
    state.lock().unwrap().fail = 1;
    assert!(
        kms.call("RotateKeyOnDemand", &json!({ "KeyId": arn }), false)
            .await
            .is_err()
    );
    assert_eq!(state.lock().unwrap().calls.len(), 2);
    assert_eq!(state.lock().unwrap().rotations, 0);
}

#[tokio::test]
async fn client_errors_are_not_retried() {
    let (state, url) = server().await;
    let kms = provider(&url).await;
    state.lock().unwrap().deny = true;
    let error = kms.wrap(&[0u8; 32], b"b").await.unwrap_err();
    assert!(matches!(error, StorageError::Internal(_)), "{error}");
    assert!(
        error.to_string().contains("AccessDeniedException"),
        "{error}"
    );
    assert_eq!(state.lock().unwrap().calls.len(), 1);

    // An unknown key fails the startup check.
    state.lock().unwrap().deny = false;
    let mut missing = config(&url, static_keys());
    missing.key_id = "alias/missing".into();
    let kms = AwsKms::with_env(missing, isolated(&[])).unwrap();
    let error = kms.check().await.unwrap_err();
    assert!(error.to_string().contains("NotFoundException"), "{error}");
}

#[tokio::test]
async fn configuration_is_validated() {
    let mut bad = config("http://127.0.0.1:1", static_keys());
    bad.region = None;
    assert!(AwsKms::with_env(bad.clone(), isolated(&[])).is_err());
    // The region falls back to the environment.
    assert!(AwsKms::with_env(bad, isolated(&[("AWS_REGION", "eu-west-1")])).is_ok());
    let mut bad = config("ftp://example.com", static_keys());
    assert!(AwsKms::with_env(bad.clone(), isolated(&[])).is_err());
    bad.endpoint = None;
    bad.key_id = " ".into();
    assert!(AwsKms::with_env(bad, isolated(&[])).is_err());
    let half = AwsCredentialsConfig {
        access_key_id: Some("AKID".into()),
        ..Default::default()
    };
    assert!(AwsKms::with_env(config("http://127.0.0.1:1", half), isolated(&[])).is_err());
    // Debug output never shows secrets.
    let debug = format!("{:?}", config("http://x", static_keys()));
    assert!(!debug.contains("config-secret"), "{debug}");
}

async fn first_caller(url: &str, env: Env, state: &Shared) -> String {
    let kms = AwsKms::with_env(config(url, AwsCredentialsConfig::default()), env).unwrap();
    kms.check().await.unwrap();
    let calls = &state.lock().unwrap().calls;
    calls.last().unwrap().1.clone()
}

#[tokio::test]
async fn credentials_from_the_environment_and_profiles() {
    let (state, url) = server().await;
    let env = isolated(&[
        ("AWS_ACCESS_KEY_ID", "AKIDENV"),
        ("AWS_SECRET_ACCESS_KEY", "env-secret"),
        ("AWS_SESSION_TOKEN", "env-token"),
    ]);
    assert_eq!(first_caller(&url, env, &state).await, "AKIDENV");

    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("credentials");
    std::fs::write(
        &file,
        "[default]\naws_access_key_id = AKIDOTHER\naws_secret_access_key = x\n\n\
         # the profile in use\n[jafari]\naws_access_key_id = AKIDPROFILE\naws_secret_access_key = profile-secret\n",
    )
    .unwrap();
    let file = file.to_str().unwrap();
    let env = isolated(&[
        ("AWS_SHARED_CREDENTIALS_FILE", file),
        ("AWS_PROFILE", "jafari"),
    ]);
    assert_eq!(first_caller(&url, env, &state).await, "AKIDPROFILE");

    // An explicitly named profile that does not exist is an error, not a
    // silent fall-through to other sources.
    let env = isolated(&[
        ("AWS_SHARED_CREDENTIALS_FILE", file),
        ("AWS_PROFILE", "nope"),
    ]);
    let kms = AwsKms::with_env(config(&url, AwsCredentialsConfig::default()), env).unwrap();
    let error = kms.check().await.unwrap_err();
    assert!(error.to_string().contains("profile 'nope'"), "{error}");

    // Nothing configured and IMDS disabled.
    let kms =
        AwsKms::with_env(config(&url, AwsCredentialsConfig::default()), isolated(&[])).unwrap();
    let error = kms.check().await.unwrap_err();
    assert!(error.to_string().contains("no credentials"), "{error}");
}

#[tokio::test]
async fn credentials_from_web_identity() {
    let (state, url) = server().await;
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("token");
    std::fs::write(&token, "eyJ.web+identity/token=\n").unwrap();
    let env = isolated(&[
        ("AWS_WEB_IDENTITY_TOKEN_FILE", token.to_str().unwrap()),
        ("AWS_ROLE_ARN", "arn:aws:iam::111122223333:role/jafari"),
    ]);
    let credentials = AwsCredentialsConfig {
        sts_endpoint: Some(format!("{url}/sts")),
        ..Default::default()
    };
    let kms = AwsKms::with_env(config(&url, credentials), env).unwrap();
    kms.check().await.unwrap();
    kms.check().await.unwrap();
    let mock = state.lock().unwrap();
    assert_eq!(mock.calls.last().unwrap().1, "ASIAWEB");
    assert_eq!(mock.credential_fetches["sts"], 1, "cached until expiry");
    let form = &mock.sts_bodies[0];
    assert!(form.contains("Action=AssumeRoleWithWebIdentity"), "{form}");
    assert!(
        form.contains("RoleArn=arn%3Aaws%3Aiam%3A%3A111122223333%3Arole%2Fjafari"),
        "{form}"
    );
    assert!(
        form.contains("WebIdentityToken=eyJ.web%2Bidentity%2Ftoken%3D"),
        "{form}"
    );
}

#[tokio::test]
async fn credentials_from_the_container_endpoint() {
    let (state, url) = server().await;
    let full = format!("{url}/ecs/credentials");
    let env = isolated(&[
        ("AWS_CONTAINER_CREDENTIALS_FULL_URI", full.as_str()),
        ("AWS_CONTAINER_AUTHORIZATION_TOKEN", "pod-identity-token"),
    ]);
    assert_eq!(first_caller(&url, env, &state).await, "ASIAECS");

    // The token is never sent to a plain-HTTP host that is not local.
    let env = isolated(&[
        (
            "AWS_CONTAINER_CREDENTIALS_FULL_URI",
            "http://169.254.1.1/creds",
        ),
        ("AWS_CONTAINER_AUTHORIZATION_TOKEN", "pod-identity-token"),
    ]);
    let kms = AwsKms::with_env(config(&url, AwsCredentialsConfig::default()), env).unwrap();
    assert!(kms.check().await.is_err());
}

#[tokio::test]
async fn credentials_from_imds_are_refreshed_before_expiry() {
    let (state, url) = server().await;
    let credentials = AwsCredentialsConfig {
        imds_endpoint: Some(url.clone()),
        ..Default::default()
    };
    let env = Env::from_vars([("UNRELATED", "1")]);
    let kms = AwsKms::with_env(config(&url, credentials), env).unwrap();
    kms.check().await.unwrap();
    kms.check().await.unwrap();
    assert_eq!(state.lock().unwrap().calls.last().unwrap().1, "ASIAIMDS");
    assert_eq!(state.lock().unwrap().credential_fetches["imds"], 1);
    // Credentials within five minutes of expiry are fetched again.
    state.lock().unwrap().imds_ttl = 120;
    kms.credentials.invalidate();
    kms.check().await.unwrap();
    kms.check().await.unwrap();
    assert_eq!(state.lock().unwrap().credential_fetches["imds"], 3);
}

/// Runs against LocalStack (or real AWS) when `JAFARI_TEST_AWS_KMS_ENDPOINT`
/// is set: creates a key, wraps, unwraps, checks the context and rotates.
#[tokio::test]
async fn against_localstack() {
    let Ok(endpoint) = std::env::var("JAFARI_TEST_AWS_KMS_ENDPOINT") else {
        eprintln!("skipping: JAFARI_TEST_AWS_KMS_ENDPOINT not set");
        return;
    };
    let region = std::env::var("AWS_REGION").unwrap_or_else(|_| "us-east-1".into());
    let env = Env::from_vars([
        (
            "AWS_ACCESS_KEY_ID",
            std::env::var("AWS_ACCESS_KEY_ID").unwrap_or_else(|_| "test".into()),
        ),
        (
            "AWS_SECRET_ACCESS_KEY",
            std::env::var("AWS_SECRET_ACCESS_KEY").unwrap_or_else(|_| "test".into()),
        ),
        ("AWS_EC2_METADATA_DISABLED", "true".into()),
    ]);
    let mut config = AwsKmsConfig {
        key_id: "unused".into(),
        region: Some(region),
        endpoint: Some(endpoint),
        credentials: AwsCredentialsConfig::default(),
        ca_file: None,
        timeout: Duration::from_secs(10),
        retry: RetryPolicy::default(),
    };
    let admin = AwsKms::with_env(config.clone(), env.clone()).unwrap();
    let created = admin
        .call(
            "CreateKey",
            &json!({ "Description": "jafari-storage test" }),
            false,
        )
        .await
        .unwrap()
        .json("test")
        .unwrap();
    let key = created["KeyMetadata"]["Arn"].as_str().unwrap().to_owned();
    config.key_id = key.clone();
    let kms = AwsKms::with_env(config, env).unwrap();
    kms.health().await.unwrap();
    let current = kms.current_key_id().await.unwrap();
    assert_eq!(current, format!("aws:{key}"));
    let dek = [42u8; 32];
    let wrapped = kms.wrap(&dek, b"blob-1").await.unwrap();
    assert_eq!(wrapped.key_id, current);
    assert_eq!(kms.unwrap(&wrapped, b"blob-1").await.unwrap(), dek);
    assert!(kms.unwrap(&wrapped, b"blob-2").await.is_err());
    // Not every emulator implements on-demand rotation; when it does, the
    // id is unchanged and old data keys still unwrap.
    match kms.rotate().await {
        Ok(rotated) => {
            assert_eq!(rotated, current);
            assert_eq!(kms.unwrap(&wrapped, b"blob-1").await.unwrap(), dek);
        }
        Err(e) => eprintln!("on-demand rotation not available here: {e}"),
    }
}
