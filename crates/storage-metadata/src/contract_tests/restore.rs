//! Contract tests of the restore state (S3 RestoreObject, migration 0018).

use chrono::{DateTime, Duration, Utc};
use storage_core::ports::{NewRestore, RestoreRequestOutcome, SegmentSource};
use storage_core::restore::{RestoreTier, restore_expiry};
use storage_core::types::BlobId;

use super::{Backend, Fixture, POSTGRES_ENV, fixture};

contract_tests!(restores_follow_requests_workers_and_versions);

impl Fixture {
    /// A GLACIER version of `key`: (blob, version sequence number).
    async fn archived(&self, key: &str) -> (BlobId, i64) {
        let blob = self.pending_blob().await;
        let mut commit = self.commit(key, vec![SegmentSource::Pending(blob.clone())]);
        commit.attributes.storage_class = Some("GLACIER".into());
        self.store.commit_version(commit).await.unwrap();
        let seq = self
            .store
            .get_version(&self.bucket.id, key, None)
            .await
            .unwrap()
            .unwrap()
            .seq;
        (blob, seq)
    }
}

fn request(tier: RestoreTier, days: u32, now: DateTime<Utc>, complete_now: bool) -> NewRestore {
    NewRestore {
        days,
        tier,
        now,
        complete_now,
        expires_at: restore_expiry(now, days),
    }
}

