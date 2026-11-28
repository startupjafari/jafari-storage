//! RBAC through the admin API (roles, bindings, access keys on the data
//! plane) and OpenID Connect sign-in to the admin plane against an
//! in-process mock provider.

mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::routing::{get, post};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use common::*;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use serde_json::{Value, json};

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
    token: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let mut request = http()
        .request(method, format!("{}{path}", node.admin))
        .bearer_auth(token);
    if let Some(body) = body {
        request = with_json(request, body);
    }
    let response = request.send().await.unwrap();
    let status = response.status().as_u16();
    let text = response.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

async fn put(client: &aws_sdk_s3::Client, key: &str) -> Result<(), String> {
    client
        .put_object()
        .bucket("media")
        .key(key)
        .body(b"x".to_vec().into())
        .send()
        .await
        .map(|_| ())
        .map_err(|e| code_of(&e))
}

async fn audit_actions(node: &TestNode) -> Vec<Value> {
    admin(
        node,
        reqwest::Method::GET,
        "/admin/v1/audit?limit=200",
        ADMIN_TOKEN,
        None,
    )
    .await
    .1["events"]
        .as_array()
        .unwrap()
        .clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn roles_and_bindings_extend_access_keys() {
    use reqwest::Method as M;
    let node = TestNode::start().await;
    node.bucket("media").await;

    // Built-in roles are listed with cursors and cannot be changed.
    let (status, page) = admin(&node, M::GET, "/admin/v1/roles?limit=3", ADMIN_TOKEN, None).await;
    assert_eq!(status, 200);
    assert_eq!(page["roles"].as_array().unwrap().len(), 3);
    assert_eq!(page["next"], "operator");
    let (_, rest) = admin(
        &node,
        M::GET,
        "/admin/v1/roles?after=operator",
        ADMIN_TOKEN,
        None,
    )
    .await;
    let names: Vec<&str> = rest["roles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["owner", "read-only", "read-write", "viewer"]);
    let (status, body) = admin(
        &node,
        M::PUT,
        "/admin/v1/roles/admin",
        ADMIN_TOKEN,
        Some(json!({ "permissions": [] })),
    )
    .await;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (409, Some("BuiltinRole"))
    );
    let (_, vocabulary) = admin(&node, M::GET, "/admin/v1/rbac/actions", ADMIN_TOKEN, None).await;
    assert!(
        vocabulary["actions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["name"] == "admin:ManageRoles" && a["scopable"] == false)
    );

    // A custom role: uploads under one prefix of one bucket.
    let uploader = json!({
        "name": "uploader",
        "description": "uploads to media/up/",
        "permissions": [{ "action": "s3:PutObject", "bucket": "media", "prefix": "up/" }],
    });
    let (status, role) = admin(
        &node,
        M::POST,
        "/admin/v1/roles",
        ADMIN_TOKEN,
        Some(uploader.clone()),
    )
    .await;
    assert_eq!(status, 201, "{role}");
    assert_eq!(role["permissions"][0]["prefix"], "up/");
    assert_eq!(role["builtin"], false);
    let (status, body) = admin(
        &node,
        M::POST,
        "/admin/v1/roles",
        ADMIN_TOKEN,
        Some(uploader),
    )
    .await;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (409, Some("RoleAlreadyExists"))
    );
    let (status, _) = admin(
        &node,
        M::POST,
        "/admin/v1/roles",
        ADMIN_TOKEN,
        Some(json!({ "name": "bad", "permissions": [{ "action": "admin:Read", "bucket": "media" }] })),
    )
    .await;
    assert_eq!(status, 400, "admin actions cannot be scoped");

    // A read-only key cannot upload…
    let (_, key) = admin(
        &node,
        M::POST,
        "/admin/v1/access-keys",
        ADMIN_TOKEN,
        Some(json!({ "role": "read-only" })),
    )
    .await;
    let key_id = key["accessKeyId"].as_str().unwrap().to_owned();
    let client = client_for(
        &node.endpoint,
        &key_id,
        key["secretAccessKey"].as_str().unwrap(),
    );
    assert_eq!(put(&client, "up/a.txt").await, Err("AccessDenied".into()));

    // …until the uploader role is bound to it (effective at once).
    let (status, binding) = admin(
        &node,
        M::POST,
        "/admin/v1/bindings",
        ADMIN_TOKEN,
        Some(json!({ "role": "uploader", "principalKind": "access-key", "principalId": key_id })),
    )
    .await;
    assert_eq!(status, 201, "{binding}");
    assert_eq!(binding["createdBy"], "admin-token");
    put(&client, "up/a.txt").await.unwrap();
    assert_eq!(put(&client, "other.txt").await, Err("AccessDenied".into()));
    client
        .get_object()
        .bucket("media")
        .key("up/a.txt")
        .send()
        .await
        .expect("the key's own role still applies");

    let (status, body) = admin(
        &node,
        M::POST,
        "/admin/v1/bindings",
        ADMIN_TOKEN,
        Some(json!({ "role": "uploader", "principalKind": "access-key", "principalId": "JSNOSUCHKEY000000000" })),
    )
    .await;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (404, Some("NoSuchKey"))
    );
    let (status, _) = admin(
        &node,
        M::POST,
        "/admin/v1/bindings",
        ADMIN_TOKEN,
        Some(json!({ "role": "uploader", "principalKind": "access-key", "principalId": key_id })),
    )
    .await;
    assert_eq!(status, 409);
    let (status, body) = admin(
        &node,
        M::DELETE,
        "/admin/v1/roles/uploader",
        ADMIN_TOKEN,
        None,
    )
    .await;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (409, Some("RoleInUse"))
    );
    let (_, listed) = admin(
        &node,
        M::GET,
        "/admin/v1/bindings?role=uploader",
        ADMIN_TOKEN,
        None,
    )
    .await;
    assert_eq!(listed["bindings"].as_array().unwrap().len(), 1);

    // Unbinding takes the permission away again.
    let id = binding["id"].as_i64().unwrap();
    let (status, _) = admin(
        &node,
        M::DELETE,
        &format!("/admin/v1/bindings/{id}"),
        ADMIN_TOKEN,
        None,
    )
    .await;
    assert_eq!(status, 204);
    assert_eq!(put(&client, "up/b.txt").await, Err("AccessDenied".into()));
    let (status, _) = admin(
        &node,
        M::DELETE,
        "/admin/v1/roles/uploader",
        ADMIN_TOKEN,
        None,
    )
    .await;
    assert_eq!(status, 204);

    let events = audit_actions(&node).await;
    for action in [
        "rbac.role.create",
        "rbac.binding.create",
        "rbac.binding.delete",
        "rbac.role.delete",
    ] {
        assert!(
            events
                .iter()
                .any(|e| e["action"] == action && e["actor"]["kind"] == "admin-token"),
            "{action} is audited"
        );
    }
}

