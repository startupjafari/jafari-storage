//! Admin accounts end to end: the bootstrap account, password sign-in,
//! the signed-in account, account management with roles through bindings,
//! sessions ending on password changes and disabling, the per-username
//! lockout, last-admin protection and the CLI's library functions.

mod common;

use common::*;
use reqwest::Method as M;
use serde_json::{Value, json};

const BOOT_USER: &str = "Admin";
const BOOT_PASSWORD: &str = "bootstrap password 1";

async fn call(
    node: &TestNode,
    method: M,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (u16, Value) {
    let mut request = reqwest::Client::new().request(method, format!("{}{path}", node.admin));
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    if let Some(body) = body {
        request = with_json(request, body);
    }
    let response = request.send().await.unwrap();
    let status = response.status().as_u16();
    let text = response.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

async fn login(node: &TestNode, username: &str, password: &str) -> (u16, Value) {
    call(
        node,
        M::POST,
        "/admin/v1/auth/login",
        None,
        Some(json!({ "username": username, "password": password })),
    )
    .await
}

/// Sign in and return the session token.
async fn session(node: &TestNode, username: &str, password: &str) -> String {
    let (status, body) = login(node, username, password).await;
    assert_eq!(status, 200, "{body}");
    body["token"].as_str().unwrap().to_owned()
}

fn code(body: &Value) -> &str {
    body["error"]["code"].as_str().unwrap_or_default()
}

async fn with_bootstrap() -> TestNode {
    TestNode::start_with(tempfile::tempdir().unwrap(), bootstrap).await
}

fn bootstrap(config: &mut storage_server::Config) {
    config.bootstrap.admin_username = Some(BOOT_USER.into());
    config.bootstrap.admin_password = Some(storage_server::config::Secret::new(BOOT_PASSWORD));
}

async fn audit(node: &TestNode) -> Vec<Value> {
    node.runtime().audit.flush().await.unwrap();
    call(
        node,
        M::GET,
        "/admin/v1/audit?limit=500",
        Some(ADMIN_TOKEN),
        None,
    )
    .await
    .1["events"]
        .as_array()
        .unwrap()
        .clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bootstrap_account_signs_in_and_manages_itself() {
    let node = with_bootstrap().await;

    let (status, config) = call(&node, M::GET, "/admin/v1/auth/config", None, None).await;
    assert_eq!(status, 200);
    assert_eq!(config["passwordLogin"], true);
    assert_eq!(config["tokenLogin"], true);
    assert_eq!(config["oidc"], Value::Null);

    // Sign-in: usernames are case-insensitive.
    let (status, signed_in) = login(&node, "ADMIN", BOOT_PASSWORD).await;
    assert_eq!(status, 200, "{signed_in}");
    let token = signed_in["token"].as_str().unwrap().to_owned();
    assert!(token.starts_with("jas_"));
    assert!(signed_in["expiresAt"].as_str().is_some());
    let identity = &signed_in["identity"];
    assert_eq!(identity["kind"], "password");
    assert_eq!(identity["id"], "admin");
    assert_eq!(identity["name"], "admin");
    assert_eq!(identity["groups"], json!([]));
    assert_eq!(identity["roles"], json!(["admin"]));
    assert_eq!(identity["permissions"], json!(["*"]));
    assert_eq!(identity["expiresAt"], signed_in["expiresAt"]);

    // Every failure looks the same.
    let (wrong_status, wrong) = login(&node, "admin", "not the password").await;
    let (unknown_status, unknown) = login(&node, "nobody", BOOT_PASSWORD).await;
    let (invalid_status, invalid) = login(&node, "not a username!", BOOT_PASSWORD).await;
    assert_eq!(wrong_status, 401);
    assert_eq!(code(&wrong), "InvalidCredentials");
    assert_eq!((unknown_status, &unknown), (401, &wrong));
    assert_eq!((invalid_status, &invalid), (401, &wrong));
    for body in [
        json!({ "username": "admin" }),
        json!({ "username": "admin", "password": 5 }),
        json!({ "username": "admin", "password": "x", "extra": 1 }),
    ] {
        let (status, _) = call(&node, M::POST, "/admin/v1/auth/login", None, Some(body)).await;
        assert_eq!(status, 400);
    }
    let response = reqwest::Client::new()
        .post(format!("{}/admin/v1/auth/login", node.admin))
        .body("{not json")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 400);

    // whoami and the account.
    let (status, whoami) = call(&node, M::GET, "/admin/v1/auth/whoami", Some(&token), None).await;
    assert_eq!(status, 200);
    assert_eq!(whoami["kind"], "password");
    assert_eq!(whoami["id"], "admin");
    assert_eq!(whoami["roles"], json!(["admin"]));
    let (status, account) = call(&node, M::GET, "/admin/v1/account", Some(&token), None).await;
    assert_eq!(status, 200);
    assert_eq!(account["kind"], "password");
    assert_eq!(account["username"], "admin");
    assert_eq!(account["displayName"], "admin");
    assert!(account["createdAt"].as_str().is_some());
    assert!(account["lastLoginAt"].as_str().is_some());
    assert!(account["passwordChangedAt"].as_str().is_some());
    assert_eq!(account["canChangePassword"], true);
    assert_eq!(account["canEditProfile"], true);
    let (_, token_account) =
        call(&node, M::GET, "/admin/v1/account", Some(ADMIN_TOKEN), None).await;
    assert_eq!(
        token_account,
        json!({
            "kind": "admin-token", "username": null, "displayName": null, "createdAt": null,
            "lastLoginAt": null, "passwordChangedAt": null,
            "canChangePassword": false, "canEditProfile": false,
        })
    );

    // Profile.
    let (status, body) = call(
        &node,
        M::PATCH,
        "/admin/v1/account",
        Some(ADMIN_TOKEN),
        Some(json!({ "displayName": "x" })),
    )
    .await;
    assert_eq!((status, code(&body)), (403, "NotSupported"));
    let (status, updated) = call(
        &node,
        M::PATCH,
        "/admin/v1/account",
        Some(&token),
        Some(json!({ "displayName": "  Ada Admin " })),
    )
    .await;
    assert_eq!(status, 200, "{updated}");
    assert_eq!(updated["displayName"], "Ada Admin");
    let (_, whoami) = call(&node, M::GET, "/admin/v1/auth/whoami", Some(&token), None).await;
    assert_eq!(whoami["name"], "Ada Admin");
    let (status, body) = call(
        &node,
        M::PATCH,
        "/admin/v1/account",
        Some(&token),
        Some(json!({ "displayName": "x".repeat(129) })),
    )
    .await;
    assert_eq!((status, code(&body)), (400, "InvalidArgument"));

    // Password change: a second session ends, the current one stays.
    let other = session(&node, "admin", BOOT_PASSWORD).await;
    let change =
        |current: &str, new: &str| json!({ "currentPassword": current, "newPassword": new });
    let (status, body) = call(
        &node,
        M::POST,
        "/admin/v1/account/password",
        Some(&token),
        Some(change("wrong password!", "a brand new password")),
    )
    .await;
    assert_eq!((status, code(&body)), (403, "InvalidCredentials"));
    for weak in ["too short", "ADMIN"] {
        let (status, body) = call(
            &node,
            M::POST,
            "/admin/v1/account/password",
            Some(&token),
            Some(change(BOOT_PASSWORD, weak)),
        )
        .await;
        assert_eq!((status, code(&body)), (400, "WeakPassword"), "{weak}");
    }
    let (status, body) = call(
        &node,
        M::POST,
        "/admin/v1/account/password",
        Some(ADMIN_TOKEN),
        Some(change(BOOT_PASSWORD, "a brand new password")),
    )
    .await;
    assert_eq!((status, code(&body)), (403, "NotSupported"));
    let (status, _) = call(
        &node,
        M::POST,
        "/admin/v1/account/password",
        Some(&token),
        Some(change(BOOT_PASSWORD, "a brand new password")),
    )
    .await;
    assert_eq!(status, 204);
    assert_eq!(
        call(&node, M::GET, "/admin/v1/auth/whoami", Some(&token), None)
            .await
            .0,
        200
    );
    assert_eq!(
        call(&node, M::GET, "/admin/v1/auth/whoami", Some(&other), None)
            .await
            .0,
        401
    );
    assert_eq!(login(&node, "admin", BOOT_PASSWORD).await.0, 401);
    session(&node, "admin", "a brand new password").await;

    // Logout ends the session.
    assert_eq!(
        call(&node, M::POST, "/admin/v1/auth/logout", Some(&token), None)
            .await
            .0,
        204
    );
    assert_eq!(
        call(&node, M::GET, "/admin/v1/account", Some(&token), None)
            .await
            .0,
        401
    );

    // Audited, with the account as actor.
    let events = audit(&node).await;
    let find = |action: &str| {
        events
            .iter()
            .find(|e| e["action"] == action)
            .unwrap_or_else(|| panic!("no {action} event"))
            .clone()
    };
    let opened = find("admin.session.create");
    assert_eq!(opened["actor"]["kind"], "admin-user");
    assert_eq!(opened["actor"]["id"], "admin");
    assert_eq!(opened["detail"]["method"], "password");
    assert_eq!(find("account.update")["resource"], "admin");
    assert_eq!(find("account.password")["actor"]["kind"], "admin-user");
    let created = find("admin.user.create");
    assert_eq!(created["actor"]["kind"], "system");
    assert_eq!(created["detail"]["source"], "bootstrap");
    assert!(events.iter().any(|e| e["action"] == "admin.auth"
        && e["outcome"] == "failure"
        && e["actor"]["kind"] == "admin-user"
        && e["actor"]["id"] == "admin"));

    // A restart keeps the account; bootstrap never overwrites it.
    let dir = node.stop().await;
    let node = TestNode::start_with(dir, bootstrap).await;
    assert_eq!(login(&node, "admin", BOOT_PASSWORD).await.0, 401);
    session(&node, "admin", "a brand new password").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn accounts_are_managed_with_roles_through_bindings() {
    let node = with_bootstrap().await;
    let admin = session(&node, BOOT_USER, BOOT_PASSWORD).await;
    let viewer_password = "viewer password 1";

    // Create, with roles as a convenience for bindings.
    let new_viewer = json!({
        "username": "Viewer.One",
        "displayName": "Vera",
        "password": viewer_password,
        "roles": ["viewer"],
    });
    let (status, created) = call(
        &node,
        M::POST,
        "/admin/v1/users",
        Some(&admin),
        Some(new_viewer.clone()),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    assert_eq!(created["username"], "viewer.one");
    assert_eq!(created["displayName"], "Vera");
    assert_eq!(created["disabled"], false);
    assert_eq!(created["roles"], json!(["viewer"]));
    assert_eq!(created["lastLoginAt"], Value::Null);
    assert!(created["createdAt"].as_str().is_some());
    assert!(created["passwordChangedAt"].as_str().is_some());
    let (status, body) = call(
        &node,
        M::POST,
        "/admin/v1/users",
        Some(&admin),
        Some(new_viewer),
    )
    .await;
    assert_eq!((status, code(&body)), (409, "UserExists"));
    let attempt = |username: &str, password: &str, roles: Value| json!({ "username": username, "password": password, "roles": roles });
    for (body, expected) in [
        (attempt("x", viewer_password, json!([])), "InvalidUsername"),
        (
            attempt("bad name", viewer_password, json!([])),
            "InvalidUsername",
        ),
        (attempt("weak", "short", json!([])), "WeakPassword"),
        (
            attempt("same-as-name", "Same-As-Name", json!([])),
            "WeakPassword",
        ),
        (
            attempt("ghost", viewer_password, json!(["nope"])),
            "NoSuchRole",
        ),
    ] {
        let (status, response) =
            call(&node, M::POST, "/admin/v1/users", Some(&admin), Some(body)).await;
        assert_eq!((status, code(&response)), (400, expected));
    }

    // Listing with a cursor.
    let (status, page) = call(&node, M::GET, "/admin/v1/users?limit=1", Some(&admin), None).await;
    assert_eq!(status, 200);
    assert_eq!(page["users"].as_array().unwrap().len(), 1);
    assert_eq!(page["users"][0]["username"], "admin");
    assert_eq!(page["users"][0]["roles"], json!(["admin"]));
    assert_eq!(page["next"], "admin");
    let (_, rest) = call(
        &node,
        M::GET,
        "/admin/v1/users?after=admin",
        Some(&admin),
        None,
    )
    .await;
    assert_eq!(rest["users"][0]["username"], "viewer.one");
    assert_eq!(rest["next"], Value::Null);
    let (_, all) = call(&node, M::GET, "/admin/v1/users", Some(ADMIN_TOKEN), None).await;
    assert_eq!(all["users"].as_array().unwrap().len(), 2);

    // A viewer reads but changes nothing.
    let viewer = session(&node, "viewer.one", viewer_password).await;
    let (status, _) = call(&node, M::GET, "/admin/v1/users", Some(&viewer), None).await;
    assert_eq!(status, 200);
    let denied = [
        (
            M::POST,
            "/admin/v1/users",
            Some(json!({ "username": "eve", "password": "eve password 12" })),
        ),
        (
            M::PATCH,
            "/admin/v1/users/admin",
            Some(json!({ "disabled": true })),
        ),
        (
            M::POST,
            "/admin/v1/users/admin/password",
            Some(json!({ "newPassword": "taken over password" })),
        ),
        (M::DELETE, "/admin/v1/users/admin", None),
        (
            M::POST,
            "/admin/v1/bindings",
            Some(
                json!({ "role": "admin", "principalKind": "admin-user", "principalId": "viewer.one" }),
            ),
        ),
    ];
    for (method, path, body) in denied {
        let (status, response) = call(&node, method.clone(), path, Some(&viewer), body).await;
        assert_eq!(
            (status, code(&response)),
            (403, "AccessDenied"),
            "{method} {path}"
        );
    }
    // ... but manages its own account.
    let (status, _) = call(
        &node,
        M::PATCH,
        "/admin/v1/account",
        Some(&viewer),
        Some(json!({ "displayName": "Vera V." })),
    )
    .await;
    assert_eq!(status, 200);

    // Roles through the bindings API (principal kind admin-user).
    let (_, vocabulary) = call(&node, M::GET, "/admin/v1/rbac/actions", Some(&admin), None).await;
    assert!(
        vocabulary["principalKinds"]
            .as_array()
            .unwrap()
            .contains(&json!("admin-user"))
    );
    assert!(
        vocabulary["actions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["name"] == "admin:ManageUsers")
    );
    let (status, binding) = call(
        &node,
        M::POST,
        "/admin/v1/bindings",
        Some(&admin),
        Some(json!({ "role": "operator", "principalKind": "admin-user", "principalId": "VIEWER.ONE" })),
    )
    .await;
    assert_eq!(status, 201, "{binding}");
    assert_eq!(binding["principalId"], "viewer.one");
    assert_eq!(binding["createdBy"], "admin-user:admin");
    let (status, body) = call(
        &node,
        M::POST,
        "/admin/v1/bindings",
        Some(&admin),
        Some(json!({ "role": "viewer", "principalKind": "admin-user", "principalId": "ghost" })),
    )
    .await;
    assert_eq!((status, code(&body)), (404, "NoSuchUser"));
    let (_, listed) = call(
        &node,
        M::GET,
        "/admin/v1/bindings?principalKind=admin-user&principalId=Viewer.One",
        Some(&admin),
        None,
    )
    .await;
    let roles: Vec<&str> = listed["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, ["viewer", "operator"]);
    // Applies at once to the open session.
    let (_, whoami) = call(&node, M::GET, "/admin/v1/auth/whoami", Some(&viewer), None).await;
    assert_eq!(whoami["roles"], json!(["operator", "viewer"]));

    // admin:ManageUsers alone cannot grant roles.
    let (status, _) = call(
        &node,
        M::POST,
        "/admin/v1/roles",
        Some(&admin),
        Some(json!({ "name": "user-manager", "permissions": [{ "action": "admin:ManageUsers" }] })),
    )
    .await;
    assert_eq!(status, 201);
    let (status, _) = call(
        &node,
        M::POST,
        "/admin/v1/bindings",
        Some(&admin),
        Some(json!({ "role": "user-manager", "principalKind": "admin-user", "principalId": "viewer.one" })),
    )
    .await;
    assert_eq!(status, 201);
    let (status, body) = call(
        &node,
        M::POST,
        "/admin/v1/users",
        Some(&viewer),
        Some(attempt("mallory", "mallory password", json!(["admin"]))),
    )
    .await;
    assert_eq!((status, code(&body)), (403, "AccessDenied"));
    let (status, body) = call(
        &node,
        M::POST,
        "/admin/v1/users",
        Some(&viewer),
        Some(attempt("trent", "trent password 1", json!([]))),
    )
    .await;
    assert_eq!(status, 201, "{body}");
    assert_eq!(body["roles"], json!([]));

    // Disabling ends the sessions and refuses sign-ins, like a wrong password.
    let (status, body) = call(
        &node,
        M::PATCH,
        "/admin/v1/users/admin",
        Some(&admin),
        Some(json!({ "disabled": true })),
    )
    .await;
    assert_eq!((status, code(&body)), (400, "CannotDisableSelf"));
    let (status, disabled) = call(
        &node,
        M::PATCH,
        "/admin/v1/users/viewer.one",
        Some(&admin),
        Some(json!({ "disabled": true, "displayName": "Vera (away)" })),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(disabled["disabled"], true);
    assert_eq!(disabled["displayName"], "Vera (away)");
    assert_eq!(
        call(&node, M::GET, "/admin/v1/auth/whoami", Some(&viewer), None)
            .await
            .0,
        401
    );
    let (status, body) = login(&node, "viewer.one", viewer_password).await;
    assert_eq!((status, code(&body)), (401, "InvalidCredentials"));
    let (status, _) = call(
        &node,
        M::PATCH,
        "/admin/v1/users/viewer.one",
        Some(&admin),
        Some(json!({ "disabled": false })),
    )
    .await;
    assert_eq!(status, 200);
    let (status, _) = call(
        &node,
        M::PATCH,
        "/admin/v1/users/ghost",
        Some(&admin),
        Some(json!({ "disabled": false })),
    )
    .await;
    assert_eq!(status, 404);

    // An administrator sets a password: the account's sessions end.
    let viewer = session(&node, "viewer.one", viewer_password).await;
    let (status, body) = call(
        &node,
        M::POST,
        "/admin/v1/users/viewer.one/password",
        Some(&admin),
        Some(json!({ "newPassword": "short" })),
    )
    .await;
    assert_eq!((status, code(&body)), (400, "WeakPassword"));
    let (status, _) = call(
        &node,
        M::POST,
        "/admin/v1/users/viewer.one/password",
        Some(&admin),
        Some(json!({ "newPassword": "reset by the admin" })),
    )
    .await;
    assert_eq!(status, 204);
    assert_eq!(
        call(&node, M::GET, "/admin/v1/account", Some(&viewer), None)
            .await
            .0,
        401
    );
    assert_eq!(login(&node, "viewer.one", viewer_password).await.0, 401);
    session(&node, "viewer.one", "reset by the admin").await;

    // The last enabled admin cannot go; self-deletion never.
    let (status, body) = call(
        &node,
        M::DELETE,
        "/admin/v1/users/admin",
        Some(&admin),
        None,
    )
    .await;
    assert_eq!((status, code(&body)), (400, "CannotDeleteSelf"));
    let (status, body) = call(
        &node,
        M::DELETE,
        "/admin/v1/users/admin",
        Some(ADMIN_TOKEN),
        None,
    )
    .await;
    assert_eq!((status, code(&body)), (409, "LastAdmin"));
    let (status, _) = call(
        &node,
        M::POST,
        "/admin/v1/users",
        Some(ADMIN_TOKEN),
        Some(attempt("root2", "second admin password", json!(["admin"]))),
    )
    .await;
    assert_eq!(status, 201);
    let (status, _) = call(
        &node,
        M::DELETE,
        "/admin/v1/users/ADMIN",
        Some(ADMIN_TOKEN),
        None,
    )
    .await;
    assert_eq!(status, 204);
    assert_eq!(
        call(&node, M::GET, "/admin/v1/auth/whoami", Some(&admin), None)
            .await
            .0,
        401
    );
    assert_eq!(login(&node, BOOT_USER, BOOT_PASSWORD).await.0, 401);

    // Deleting removes the account's bindings.
    let (status, _) = call(
        &node,
        M::DELETE,
        "/admin/v1/users/viewer.one",
        Some(ADMIN_TOKEN),
        None,
    )
    .await;
    assert_eq!(status, 204);
    let (_, listed) = call(
        &node,
        M::GET,
        "/admin/v1/bindings?principalKind=admin-user&principalId=viewer.one",
        Some(ADMIN_TOKEN),
        None,
    )
    .await;
    assert_eq!(listed["bindings"], json!([]));
    let (status, body) = call(
        &node,
        M::DELETE,
        "/admin/v1/users/viewer.one",
        Some(ADMIN_TOKEN),
        None,
    )
    .await;
    assert_eq!((status, code(&body)), (404, "NoSuchUser"));

    let events = audit(&node).await;
    for action in [
        "admin.user.create",
        "admin.user.update",
        "admin.user.password",
        "admin.user.delete",
        "rbac.binding.create",
    ] {
        assert!(
            events.iter().any(|e| e["action"] == action),
            "no {action} event"
        );
    }
    assert!(events.iter().any(|e| e["action"] == "admin.access"
        && e["outcome"] == "denied"
        && e["actor"]["kind"] == "admin-user"
        && e["actor"]["id"] == "viewer.one"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repeated_failures_lock_a_username() {
    let node = with_bootstrap().await;
    for _ in 0..10 {
        assert_eq!(login(&node, "admin", "wrong password!!").await.0, 401);
    }
    let response = reqwest::Client::new()
        .post(format!("{}/admin/v1/auth/login", node.admin))
        .header("content-type", "application/json")
        .body(json!({ "username": "Admin", "password": BOOT_PASSWORD }).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 429);
    let retry: u64 = response.headers()["retry-after"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((800..=900).contains(&retry), "{retry}");
    let body = json_of(response).await;
    assert_eq!(code(&body), "TooManyAttempts");
    assert_eq!(body["error"]["retryAfterSecs"], retry);
    assert!(body["error"]["message"].as_str().is_some());
    // Unknown names lock the same way, so a lock reveals nothing.
    for _ in 0..10 {
        assert_eq!(login(&node, "nobody", "wrong password!!").await.0, 401);
    }
    assert_eq!(login(&node, "nobody", "wrong password!!").await.0, 429);
    // Other accounts are not affected; the token still works.
    let (status, _) = call(
        &node,
        M::POST,
        "/admin/v1/users",
        Some(ADMIN_TOKEN),
        Some(json!({ "username": "other", "password": "other password 1", "roles": ["viewer"] })),
    )
    .await;
    assert_eq!(status, 201);
    session(&node, "other", "other password 1").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cli_functions_create_list_and_reset_accounts() {
    use storage_server::accounts;

    let node = TestNode::start().await;
    let (_, config) = call(&node, M::GET, "/admin/v1/auth/config", None, None).await;
    assert_eq!(config["passwordLogin"], false);

    let roles = ["admin".to_owned()];
    let created = accounts::create_admin_user(
        node.runtime(),
        accounts::NewAdminUser {
            username: "Ops",
            display_name: Some("Operations"),
            password: "cli created password",
            roles: &roles,
        },
        storage_core::audit::Actor::cli(Some("tester".into())),
        "cli",
    )
    .await
    .unwrap();
    assert_eq!(created.username, "ops");
    assert_eq!(created.roles, ["admin"]);
    let weak = accounts::create_admin_user(
        node.runtime(),
        accounts::NewAdminUser {
            username: "weak",
            display_name: None,
            password: "short",
            roles: &[],
        },
        storage_core::audit::Actor::cli(None),
        "cli",
    )
    .await;
    assert!(weak.is_err());

    let (_, config) = call(&node, M::GET, "/admin/v1/auth/config", None, None).await;
    assert_eq!(config["passwordLogin"], true);
    let token = session(&node, "ops", "cli created password").await;
    let (_, whoami) = call(&node, M::GET, "/admin/v1/auth/whoami", Some(&token), None).await;
    assert_eq!(whoami["name"], "Operations");
    assert_eq!(whoami["permissions"], json!(["*"]));

    let listed = accounts::list_admin_users(node.runtime()).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert!(listed[0].last_login_at.is_some());

    // A reset from the CLI ends sessions opened with the old password.
    accounts::reset_admin_password(
        node.runtime(),
        "OPS",
        "reset from the cli",
        storage_core::audit::Actor::cli(None),
    )
    .await
    .unwrap();
    assert_eq!(
        call(&node, M::GET, "/admin/v1/auth/whoami", Some(&token), None)
            .await
            .0,
        401
    );
    session(&node, "ops", "reset from the cli").await;
    assert!(
        accounts::reset_admin_password(
            node.runtime(),
            "ghost",
            "reset from the cli",
            storage_core::audit::Actor::cli(None),
        )
        .await
        .is_err()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn accounts_alone_enable_the_admin_api() {
    // Without the token and OIDC, the API answers 503 until an account
    // exists; with the bootstrap account it is open to sign-ins.
    let node = TestNode::start_with(tempfile::tempdir().unwrap(), |c| c.admin.token = None).await;
    let (status, body) = call(&node, M::GET, "/admin/v1/info", None, None).await;
    assert_eq!((status, code(&body)), (503, "AdminApiDisabled"));
    let (_, config) = call(&node, M::GET, "/admin/v1/auth/config", None, None).await;
    assert_eq!(config["tokenLogin"], false);
    assert_eq!(config["passwordLogin"], false);

    let node = TestNode::start_with(tempfile::tempdir().unwrap(), |c| {
        c.admin.token = None;
        bootstrap(c);
    })
    .await;
    let (status, body) = call(&node, M::GET, "/admin/v1/info", None, None).await;
    assert_eq!((status, code(&body)), (401, "Unauthorized"));
    let token = session(&node, BOOT_USER, BOOT_PASSWORD).await;
    let (status, _) = call(&node, M::GET, "/admin/v1/info", Some(&token), None).await;
    assert_eq!(status, 200);
}
