//! Contract tests for STS sessions (migration 0016), on both backends.

use chrono::{Duration, Utc};
use storage_core::sts::{StsInsert, StsSession, StsSessionFilter};
use storage_core::types::UserId;

use super::{Backend, POSTGRES_ENV, fixture};

contract_tests!(sts_sessions_issue_list_revoke_and_expire);

fn session(f: &super::Fixture, id: &str, subject: &str, role: &str, ttl: Duration) -> StsSession {
    let now = Utc::now();
    StsSession {
        id: 0,
        access_key_id: id.into(),
        sealed_secret: vec![1, 2, 3],
        token_hash: [7; 32],
        tenant_id: f.tenant.clone(),
        user_id: UserId::from_raw("usr_test"),
        role: role.into(),
        issuer: "https://id.example.com".into(),
        subject: subject.into(),
        user: format!("{subject}@example.com"),
        groups: vec!["dev".into(), "ops".into()],
        session_name: "ci-run".into(),
        created_at: now,
        expires_at: now + ttl,
        revoked_at: None,
    }
}

async fn sts_sessions_issue_list_revoke_and_expire(backend: Backend) {
    let f = fixture(&backend).await;
    let store = &f.store;
    let hour = Duration::hours(1);

    // Issue and read back every field.
    let first = session(&f, "JTAAAAAAAAAAAAAAAAA1", "alice", "uploader", hour);
    let StsInsert::Inserted(id) = store.insert_sts_session(&first, 3).await.unwrap() else {
        panic!("first session refused");
    };
    let stored = store
        .get_sts_session("JTAAAAAAAAAAAAAAAAA1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.id, id);
    assert_eq!(stored.token_hash, [7; 32]);
    assert_eq!(stored.groups, ["dev", "ops"]);
    assert_eq!(stored.user, "alice@example.com");
    assert_eq!(
        stored.expires_at.timestamp_millis(),
        first.expires_at.timestamp_millis()
    );
    assert!(stored.is_active(Utc::now()));
    assert!(store.get_sts_session("JTNOSUCH").await.unwrap().is_none());

    // The per-subject limit counts active sessions of the same issuer only.
    for n in 2..=3 {
        let s = session(
            &f,
            &format!("JTAAAAAAAAAAAAAAAAA{n}"),
            "alice",
            "reader",
            hour,
        );
        assert!(matches!(
            store.insert_sts_session(&s, 3).await.unwrap(),
            StsInsert::Inserted(_)
        ));
    }
    let over = session(&f, "JTAAAAAAAAAAAAAAAAA4", "alice", "reader", hour);
    assert_eq!(
        store.insert_sts_session(&over, 3).await.unwrap(),
        StsInsert::TooManySessions
    );
    let mut elsewhere = over.clone();
    elsewhere.access_key_id = "JTAAAAAAAAAAAAAAAAA5".into();
    elsewhere.issuer = "https://other.example.com".into();
    assert!(matches!(
        store.insert_sts_session(&elsewhere, 3).await.unwrap(),
        StsInsert::Inserted(_)
    ));
    let bob = session(&f, "JTBBBBBBBBBBBBBBBBB1", "bob", "reader", hour);
    store.insert_sts_session(&bob, 3).await.unwrap();
    // A duplicate access key id is an error, never a silent overwrite.
    assert!(store.insert_sts_session(&bob, 3).await.is_err());

    // Listing: id order, cursor, filters.
    let page = |filter: StsSessionFilter| async move {
        store
            .list_sts_sessions(&filter)
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.access_key_id)
            .collect::<Vec<_>>()
    };
    let all = page(StsSessionFilter {
        limit: 100,
        ..Default::default()
    })
    .await;
    assert_eq!(all.len(), 5);
    assert_eq!(all[0], "JTAAAAAAAAAAAAAAAAA1");
    let first_two = store
        .list_sts_sessions(&StsSessionFilter {
            limit: 2,
            ..Default::default()
        })
        .await
        .unwrap();
    let rest = page(StsSessionFilter {
        after_id: first_two[1].id,
        limit: 100,
        ..Default::default()
    })
    .await;
    assert_eq!(rest, all[2..]);
    assert_eq!(
        page(StsSessionFilter {
            subject: Some("bob".into()),
            limit: 10,
            ..Default::default()
        })
        .await,
        ["JTBBBBBBBBBBBBBBBBB1"]
    );
    assert_eq!(
        page(StsSessionFilter {
            role: Some("uploader".into()),
            limit: 10,
            ..Default::default()
        })
        .await,
        ["JTAAAAAAAAAAAAAAAAA1"]
    );

    // Revocation: once, and the session stops being active.
    let now = Utc::now();
    let revoked = store
        .revoke_sts_session("JTAAAAAAAAAAAAAAAAA1", now)
        .await
        .unwrap()
        .expect("revoked");
    assert_eq!(revoked.access_key_id, "JTAAAAAAAAAAAAAAAAA1");
    assert!(
        store
            .revoke_sts_session("JTAAAAAAAAAAAAAAAAA1", now)
            .await
            .unwrap()
            .is_none()
    );
    let stored = store
        .get_sts_session("JTAAAAAAAAAAAAAAAAA1")
        .await
        .unwrap()
        .unwrap();
    assert!(!stored.is_active(Utc::now()));
    assert!(stored.revoked_at.is_some());
    let active = page(StsSessionFilter {
        active_at: Some(Utc::now()),
        limit: 100,
        ..Default::default()
    })
    .await;
    assert_eq!(active.len(), 4);
    assert!(!active.contains(&"JTAAAAAAAAAAAAAAAAA1".to_owned()));
    // Revoked sessions free a slot for the subject.
    assert!(matches!(
        store.insert_sts_session(&over, 3).await.unwrap(),
        StsInsert::Inserted(_)
    ));

    // Revoking everything of a subject.
    assert_eq!(
        store
            .revoke_sts_sessions_of("alice", Utc::now())
            .await
            .unwrap(),
        4
    );
    assert_eq!(
        page(StsSessionFilter {
            subject: Some("alice".into()),
            active_at: Some(Utc::now()),
            limit: 100,
            ..Default::default()
        })
        .await
        .len(),
        0
    );

    // Expiry sweeping: bounded batches of sessions expired before the cutoff.
    for n in 1..=3 {
        let s = session(
            &f,
            &format!("JTEXPIREDEXPIRED000{n}"),
            "carol",
            "reader",
            Duration::seconds(-60),
        );
        store.insert_sts_session(&s, 3).await.unwrap();
    }
    assert_eq!(
        store
            .delete_expired_sts_sessions(Utc::now(), 2)
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        store
            .delete_expired_sts_sessions(Utc::now(), 100)
            .await
            .unwrap(),
        1
    );
    assert!(
        store
            .get_sts_session("JTEXPIREDEXPIRED0001")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .get_sts_session("JTBBBBBBBBBBBBBBBBB1")
            .await
            .unwrap()
            .is_some(),
        "unexpired sessions stay"
    );
}
