//! STS on the data plane: `AssumeRoleWithWebIdentity` through the official
//! AWS SDK STS client against an in-process mock OpenID Connect provider,
//! then S3, presigned URLs, POST forms and JTP with the temporary
//! credentials; expiry, revocation and the admin API.

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use aws_credential_types::Credentials;
use aws_sdk_s3::config::{BehaviorVersion, Region};
use aws_sdk_s3::presigning::PresigningConfig;
use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::routing::get;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::Utc;
use common::*;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use serde_json::{Value, json};

const AUDIENCE: &str = "jafari-sts";
const TENANT: &str = "ten_default";

// ---- Mock OpenID Connect provider ------------------------------------------

struct MockIdp {
    issuer: String,
    key: EncodingKey,
}

impl MockIdp {
    async fn start() -> Self {
        let pair = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let raw = pair.public_key_raw().to_vec();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let issuer = format!("http://{}", listener.local_addr().unwrap());
        let jwk = json!({
            "kty": "EC", "crv": "P-256", "kid": "k1", "use": "sig", "alg": "ES256",
            "x": URL_SAFE_NO_PAD.encode(&raw[1..33]),
            "y": URL_SAFE_NO_PAD.encode(&raw[33..65]),
        });
        let state = Arc::new(Mutex::new((issuer.clone(), jwk)));
        let app = Router::new()
            .route(
                "/.well-known/openid-configuration",
                get(
                    |State(idp): State<Arc<Mutex<(String, Value)>>>| async move {
                        let issuer = idp.lock().unwrap().0.clone();
                        Json(json!({
                            "issuer": issuer,
                            "authorization_endpoint": format!("{issuer}/authorize"),
                            "token_endpoint": format!("{issuer}/token"),
                            "jwks_uri": format!("{issuer}/jwks"),
                        }))
                    },
                ),
            )
            .route(
                "/jwks",
                get(
                    |State(idp): State<Arc<Mutex<(String, Value)>>>| async move {
                        Json(json!({ "keys": [idp.lock().unwrap().1.clone()] }))
                    },
                ),
            )
            .with_state(state);
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            issuer,
            key: EncodingKey::from_ec_der(&pair.serialize_der()),
        }
    }

    /// A web identity token for `sub` in `groups`, valid for `ttl` seconds
    /// (negative: already expired).
    fn token(&self, sub: &str, groups: &[&str], audience: &str, ttl: i64) -> String {
        let now = Utc::now().timestamp();
        let mut header = Header::new(Algorithm::ES256);
        header.kid = Some("k1".into());
        let claims = json!({
            "iss": self.issuer,
            "sub": sub,
            "aud": audience,
            "iat": now - 10,
            "exp": now + ttl,
            "groups": groups,
        });
        encode(&header, &claims, &self.key).unwrap()
    }
}

// ---- Helpers -----------------------------------------------------------------

fn sts_client(endpoint: &str) -> aws_sdk_sts::Client {
    let config = aws_sdk_sts::Config::builder()
        .behavior_version(BehaviorVersion::latest())
        .region(Region::new(REGION))
        .endpoint_url(endpoint)
        .build();
    aws_sdk_sts::Client::from_conf(config)
}

fn session_client(endpoint: &str, creds: &aws_sdk_sts::types::Credentials) -> aws_sdk_s3::Client {
    with_session(
        endpoint,
        creds.access_key_id(),
        creds.secret_access_key(),
        Some(creds.session_token()),
    )
}

fn with_session(
    endpoint: &str,
    access_key: &str,
    secret: &str,
    token: Option<&str>,
) -> aws_sdk_s3::Client {
    let config = aws_sdk_s3::Config::builder()
        .behavior_version(BehaviorVersion::latest())
        .region(Region::new(REGION))
        .endpoint_url(endpoint)
        .credentials_provider(Credentials::new(
            access_key,
            secret,
            token.map(str::to_owned),
            None,
            "sts",
        ))
        .force_path_style(true)
        .build();
    aws_sdk_s3::Client::from_conf(config)
}