// ---- OpenID Connect -------------------------------------------------------

const CLIENT_ID: &str = "jafari-admin";

#[derive(Default)]
struct Idp {
    issuer: String,
    jwk: Value,
    codes: HashMap<String, String>,
}

type SharedIdp = Arc<Mutex<Idp>>;

struct MockIdp {
    state: SharedIdp,
    issuer: String,
    key: EncodingKey,
}

impl MockIdp {
    async fn start() -> Self {
        let pair = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let raw = pair.public_key_raw().to_vec();
        let state: SharedIdp = Arc::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let issuer = format!("http://{}", listener.local_addr().unwrap());
        {
            let mut idp = state.lock().unwrap();
            idp.issuer = issuer.clone();
            idp.jwk = json!({
                "kty": "EC", "crv": "P-256", "kid": "k1", "use": "sig", "alg": "ES256",
                "x": URL_SAFE_NO_PAD.encode(&raw[1..33]),
                "y": URL_SAFE_NO_PAD.encode(&raw[33..65]),
            });
        }
        let app = Router::new()
            .route(
                "/.well-known/openid-configuration",
                get(|State(idp): State<SharedIdp>| async move {
                    let issuer = idp.lock().unwrap().issuer.clone();
                    Json(json!({
                        "issuer": issuer,
                        "authorization_endpoint": format!("{issuer}/authorize"),
                        "token_endpoint": format!("{issuer}/token"),
                        "jwks_uri": format!("{issuer}/jwks"),
                    }))
                }),
            )
            .route(
                "/jwks",
                get(|State(idp): State<SharedIdp>| async move {
                    Json(json!({ "keys": [idp.lock().unwrap().jwk.clone()] }))
                }),
            )
            .route(
                "/token",
                post(|State(idp): State<SharedIdp>, body: String| async move {
                    let code = body
                        .split('&')
                        .find_map(|p| p.strip_prefix("code="))
                        .unwrap_or_default()
                        .to_owned();
                    let token = idp.lock().unwrap().codes.remove(&code);
                    match token {
                        Some(token) => Json(json!({ "id_token": token, "token_type": "Bearer" })),
                        None => Json(json!({ "error": "invalid_grant" })),
                    }
                }),
            )
            .with_state(state.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            state,
            issuer,
            key: EncodingKey::from_ec_der(&pair.serialize_der()),
        }
    }

