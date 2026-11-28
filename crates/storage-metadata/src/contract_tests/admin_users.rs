//! Contract tests of admin accounts (migration 0018), on both backends.

use chrono::{Duration, Utc};
use storage_core::admin_users::{AdminUser, AdminUserCreated, AdminUserDeleted, AdminUserUpdate};
use storage_core::audit::{Actor, ActorKind, AuditEvent, AuditQuery};
use storage_core::rbac::{BindingCreated, BindingFilter, PrincipalKind, PrincipalRef};

use super::{Backend, POSTGRES_ENV, fixture};

contract_tests!(admin_users_roles_and_last_admin);

fn account(username: &str) -> AdminUser {
    let now = Utc::now();
    AdminUser {
        username: username.into(),
        display_name: format!("{username} display"),
        password_hash: "$argon2id$v=19$m=19456,t=2,p=1$c2FsdA$aGFzaA".into(),
        created_at: now,
        updated_at: now,
        password_changed_at: now,
        last_login_at: None,
        disabled: false,
        roles: vec!["ignored".into()],
    }
}

fn created(outcome: AdminUserCreated) -> AdminUser {
    match outcome {
        AdminUserCreated::Created(user) => user,
        other => panic!("expected an account, got {other:?}"),
    }
}

async fn admin_users_roles_and_last_admin(backend: Backend) {
    let f = fixture(&backend).await;
    let store = &f.store;
    assert!(!store.admin_users_exist(false).await.unwrap());
    assert!(store.get_admin_user("alice").await.unwrap().is_none());

    // Created with its roles in one transaction; every field reads back.
    let alice = created(
        store
            .create_admin_user(
                &account("alice"),
                &["admin".into(), "viewer".into(), "admin".into()],
                Some("cli"),
            )
            .await
            .unwrap(),
    );
    assert_eq!(alice.username, "alice");
    assert_eq!(alice.display_name, "alice display");
    assert_eq!(alice.roles, ["admin", "viewer"]);
    assert!(alice.password_hash.starts_with("$argon2id$"));
    assert!(alice.last_login_at.is_none());
    assert!(!alice.disabled);
    assert!(store.admin_users_exist(true).await.unwrap());
    let bindings = store
        .list_bindings(&BindingFilter {
            principal_kind: Some(PrincipalKind::AdminUser),
            principal_id: Some("alice".into()),
            limit: 10,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(bindings.len(), 2);
    assert_eq!(bindings[0].created_by.as_deref(), Some("cli"));
    let principal = PrincipalRef::new(PrincipalKind::AdminUser, "alice");
    let permissions = store
        .permissions_for(std::slice::from_ref(&principal))
        .await
        .unwrap();
    assert!(
        permissions
            .iter()
            .any(|(role, p)| role == "admin" && p.action == "*")
    );

    // Taken usernames and unknown roles create nothing.
    assert_eq!(
        store
            .create_admin_user(&account("alice"), &[], None)
            .await
            .unwrap(),
        AdminUserCreated::Exists
    );
    assert_eq!(
        store
            .create_admin_user(&account("bob"), &["viewer".into(), "nope".into()], None)
            .await
            .unwrap(),
        AdminUserCreated::NoSuchRole("nope".into())
    );
    assert!(store.get_admin_user("bob").await.unwrap().is_none());

    // Listing in byte order with a cursor, roles included.
    created(
        store
            .create_admin_user(&account("bob"), &["viewer".into()], None)
            .await
            .unwrap(),
    );
    let mut carol = account("carol");
    carol.disabled = true;
    created(store.create_admin_user(&carol, &[], None).await.unwrap());
    let first = store.list_admin_users(None, 2).await.unwrap();
    assert_eq!(
        first
            .iter()
            .map(|u| u.username.as_str())
            .collect::<Vec<_>>(),
        ["alice", "bob"]
    );
    assert_eq!(first[1].roles, ["viewer"]);
    let rest = store.list_admin_users(Some("bob"), 2).await.unwrap();
    assert_eq!(rest.len(), 1);
    assert!(rest[0].disabled && rest[0].roles.is_empty());

    // Profile, state, password and sign-in time.
    let later = Utc::now() + Duration::seconds(5);
    let updated = store
        .update_admin_user(
            "bob",
            &AdminUserUpdate {
                display_name: Some("Bob B.".into()),
                disabled: None,
            },
            later,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updated.display_name, "Bob B.");
    assert!(!updated.disabled);
    assert_eq!(
        updated.updated_at.timestamp_millis(),
        later.timestamp_millis()
    );
    let disabled = store
        .update_admin_user(
            "bob",
            &AdminUserUpdate {
                display_name: None,
                disabled: Some(true),
            },
            later,
        )
        .await
        .unwrap()
        .unwrap();
    assert!(disabled.disabled);
    assert_eq!(disabled.display_name, "Bob B.");
    assert!(
        store
            .update_admin_user("nobody", &AdminUserUpdate::default(), later)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .set_admin_user_password("alice", "$argon2id$new", later)
            .await
            .unwrap()
    );
    assert!(
        !store
            .set_admin_user_password("nobody", "$argon2id$new", later)
            .await
            .unwrap()
    );
    store.record_admin_login("alice", later).await.unwrap();
    let alice = store.get_admin_user("alice").await.unwrap().unwrap();
    assert_eq!(alice.password_hash, "$argon2id$new");
    assert_eq!(
        alice.password_changed_at.timestamp_millis(),
        later.timestamp_millis()
    );
    assert_eq!(
        alice.last_login_at.map(|t| t.timestamp_millis()),
        Some(later.timestamp_millis())
    );

    // Bindings through the RBAC port name accounts by username.
    let BindingCreated::Created(_) = store
        .create_binding("auditor", &principal, Some("admin-token"))
        .await
        .unwrap()
    else {
        panic!("binding refused");
    };
    assert_eq!(
        store.get_admin_user("alice").await.unwrap().unwrap().roles,
        ["admin", "auditor", "viewer"]
    );

    // The last enabled account bound to `admin` cannot be deleted; a
    // disabled one holding it does not count.
    let mut dave = account("dave");
    dave.disabled = true;
    created(
        store
            .create_admin_user(&dave, &["admin".into()], None)
            .await
            .unwrap(),
    );
    assert_eq!(
        store.delete_admin_user("alice", "admin").await.unwrap(),
        AdminUserDeleted::LastAdmin
    );
    assert!(matches!(
        store.delete_admin_user("dave", "admin").await.unwrap(),
        AdminUserDeleted::Deleted(_)
    ));
    created(
        store
            .create_admin_user(&account("erin"), &["admin".into()], None)
            .await
            .unwrap(),
    );
    let AdminUserDeleted::Deleted(gone) = store.delete_admin_user("alice", "admin").await.unwrap()
    else {
        panic!("alice not deleted");
    };
    assert_eq!(gone.username, "alice");
    assert_eq!(
        store.delete_admin_user("alice", "admin").await.unwrap(),
        AdminUserDeleted::NotFound
    );
    assert_eq!(
        store.delete_admin_user("erin", "admin").await.unwrap(),
        AdminUserDeleted::LastAdmin
    );
    // Accounts without the role go freely; deleting removes the bindings.
    assert!(matches!(
        store.delete_admin_user("bob", "admin").await.unwrap(),
        AdminUserDeleted::Deleted(_)
    ));
    assert!(
        store
            .permissions_for(&[principal])
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .list_bindings(&BindingFilter {
                principal_kind: Some(PrincipalKind::AdminUser),
                principal_id: Some("bob".into()),
                limit: 10,
                ..Default::default()
            })
            .await
            .unwrap()
            .is_empty()
    );
    // A new account with an old name starts without roles.
    let again = created(
        store
            .create_admin_user(&account("alice"), &[], None)
            .await
            .unwrap(),
    );
    assert!(again.roles.is_empty());

    // Admin accounts can be audit actors.
    store
        .insert_audit_events(&[AuditEvent::success(
            Actor::admin_user("erin", Some("127.0.0.1".into())),
            "admin.user.create",
            "alice",
        )])
        .await
        .unwrap();
    let events = store
        .list_audit_events(&AuditQuery {
            limit: 10,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(events[0].event.actor.kind, ActorKind::AdminUser);
    assert_eq!(events[0].event.actor.id.as_deref(), Some("erin"));
}