async fn restores_follow_requests_workers_and_versions(backend: Backend) {
    use RestoreRequestOutcome::{Extended, InProgress, Started};
    let f = fixture(&backend).await;
    // Stores keep milliseconds.
    let now = DateTime::from_timestamp_millis(Utc::now().timestamp_millis()).unwrap();
    let (blob, standard) = f.archived("standard").await;
    let (_, bulk) = f.archived("bulk").await;
    let (_, expedited) = f.archived("expedited").await;
    let store = &f.store;
    assert!(!store.blob_tier_refs(&blob).await.unwrap().restored);

    // Requests start restores; a running one is not restarted.
    let std_request = request(RestoreTier::Standard, 2, now, false);
    assert_eq!(
        store.request_restore(standard, &std_request).await.unwrap(),
        Started
    );
    assert_eq!(
        store.request_restore(standard, &std_request).await.unwrap(),
        InProgress
    );
    for (seq, tier) in [
        (bulk, RestoreTier::Bulk),
        (expedited, RestoreTier::Expedited),
    ] {
        assert_eq!(
            store
                .request_restore(seq, &request(tier, 1, now, false))
                .await
                .unwrap(),
            Started
        );
    }
    let state = store.get_restore(standard).await.unwrap().unwrap();
    assert!(state.ongoing);
    assert_eq!((state.days, state.tier), (2, RestoreTier::Standard));
    assert_eq!(state.expires_at, None);
    assert_eq!(store.restore_backlog().await.unwrap(), 3);
    assert!(store.blob_tier_refs(&blob).await.unwrap().restored);

    // The queue runs the fastest tier first.
    let due = store.due_restores(now, 10).await.unwrap();
    let order: Vec<&str> = due.iter().map(|j| j.key.as_str()).collect();
    assert_eq!(order, ["expedited", "standard", "bulk"]);
    assert_eq!(due[1].storage_class, "GLACIER");
    assert_eq!(due[1].days, 2);
    assert_eq!(store.due_restores(now, 1).await.unwrap().len(), 1);

    // Failed attempts wait for their retry time.
    store
        .retry_restore(standard, "backend down", now + Duration::hours(1))
        .await
        .unwrap();
    let due = store.due_restores(now, 10).await.unwrap();
    assert!(due.iter().all(|j| j.version_seq != standard));
    let later = store
        .due_restores(now + Duration::hours(2), 10)
        .await
        .unwrap();
    let retried = later.iter().find(|j| j.version_seq == standard).unwrap();
    assert_eq!(retried.attempts, 1);
    assert_eq!(retried.last_error.as_deref(), Some("backend down"));

    // Completion records the expiry; only running restores complete.
    let done_at = now + Duration::minutes(5);
    let expires = restore_expiry(done_at, 2);
    assert!(
        store
            .complete_restore(standard, done_at, expires)
            .await
            .unwrap()
    );
    assert!(
        !store
            .complete_restore(standard, done_at, expires)
            .await
            .unwrap()
    );
    let state = store.get_restore(standard).await.unwrap().unwrap();
    assert!(!state.ongoing);
    assert_eq!(state.completed_at, Some(done_at));
    assert_eq!(state.expires_at, Some(expires));
    assert!(state.readable_at(done_at));
    assert_eq!(store.restore_backlog().await.unwrap(), 2);

    // A request for a restored version extends it.
    let again = now + Duration::days(1);
    assert_eq!(
        store
            .request_restore(standard, &request(RestoreTier::Bulk, 5, again, false))
            .await
            .unwrap(),
        Extended
    );
    let extended = restore_expiry(again, 5);
    let state = store.get_restore(standard).await.unwrap().unwrap();
    assert_eq!((state.days, state.expires_at), (5, Some(extended)));
    assert!(!state.ongoing);

    // Expiry: found by the maintenance pass, removed unless extended meanwhile.
    assert!(store.expired_restores(again, 10).await.unwrap().is_empty());
    let expired = store.expired_restores(extended, 10).await.unwrap();
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].version_seq, standard);
    assert_eq!(expired[0].expires_at, Some(extended));
    assert!(!store.remove_restore(standard, expires).await.unwrap());
    assert!(store.remove_restore(standard, extended).await.unwrap());
    assert_eq!(store.get_restore(standard).await.unwrap(), None);

    // Instant classes complete at once; a request after the expiry (before
    // the cleanup) starts over.
    let (_, instant) = f.archived("instant").await;
    assert_eq!(
        store
            .request_restore(instant, &request(RestoreTier::Standard, 1, now, true))
            .await
            .unwrap(),
        Started
    );
    let state = store.get_restore(instant).await.unwrap().unwrap();
    assert!(!state.ongoing);
    assert_eq!(state.completed_at, Some(now));
    assert_eq!(state.expires_at, Some(restore_expiry(now, 1)));
    let much_later = now + Duration::days(10);
    assert_eq!(
        store
            .request_restore(instant, &request(RestoreTier::Bulk, 3, much_later, false))
            .await
            .unwrap(),
        Started
    );
    let state = store.get_restore(instant).await.unwrap().unwrap();
    assert!(state.ongoing);
    assert_eq!((state.tier, state.expires_at), (RestoreTier::Bulk, None));

    // Lookups for listings: by version, and by key for current versions.
    let states = store
        .restores_of_versions(&[bulk, standard, expedited, instant])
        .await
        .unwrap();
    let seqs: Vec<i64> = states.iter().map(|s| s.version_seq).collect();
    let mut expected = vec![bulk, expedited, instant];
    expected.sort_unstable();
    assert_eq!(seqs, expected);
    let keys: Vec<String> = ["bulk", "standard", "instant", "missing"]
        .iter()
        .map(|k| (*k).to_owned())
        .collect();
    let latest = store.restores_of_latest(&f.bucket.id, &keys).await.unwrap();
    let found: Vec<&str> = latest.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(found, ["bulk", "instant"]);
    assert!(store.restores_of_versions(&[]).await.unwrap().is_empty());
    assert!(
        store
            .restores_of_latest(&f.bucket.id, &[])
            .await
            .unwrap()
            .is_empty()
    );

    // Restore state goes with its version (delete, overwrite).
    f.delete("bulk", None).await;
    assert_eq!(store.get_restore(bulk).await.unwrap(), None);
    f.put("expedited").await;
    assert_eq!(store.get_restore(expedited).await.unwrap(), None);
    assert_eq!(store.restore_backlog().await.unwrap(), 1);

    // The built-in read-write role may restore, like the key role.
    let role = store.get_role("read-write").await.unwrap().unwrap();
    assert!(
        role.permissions
            .iter()
            .any(|p| p.action == "s3:RestoreObject")
    );
}