    fn id_token(&self, nonce: &str, sub: &str, groups: &[&str], issuer: Option<&str>) -> String {
        let now = chrono::Utc::now().timestamp();
        let mut header = Header::new(Algorithm::ES256);
        header.kid = Some("k1".into());
        let claims = json!({
            "iss": issuer.unwrap_or(&self.issuer),
            "sub": sub,
            "aud": CLIENT_ID,
            "iat": now,
            "exp": now + 300,
            "nonce": nonce,
            "preferred_username": "alice",
            "groups": groups,
        });
        encode(&header, &claims, &self.key).unwrap()
    }
}

fn query_param(url: &str, name: &str) -> Option<String> {
    let query = url.split_once('?')?.1;
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == name).then(|| v.to_owned())
    })
}

/// Run the browser part of a sign-in: login, the provider's answer with an
/// ID token, the callback. Returns where the callback redirects to.
async fn sign_in(
    node: &TestNode,
    idp: &MockIdp,
    sub: &str,
    groups: &[&str],
    issuer: Option<&str>,
) -> String {
    let login = http()
        .get(format!("{}/admin/v1/auth/oidc/login", node.admin))
        .send()
        .await
        .unwrap();
    assert_eq!(login.status(), 302);
    let location = login.headers()["location"].to_str().unwrap().to_owned();
    assert!(location.starts_with(&format!("{}/authorize?", idp.issuer)));
    assert_eq!(
        query_param(&location, "code_challenge_method").as_deref(),
        Some("S256")
    );
    let cookie = login.headers()["set-cookie"].to_str().unwrap().to_owned();
    assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Lax"));
    let cookie = cookie.split(';').next().unwrap().to_owned();
    let state = query_param(&location, "state").unwrap();
    let nonce = query_param(&location, "nonce").unwrap();
    let code = format!("code-{state}");
    idp.state
        .lock()
        .unwrap()
        .codes
        .insert(code.clone(), idp.id_token(&nonce, sub, groups, issuer));
    let callback = http()
        .get(format!(
            "{}/admin/v1/auth/oidc/callback?code={code}&state={state}",
            node.admin
        ))
        .header("cookie", cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(callback.status(), 302);
    callback.headers()["location"].to_str().unwrap().to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn oidc_sign_in_maps_groups_to_roles() {
    use reqwest::Method as M;
    let idp = MockIdp::start().await;
    let issuer = idp.issuer.clone();
    let dir = tempfile::tempdir().unwrap();
    let node = TestNode::start_with(dir, |config| {
        let oidc = &mut config.admin.oidc;
        oidc.enabled = true;
        oidc.display_name = "Mock IdP".into();
        oidc.issuer = issuer;
        oidc.client_id = CLIENT_ID.into();
        oidc.redirect_url = "http://127.0.0.1:9001/admin/v1/auth/oidc/callback".into();
        oidc.group_roles = [("storage-viewers".to_owned(), vec!["viewer".to_owned()])].into();
        oidc.jwks_min_refresh_secs = 0;
    })
    .await;

    let config = json_of(
        http()
            .get(format!("{}/admin/v1/auth/config", node.admin))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(config["tokenLogin"], true);
    assert_eq!(config["oidc"]["displayName"], "Mock IdP");

    // Group → role mapping from the configuration: a viewer.
    let location = sign_in(&node, &idp, "user-123", &["storage-viewers", "staff"], None).await;
    let code = location
        .strip_prefix("/console/?login=")
        .unwrap_or_else(|| panic!("unexpected redirect {location}"))
        .to_owned();
    let session_url = format!("{}/admin/v1/auth/session", node.admin);
    let exchange = |code: String| {
        let url = session_url.clone();
        async move {
            let response = with_json(http().post(url), json!({ "code": code }))
                .send()
                .await
                .unwrap();
            (response.status().as_u16(), json_of(response).await)
        }
    };
    let (status, session) = exchange(code.clone()).await;
    assert_eq!(status, 200, "{session}");
    assert_eq!(session["identity"]["roles"], json!(["viewer"]));
    let token = session["token"].as_str().unwrap().to_owned();
    let (status, body) = exchange(code).await;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (400, Some("InvalidLoginCode"))
    );

    let (status, me) = admin(&node, M::GET, "/admin/v1/auth/whoami", &token, None).await;
    assert_eq!(status, 200);
    assert_eq!(me["kind"], "oidc");
    assert_eq!(me["id"], "user-123");
    assert_eq!(me["name"], "alice");
    assert_eq!(me["permissions"], json!(["admin:Read"]));
    assert_eq!(
        admin(&node, M::GET, "/admin/v1/info", &token, None).await.0,
        200
    );
    let (status, body) = admin(&node, M::GET, "/admin/v1/audit", &token, None).await;
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (403, Some("AccessDenied"))
    );
    let (status, _) = admin(
        &node,
        M::POST,
        "/admin/v1/access-keys",
        &token,
        Some(json!({ "role": "owner" })),
    )
    .await;
    assert_eq!(status, 403);

    // A binding of the user adds the auditor role at once.
    let (status, _) = admin(
        &node,
        M::POST,
        "/admin/v1/bindings",
        ADMIN_TOKEN,
        Some(json!({ "role": "auditor", "principalKind": "oidc-user", "principalId": "user-123" })),
    )
    .await;
    assert_eq!(status, 201);
    assert_eq!(
        admin(&node, M::GET, "/admin/v1/audit", &token, None)
            .await
            .0,
        200
    );

    let events = audit_actions(&node).await;
    let opened = events
        .iter()
        .find(|e| e["action"] == "admin.session.create")
        .expect("sign-in is audited");
    assert_eq!(opened["actor"]["kind"], "oidc-user");
    assert_eq!(opened["actor"]["id"], "user-123");
    assert!(
        events
            .iter()
            .any(|e| e["action"] == "admin.access" && e["outcome"] == "denied"),
        "denials are audited"
    );

    // Logging out ends the session.
    assert_eq!(
        admin(&node, M::POST, "/admin/v1/auth/logout", &token, None)
            .await
            .0,
        204
    );
    assert_eq!(
        admin(&node, M::GET, "/admin/v1/info", &token, None).await.0,
        401
    );

    // Without any role the sign-in is refused; so is a token of another issuer.
    let location = sign_in(&node, &idp, "user-456", &["staff"], None).await;
    assert_eq!(location, "/console/?loginError=denied");
    let location = sign_in(
        &node,
        &idp,
        "user-123",
        &["storage-viewers"],
        Some("https://evil.example.com"),
    )
    .await;
    assert_eq!(location, "/console/?loginError=failed");

    // The callback needs the browser's state cookie (login CSRF).
    let login = http()
        .get(format!("{}/admin/v1/auth/oidc/login", node.admin))
        .send()
        .await
        .unwrap();
    let state = query_param(login.headers()["location"].to_str().unwrap(), "state").unwrap();
    let callback = http()
        .get(format!(
            "{}/admin/v1/auth/oidc/callback?code=x&state={state}",
            node.admin
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(
        callback.headers()["location"].to_str().unwrap(),
        "/console/?loginError=failed"
    );
    // An unknown state has expired (or never existed).
    let callback = http()
        .get(format!(
            "{}/admin/v1/auth/oidc/callback?code=x&state=nope",
            node.admin
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(
        callback.headers()["location"].to_str().unwrap(),
        "/console/?loginError=expired"
    );
}