fn role_arn(role: &str) -> String {
    format!("arn:jafari:iam::{TENANT}:role/{role}")
}

async fn assume(
    sts: &aws_sdk_sts::Client,
    token: &str,
    role: &str,
    duration: Option<i32>,
) -> Result<
    aws_sdk_sts::operation::assume_role_with_web_identity::AssumeRoleWithWebIdentityOutput,
    String,
> {
    sts.assume_role_with_web_identity()
        .role_arn(role)
        .role_session_name("ci-run")
        .web_identity_token(token)
        .set_duration_seconds(duration)
        .send()
        .await
        .map_err(|e| code_of(&e))
}

async fn put(client: &aws_sdk_s3::Client, bucket: &str, key: &str) -> Result<(), String> {
    client
        .put_object()
        .bucket(bucket)
        .key(key)
        .body(b"hello".to_vec().into())
        .send()
        .await
        .map(|_| ())
        .map_err(|e| code_of(&e))
}

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

async fn admin(
    node: &TestNode,
    method: reqwest::Method,
    path: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let mut request = http()
        .request(method, format!("{}{path}", node.admin))
        .bearer_auth(ADMIN_TOKEN);
    if let Some(body) = body {
        request = with_json(request, body);
    }
    let response = request.send().await.unwrap();
    let status = response.status().as_u16();
    let text = response.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

/// A SigV4-signed request with a session token (as SDKs sign JTP calls).
async fn signed_with_token(
    method: &str,
    url: &str,
    access_key: &str,
    secret: &str,
    token: &str,
) -> reqwest::Response {
    use aws_sigv4::http_request::{
        PayloadChecksumKind, PercentEncodingMode, SignableBody, SignableRequest, SigningSettings,
        UriPathNormalizationMode, sign,
    };
    use aws_sigv4::sign::v4;

    let identity =
        Credentials::new(access_key, secret, Some(token.to_owned()), None, "test").into();
    let mut settings = SigningSettings::default();
    settings.payload_checksum_kind = PayloadChecksumKind::XAmzSha256;
    settings.percent_encoding_mode = PercentEncodingMode::Single;
    settings.uri_path_normalization_mode = UriPathNormalizationMode::Disabled;
    let params = v4::SigningParams::builder()
        .identity(&identity)
        .region(REGION)
        .name("s3")
        .time(std::time::SystemTime::now())
        .settings(settings)
        .build()
        .unwrap()
        .into();
    let host = url.split("://").nth(1).unwrap().split('/').next().unwrap();
    let signable = SignableRequest::new(
        method,
        url,
        [("host", host)].into_iter(),
        SignableBody::Bytes(&[]),
    )
    .unwrap();
    let (instructions, _) = sign(signable, &params).unwrap().into_parts();
    let mut request = http::Request::builder()
        .method(method)
        .uri(url)
        .body(())
        .unwrap();
    instructions.apply_to_request_http1x(&mut request);
    let mut builder = reqwest::Client::new().request(method.parse().unwrap(), url);
    for (name, value) in request.headers() {
        if name != "host" {
            builder = builder.header(name.as_str(), value.to_str().unwrap());
        }
    }
    builder.send().await.unwrap()
}

async fn start_node(idp: &MockIdp, tweak: impl FnOnce(&mut storage_server::Config)) -> TestNode {
    let issuer = idp.issuer.clone();
    TestNode::start_with(tempfile::tempdir().unwrap(), |config| {
        let sts = &mut config.sts;
        sts.enabled = true;
        sts.issuer = issuer;
        sts.audiences = vec![AUDIENCE.into()];
        sts.group_roles = [("uploaders".to_owned(), vec!["media-uploader".to_owned()])].into();
        sts.subject_roles = [("auditor-1".to_owned(), vec!["read-only".to_owned()])].into();
        sts.jwks_min_refresh_secs = 0;
        sts.min_duration_secs = 1;
        sts.requests_per_second = 0;
        tweak(config);
    })
    .await
}

async fn create_uploader_role(node: &TestNode) {
    let (status, body) = admin(
        node,
        reqwest::Method::POST,
        "/admin/v1/roles",
        Some(json!({
            "name": "media-uploader",
            "permissions": [
                { "action": "s3:PutObject", "bucket": "media", "prefix": "up/" },
                { "action": "s3:GetObject", "bucket": "media", "prefix": "up/" },
            ],
        })),
    )
    .await;
    assert_eq!(status, 201, "{body}");
}

// ---- Tests -------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn web_identities_assume_roles_and_use_s3() {
    use reqwest::Method as M;
    let idp = MockIdp::start().await;
    let node = start_node(&idp, |_| {}).await;
    node.bucket("media").await;
    node.bucket("other").await;
    create_uploader_role(&node).await;
    let sts = sts_client(&node.endpoint);

    // The official SDK assumes the role (unsigned request, AWS XML answer).
    let token = idp.token("user-1", &["uploaders", "staff"], AUDIENCE, 300);
    let out = assume(&sts, &token, &role_arn("media-uploader"), Some(900))
        .await
        .unwrap();
    assert_eq!(out.subject_from_web_identity_token(), Some("user-1"));
    assert_eq!(out.audience(), Some(AUDIENCE));
    assert_eq!(out.provider(), Some(idp.issuer.as_str()));
    let user = out.assumed_role_user().unwrap();
    assert_eq!(
        user.arn(),
        format!("arn:jafari:sts::{TENANT}:assumed-role/media-uploader/ci-run")
    );
    assert_eq!(user.assumed_role_id(), "media-uploader:ci-run");
    let creds = out.credentials().unwrap().clone();
    assert!(creds.access_key_id().starts_with("JT"));
    assert_eq!(creds.access_key_id().len(), 20);
    let expires = creds.expiration().secs();
    let expected = Utc::now().timestamp() + 900;
    assert!(
        (expected - 5..=expected).contains(&expires),
        "{expires} vs {expected}"
    );

    // The temporary credentials act with the role: uploads under up/ only.
    let s3 = session_client(&node.endpoint, &creds);
    put(&s3, "media", "up/a.txt").await.unwrap();
    let body = s3
        .get_object()
        .bucket("media")
        .key("up/a.txt")
        .send()
        .await
        .unwrap()
        .body
        .collect()
        .await
        .unwrap()
        .into_bytes();
    assert_eq!(&body[..], b"hello");
    assert_eq!(
        put(&s3, "media", "other.txt").await,
        Err("AccessDenied".into())
    );
    assert_eq!(
        put(&s3, "other", "up/a.txt").await,
        Err("AccessDenied".into())
    );
    assert_eq!(
        s3.list_buckets()
            .send()
            .await
            .map_err(|e| code_of(&e))
            .err(),
        Some("AccessDenied".into())
    );

    // The session token is required, and must be the right one.
    let no_token = with_session(
        &node.endpoint,
        creds.access_key_id(),
        creds.secret_access_key(),
        None,
    );
    assert_eq!(
        put(&no_token, "media", "up/b.txt").await,
        Err("InvalidAccessKeyId".into())
    );
    let wrong_token = with_session(
        &node.endpoint,
        creds.access_key_id(),
        creds.secret_access_key(),
        Some("not-the-token"),
    );
    assert_eq!(
        put(&wrong_token, "media", "up/b.txt").await,
        Err("InvalidToken".into())
    );
    // Long-term keys do not take a session token.
    let root_with_token = with_session(&node.endpoint, ACCESS_KEY, SECRET_KEY, Some("x"));
    assert_eq!(
        put(&root_with_token, "media", "x.txt").await,
        Err("InvalidToken".into())
    );

    // Presigned URL with X-Amz-Security-Token.
    let presigned = s3
        .get_object()
        .bucket("media")
        .key("up/a.txt")
        .presigned(PresigningConfig::expires_in(Duration::from_secs(300)).unwrap())
        .await
        .unwrap();
    assert!(presigned.uri().contains("X-Amz-Security-Token="));
    let response = http().get(presigned.uri()).send().await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(&response.bytes().await.unwrap()[..], b"hello");

    // POST form upload signed with the temporary credentials.
    let form = post_form_fields(&creds, "media", "up/form.txt");
    let response = http()
        .post(format!("{}/media", node.endpoint))
        .header(
            "content-type",
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .body(form_body(&form, b"from a form"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 204, "{}", response.text().await.unwrap());

    // JTP authenticates temporary credentials like S3.
    let url = format!("{}/jtp/v1/health/media/up/a.txt", node.endpoint);
    let response = signed_with_token(
        "GET",
        &url,
        creds.access_key_id(),
        creds.secret_access_key(),
        creds.session_token(),
    )
    .await;
    assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());
    let url = format!("{}/jtp/v1/health/other/x", node.endpoint);
    let response = signed_with_token(
        "GET",
        &url,
        creds.access_key_id(),
        creds.secret_access_key(),
        creds.session_token(),
    )
    .await;
    assert_eq!(response.status(), 403);

    // A bucket policy can name the role: every session of it may upload.
    node.client
        .put_bucket_policy()
        .bucket("other")
        .policy(
            json!({
                "Version": "2012-10-17",
                "Statement": [{
                    "Effect": "Allow",
                    "Principal": { "AWS": role_arn("media-uploader") },
                    "Action": "s3:PutObject",
                    "Resource": "arn:aws:s3:::other/*",
                }],
            })
            .to_string(),
        )
        .send()
        .await
        .unwrap();
    put(&s3, "other", "shared.txt").await.unwrap();

    // A subject mapping: read-only, so listing works and uploads do not.
    let token = idp.token("auditor-1", &[], AUDIENCE, 300);
    let out = assume(&sts, &token, "read-only", None).await.unwrap();
    let reader = session_client(&node.endpoint, out.credentials().unwrap());
    let listed = reader
        .list_objects_v2()
        .bucket("media")
        .send()
        .await
        .unwrap();
    assert!(
        listed
            .contents()
            .iter()
            .any(|o| o.key() == Some("up/a.txt"))
    );
    assert_eq!(
        put(&reader, "media", "up/x.txt").await,
        Err("AccessDenied".into())
    );
    let default_expiry = out.credentials().unwrap().expiration().secs();
    assert!((default_expiry - Utc::now().timestamp() - 3600).abs() <= 5);

    // Refusals, in the AWS STS error vocabulary.
    let token = idp.token("user-1", &["uploaders"], AUDIENCE, 300);
    assert_eq!(
        assume(&sts, &token, &role_arn("read-write"), None).await,
        Err("AccessDenied".into()),
        "a role the identity is not mapped to"
    );
    assert_eq!(
        assume(&sts, &token, &role_arn("no-such-role"), None).await,
        Err("AccessDenied".into())
    );
    assert_eq!(
        assume(
            &sts,
            &token,
            "arn:jafari:iam::ten_other:role/media-uploader",
            None
        )
        .await,
        Err("AccessDenied".into())
    );
    assert_eq!(
        assume(&sts, &token, "arn:jafari:s3:::bucket", None).await,
        Err("ValidationError".into())
    );
    assert_eq!(
        assume(&sts, &token, &role_arn("media-uploader"), Some(50_000)).await,
        Err("ValidationError".into())
    );
    let other_audience = idp.token("user-1", &["uploaders"], "someone-else", 300);
    assert_eq!(
        assume(&sts, &other_audience, &role_arn("media-uploader"), None).await,
        Err("InvalidIdentityToken".into())
    );
    let expired = idp.token("user-1", &["uploaders"], AUDIENCE, -600);
    assert_eq!(
        assume(&sts, &expired, &role_arn("media-uploader"), None).await,
        Err("ExpiredTokenException".into())
    );
    assert_eq!(
        assume(&sts, "not.a.jwt", &role_arn("media-uploader"), None).await,
        Err("InvalidIdentityToken".into())
    );
    let with_policy = sts
        .assume_role_with_web_identity()
        .role_arn(role_arn("media-uploader"))
        .role_session_name("ci-run")
        .web_identity_token(&token)
        .policy(r#"{"Version":"2012-10-17","Statement":[]}"#)
        .send()
        .await
        .map_err(|e| code_of(&e));
    assert_eq!(
        with_policy.err(),
        Some("ValidationError".into()),
        "session policies are refused, never ignored"
    );

    // The query form (GET) works too; other actions do not.
    let query = format!(
        "{}/?Action=AssumeRoleWithWebIdentity&Version=2011-06-15&RoleArn=media-uploader\
         &RoleSessionName=by-get&WebIdentityToken={token}",
        node.endpoint
    );
    let response = http().get(&query).send().await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert!(response.text().await.unwrap().contains("<AccessKeyId>JT"));
    let response = http()
        .post(format!("{}/", node.endpoint))
        .header("content-type", "application/x-www-form-urlencoded")
        .body("Action=AssumeRole&Version=2011-06-15")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 400);
    let text = response.text().await.unwrap();
    assert!(text.contains("<ErrorResponse") && text.contains("<Code>InvalidAction</Code>"));
    // Bodies are size-capped.
    let response = http()
        .post(format!("{}/", node.endpoint))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(vec![b'a'; 40 * 1024])
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 400);
    // ListBuckets (GET / without Action) is still S3.
    assert!(node.client.list_buckets().send().await.is_ok());

    // Admin API: list, revoke one, revoke a subject.
    let (status, page) = admin(&node, M::GET, "/admin/v1/sts/sessions?active=true", None).await;
    assert_eq!(status, 200);
    let sessions = page["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 3, "{page}");
    let first = &sessions[0];
    assert_eq!(first["accessKeyId"], creds.access_key_id());
    assert_eq!(first["role"], "media-uploader");
    assert_eq!(first["subject"], "user-1");
    assert_eq!(first["groups"], json!(["uploaders", "staff"]));
    assert_eq!(first["active"], true);
    assert!(first.get("secretAccessKey").is_none() && first.get("tokenHash").is_none());
    let (_, page) = admin(
        &node,
        M::GET,
        "/admin/v1/sts/sessions?subject=auditor-1",
        None,
    )
    .await;
    assert_eq!(page["sessions"].as_array().unwrap().len(), 1);

    let path = format!("/admin/v1/sts/sessions/{}", creds.access_key_id());
    assert_eq!(admin(&node, M::DELETE, &path, None).await.0, 204);
    assert_eq!(
        put(&s3, "media", "up/after-revoke.txt").await,
        Err("InvalidAccessKeyId".into())
    );
    assert_eq!(
        admin(&node, M::DELETE, &path, None).await.0,
        204,
        "idempotent"
    );
    assert_eq!(
        admin(
            &node,
            M::DELETE,
            "/admin/v1/sts/sessions/JTNOSUCHSESSION00000",
            None
        )
        .await
        .0,
        404
    );
    let (status, body) = admin(
        &node,
        M::POST,
        "/admin/v1/sts/sessions/revoke",
        Some(json!({ "subject": "auditor-1" })),
    )
    .await;
    assert_eq!((status, body["revoked"].as_u64()), (200, Some(1)));
    assert_eq!(
        reader
            .list_objects_v2()
            .bucket("media")
            .send()
            .await
            .map_err(|e| code_of(&e))
            .err(),
        Some("InvalidAccessKeyId".into())
    );
    let (_, page) = admin(&node, M::GET, "/admin/v1/sts/sessions?active=true", None).await;
    assert_eq!(page["sessions"].as_array().unwrap().len(), 1, "{page}");

    // Everything is audited.
    let (_, audit) = admin(&node, M::GET, "/admin/v1/audit?limit=500", None).await;
    let events = audit["events"].as_array().unwrap();
    let created = events
        .iter()
        .find(|e| e["action"] == "sts.session.create")
        .expect("issues are audited");
    assert_eq!(created["actor"]["kind"], "oidc-user");
    assert_eq!(created["actor"]["id"], "user-1");
    for (action, outcome) in [
        ("sts.session.revoke", "success"),
        ("sts.auth", "failure"),
        ("sts.access", "denied"),
    ] {
        assert!(
            events
                .iter()
                .any(|e| e["action"] == action && e["outcome"] == outcome),
            "{action} is audited"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn short_sessions_expire() {
    let idp = MockIdp::start().await;
    let node = start_node(&idp, |config| {
        config.sts.max_sessions_per_subject = 2;
    })
    .await;
    node.bucket("media").await;
    create_uploader_role(&node).await;
    let sts = sts_client(&node.endpoint);
    let token = idp.token("user-2", &["uploaders"], AUDIENCE, 300);

    let out = assume(&sts, &token, &role_arn("media-uploader"), Some(2))
        .await
        .unwrap();
    let s3 = session_client(&node.endpoint, out.credentials().unwrap());
    put(&s3, "media", "up/early.txt").await.unwrap();
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(
        put(&s3, "media", "up/late.txt").await,
        Err("ExpiredToken".into())
    );

    // At most two active sessions per subject (the expired one is free).
    assume(&sts, &token, &role_arn("media-uploader"), None)
        .await
        .unwrap();
    assume(&sts, &token, &role_arn("media-uploader"), None)
        .await
        .unwrap();
    assert_eq!(
        assume(&sts, &token, &role_arn("media-uploader"), None).await,
        Err("AccessDenied".into())
    );

    // Maintenance removes expired sessions.
    let removed =
        storage_server::maintenance::sts_sweep(node.runtime().metadata.as_ref(), Utc::now())
            .await
            .unwrap();
    assert_eq!(removed, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sts_requests_are_rate_limited_per_address() {
    let idp = MockIdp::start().await;
    let node = start_node(&idp, |config| {
        config.sts.requests_per_second = 1;
        config.sts.burst = 2;
    })
    .await;
    let mut statuses = Vec::new();
    for _ in 0..4 {
        let response = http()
            .post(format!("{}/", node.endpoint))
            .header("content-type", "application/x-www-form-urlencoded")
            .body("Action=AssumeRoleWithWebIdentity&Version=2011-06-15")
            .send()
            .await
            .unwrap();
        let retry_after = response.headers().get("retry-after").is_some();
        let text = response.text().await.unwrap();
        statuses.push((text.contains("<Code>Throttling</Code>"), retry_after));
    }
    assert_eq!(statuses[..2], [(false, false), (false, false)]);
    assert_eq!(statuses[3], (true, true));
}

// ---- POST forms ----------------------------------------------------------------

const BOUNDARY: &str = "----JafariStsBoundary";

fn post_form_fields(
    creds: &aws_sdk_sts::types::Credentials,
    bucket: &str,
    key: &str,
) -> Vec<(String, String)> {
    use storage_auth::sigv4::{CredentialScope, sign_post_policy};
    let now = Utc::now();
    let date = now.format("%Y%m%d").to_string();
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let credential = format!("{}/{date}/{REGION}/s3/aws4_request", creds.access_key_id());
    let policy = json!({
        "expiration": (now + chrono::Duration::minutes(5))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "conditions": [
            { "bucket": bucket },
            { "key": key },
            { "x-amz-security-token": creds.session_token() },
            { "x-amz-credential": credential },
            { "x-amz-algorithm": "AWS4-HMAC-SHA256" },
            { "x-amz-date": amz_date },
        ],
    });
    let policy = base64::engine::general_purpose::STANDARD.encode(policy.to_string());
    let scope = CredentialScope {
        date,
        region: REGION.into(),
        service: "s3".into(),
    };
    let signature = sign_post_policy(creds.secret_access_key(), &scope, &policy);
    vec![
        ("key".into(), key.into()),
        ("x-amz-security-token".into(), creds.session_token().into()),
        ("x-amz-credential".into(), credential),
        ("x-amz-algorithm".into(), "AWS4-HMAC-SHA256".into()),
        ("x-amz-date".into(), amz_date),
        ("policy".into(), policy),
        ("x-amz-signature".into(), signature),
    ]
}

fn form_body(fields: &[(String, String)], content: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    for (name, value) in fields {
        body.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(
        format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"f.txt\"\r\n\
             Content-Type: text/plain\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(content);
    body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
    body
}
