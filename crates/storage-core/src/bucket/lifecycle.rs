//! Bucket lifecycle: rules that expire objects, clean up noncurrent versions
//! and abort abandoned multipart uploads.
//!
//! Semantics follow Amazon S3:
//!
//! * `Expiration { Days }` — a current version expires at the first midnight
//!   UTC at least `Days` after it was written; `Expiration { Date }` at that
//!   date. In an unversioned bucket the object is deleted; in a versioned one
//!   a delete marker is placed (the data stays as a noncurrent version).
//! * `ExpiredObjectDeleteMarker` — a delete marker with no other versions
//!   left is removed.
//! * `NoncurrentVersionExpiration { NoncurrentDays, NewerNoncurrentVersions }`
//!   — a version becomes noncurrent when a newer one is written; it is deleted
//!   permanently `NoncurrentDays` later, except for the newest
//!   `NewerNoncurrentVersions` noncurrent versions.
//! * `AbortIncompleteMultipartUpload { DaysAfterInitiation }`.
//! * `Transition { Days | Date, StorageClass }` — the current version moves
//!   to a colder storage class (see [`crate::storage_class`]); when several
//!   transitions are due, straight to the coldest. Objects never move to a
//!   warmer class.
//! * `NoncurrentVersionTransition { NoncurrentDays, NewerNoncurrentVersions,
//!   StorageClass }` — the same for noncurrent versions, keeping the newest
//!   `NewerNoncurrentVersions` noncurrent versions where they are.
//!
//! A transition changes the version's storage class in metadata; when the
//! class keeps its data on an external backend, the same transaction queues
//! a *tier move* that the tiering worker (`storage-cluster`) carries out.
//! Expiration wins over transition for the same version in one pass.
//!
//! A pass first *plans* (pure, see [`plan_key`]) and then executes each action
//! with an atomic precondition, so an object overwritten or a version
//! promoted after planning is never deleted by mistake. `dry_run` returns the
//! plan without changing anything.

use chrono::{DateTime, Duration, NaiveTime, Utc};
use serde::{Deserialize, Serialize};

use crate::errors::{Result, StorageError};
use crate::ports::{
    BucketConfigKind, DeleteObjectRequest, DeletePrecondition, TransitionVersion, VersionStart,
};
use crate::service::StorageCore;
use crate::storage_class::{self, StorageClasses};
use crate::types::{Bucket, RequestContext, Tag, UserId, VersionSummary};

pub const MAX_LIFECYCLE_RULES: usize = 1000;
const SCAN_PAGE: u32 = 1000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LifecycleConfiguration {
    pub rules: Vec<LifecycleRule>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LifecycleFilter {
    #[serde(default)]
    pub prefix: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<Tag>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_greater_than: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_less_than: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Expiration {
    Days(u32),
    Date(DateTime<Utc>),
    ExpiredObjectDeleteMarker,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoncurrentExpiration {
    pub days: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newer_noncurrent_versions: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LifecycleRule {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub enabled: bool,
    #[serde(default)]
    pub filter: LifecycleFilter,
    /// The rule used the legacy `<Prefix>` element instead of `<Filter>`;
    /// it is returned in the same form.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub legacy_prefix: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expiration: Option<Expiration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub noncurrent_expiration: Option<NoncurrentExpiration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abort_incomplete_multipart_days: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transitions: Vec<Transition>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub noncurrent_transitions: Vec<NoncurrentTransition>,
}

/// When a current version transitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransitionTime {
    /// `Days` after the version was written (rounded up to midnight UTC).
    Days(u32),
    /// From this midnight UTC on.
    Date(DateTime<Utc>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transition {
    pub when: TransitionTime,
    pub storage_class: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoncurrentTransition {
    pub days: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newer_noncurrent_versions: Option<u32>,
    pub storage_class: String,
}

/// AWS's bound on `NewerNoncurrentVersions`.
const MAX_NEWER_NONCURRENT: u32 = 100;

fn invalid(message: impl Into<String>) -> StorageError {
    StorageError::InvalidArgument(message.into())
}

/// A transition target: a known class that lifecycle may move objects to.
fn target_class(name: &str) -> Result<&'static storage_class::ClassInfo> {
    let info = storage_class::info(name)
        .ok_or_else(|| StorageError::MalformedXml(format!("unknown storage class {name:?}")))?;
    if !info.transition_target {
        return Err(invalid(format!(
            "'StorageClass' {name} is not a valid lifecycle transition target"
        )));
    }
    Ok(info)
}

/// Transitions of one rule in waterfall order: each colder class must come
/// later, and an infrequent-access class keeps objects at least 30 days
/// before the next one (S3's minimum storage duration there).
fn check_waterfall<T: Copy + PartialOrd>(
    mut steps: Vec<(&'static storage_class::ClassInfo, T)>,
    what: &str,
    later_by_30: impl Fn(T, T) -> bool,
) -> Result<()> {
    steps.sort_by_key(|(info, _)| info.rank);
    for pair in steps.windows(2) {
        let ((warm, a), (cold, b)) = (pair[0], pair[1]);
        if b <= a {
            return Err(invalid(format!(
                "'{what}' in the transition to StorageClass '{}' must be later than in the \
                 transition to StorageClass '{}'",
                cold.name, warm.name
            )));
        }
        if warm.min_transition_days >= 30 && !later_by_30(a, b) {
            return Err(invalid(format!(
                "'{what}' in the transition to StorageClass '{}' must be at least 30 days more \
                 than in the transition to StorageClass '{}'",
                cold.name, warm.name
            )));
        }
    }
    Ok(())
}

impl LifecycleConfiguration {
    pub fn validate(&self) -> Result<()> {
        if self.rules.is_empty() || self.rules.len() > MAX_LIFECYCLE_RULES {
            return Err(StorageError::MalformedXml(format!(
                "a lifecycle configuration must contain between 1 and {MAX_LIFECYCLE_RULES} rules"
            )));
        }
        let mut ids = std::collections::HashSet::new();
        for rule in &self.rules {
            if let Some(id) = &rule.id {
                if id.len() > 255 {
                    return Err(invalid("ID length should not exceed allowed limit of 255"));
                }
                if !ids.insert(id.as_str()) {
                    return Err(invalid(
                        "Rule ID must be unique. Found same ID for more than one rule",
                    ));
                }
            }
            rule.validate()?;
        }
        Ok(())
    }

    /// Every transition targets a class this node accepts
    /// (`InvalidStorageClass` otherwise).
    pub fn check_storage_classes(&self, classes: &StorageClasses) -> Result<()> {
        for rule in &self.rules {
            let targets = rule
                .transitions
                .iter()
                .map(|t| &t.storage_class)
                .chain(rule.noncurrent_transitions.iter().map(|t| &t.storage_class));
            for class in targets {
                classes.check(class)?;
            }
        }
        Ok(())
    }
}

impl LifecycleRule {
    fn validate_transitions(&self) -> Result<()> {
        let mut current: Vec<(&storage_class::ClassInfo, TransitionTime)> =
            Vec::with_capacity(self.transitions.len());
        for t in &self.transitions {
            let info = target_class(&t.storage_class)?;
            if current.iter().any(|(seen, _)| seen.name == info.name) {
                return Err(invalid(
                    "'StorageClass' must be different for 'Transition' actions in same 'Rule'",
                ));
            }
            match t.when {
                TransitionTime::Days(days) if days < info.min_transition_days => {
                    return Err(invalid(format!(
                        "'Days' in Transition action must be greater than or equal to {} for \
                         storageClass '{}'",
                        info.min_transition_days, info.name
                    )));
                }
                TransitionTime::Date(date) if date.time() != NaiveTime::MIN => {
                    return Err(invalid("'Date' must be at midnight GMT"));
                }
                _ => {}
            }
            current.push((info, t.when));
        }
        let by_days = current
            .iter()
            .any(|(_, w)| matches!(w, TransitionTime::Days(_)));
        let by_date = current
            .iter()
            .any(|(_, w)| matches!(w, TransitionTime::Date(_)));
        let mixed = (by_days && by_date)
            || (by_days && matches!(self.expiration, Some(Expiration::Date(_))))
            || (by_date && matches!(self.expiration, Some(Expiration::Days(_))));
        if mixed {
            return Err(invalid(
                "Found mixed 'Date' and 'Days' based Expiration and Transition actions in \
                 lifecycle rule",
            ));
        }
        if by_days {
            let steps = current
                .iter()
                .map(|(info, w)| match w {
                    TransitionTime::Days(d) => (*info, *d),
                    TransitionTime::Date(_) => unreachable!("not mixed"),
                })
                .collect::<Vec<_>>();
            check_waterfall(steps.clone(), "Days", |a: u32, b: u32| {
                b >= a.saturating_add(30)
            })?;
            if let Some(Expiration::Days(expire)) = self.expiration
                && steps.iter().any(|(_, d)| expire <= *d)
            {
                return Err(invalid(
                    "'Days' in the Expiration action must be greater than 'Days' in the \
                     Transition action",
                ));
            }
        } else if by_date {
            let steps = current
                .iter()
                .map(|(info, w)| match w {
                    TransitionTime::Date(d) => (*info, *d),
                    TransitionTime::Days(_) => unreachable!("not mixed"),
                })
                .collect::<Vec<_>>();
            check_waterfall(
                steps.clone(),
                "Date",
                |a: DateTime<Utc>, b: DateTime<Utc>| b >= a + Duration::days(30),
            )?;
            if let Some(Expiration::Date(expire)) = self.expiration
                && steps.iter().any(|(_, d)| expire <= *d)
            {
                return Err(invalid(
                    "'Date' in the Expiration action must be later than 'Date' in the \
                     Transition action",
                ));
            }
        }

        let mut noncurrent: Vec<(&storage_class::ClassInfo, u32)> =
            Vec::with_capacity(self.noncurrent_transitions.len());
        for t in &self.noncurrent_transitions {
            let info = target_class(&t.storage_class)?;
            if noncurrent.iter().any(|(seen, _)| seen.name == info.name) {
                return Err(invalid(
                    "'StorageClass' must be different for 'NoncurrentVersionTransition' actions \
                     in same 'Rule'",
                ));
            }
            if t.days < info.min_transition_days {
                return Err(invalid(format!(
                    "'NoncurrentDays' in NoncurrentVersionTransition action must be greater than \
                     or equal to {} for storageClass '{}'",
                    info.min_transition_days, info.name
                )));
            }
            if t.newer_noncurrent_versions
                .is_some_and(|n| n == 0 || n > MAX_NEWER_NONCURRENT)
            {
                return Err(invalid(format!(
                    "'NewerNoncurrentVersions' must be between 1 and {MAX_NEWER_NONCURRENT}"
                )));
            }
            noncurrent.push((info, t.days));
        }
        check_waterfall(noncurrent.clone(), "NoncurrentDays", |a: u32, b: u32| {
            b >= a.saturating_add(30)
        })?;
        if let Some(n) = &self.noncurrent_expiration
            && noncurrent.iter().any(|(_, d)| n.days <= *d)
        {
            return Err(invalid(
                "'NoncurrentDays' in the NoncurrentVersionExpiration action must be greater than \
                 'NoncurrentDays' in the NoncurrentVersionTransition action",
            ));
        }
        Ok(())
    }

    fn validate(&self) -> Result<()> {
        if self.expiration.is_none()
            && self.noncurrent_expiration.is_none()
            && self.abort_incomplete_multipart_days.is_none()
            && self.transitions.is_empty()
            && self.noncurrent_transitions.is_empty()
        {
            return Err(invalid(
                "At least one action needs to be specified in a rule",
            ));
        }
        let f = &self.filter;
        if let (Some(gt), Some(lt)) = (f.size_greater_than, f.size_less_than)
            && gt >= lt
        {
            return Err(invalid(
                "ObjectSizeGreaterThan must be less than ObjectSizeLessThan",
            ));
        }
        let mut keys = std::collections::HashSet::new();
        for tag in &f.tags {
            if !keys.insert(tag.key.as_str()) {
                return Err(invalid("Duplicate Tag Keys are not allowed."));
            }
        }
        let tagged =
            !f.tags.is_empty() || f.size_greater_than.is_some() || f.size_less_than.is_some();
        match &self.expiration {
            Some(Expiration::Days(0)) => {
                return Err(invalid(
                    "'Days' for Expiration action must be a positive integer",
                ));
            }
            Some(Expiration::Date(date)) if date.time() != NaiveTime::MIN => {
                return Err(invalid("'Date' must be at midnight GMT"));
            }
            Some(Expiration::ExpiredObjectDeleteMarker) if tagged => {
                return Err(invalid(
                    "ExpiredObjectDeleteMarker cannot be specified with object tags or size filters",
                ));
            }
            _ => {}
        }
        if self
            .noncurrent_expiration
            .as_ref()
            .is_some_and(|n| n.days == 0)
        {
            return Err(invalid(
                "'NoncurrentDays' for NoncurrentVersionExpiration action must be a positive integer",
            ));
        }
        if let Some(days) = self.abort_incomplete_multipart_days {
            if days == 0 {
                return Err(invalid(
                    "'DaysAfterInitiation' for AbortIncompleteMultipartUpload action must be a positive integer",
                ));
            }
            if tagged {
                return Err(invalid(
                    "AbortIncompleteMultipartUpload cannot be specified with object tags or size filters",
                ));
            }
        }
        self.validate_transitions()
    }

    /// Key and size filters (tags are checked separately: they need the
    /// full version record).
    fn matches_key_and_size(&self, key: &str, size: Option<u64>) -> bool {
        let f = &self.filter;
        key.starts_with(&f.prefix)
            && size.is_none_or(|size| {
                f.size_greater_than.is_none_or(|gt| size > gt)
                    && f.size_less_than.is_none_or(|lt| size < lt)
            })
    }

    fn matches_tags(&self, tags: &[Tag]) -> bool {
        self.filter.tags.iter().all(|want| {
            tags.iter()
                .any(|t| t.key == want.key && t.value == want.value)
        })
    }

    fn needs_tags(&self) -> bool {
        !self.filter.tags.is_empty()
    }
}

/// `time + days`, rounded up to the next midnight UTC (S3's rule).
pub fn due_after(time: DateTime<Utc>, days: u32) -> DateTime<Utc> {
    let target = time + Duration::days(i64::from(days));
    let midnight = target.date_naive().and_time(NaiveTime::MIN).and_utc();
    if midnight == target {
        target
    } else {
        midnight + Duration::days(1)
    }
}

/// One planned change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "action", rename_all = "kebab-case")]
pub enum LifecycleAction {
    /// Expire the current version (delete, or place a delete marker).
    ExpireCurrent {
        key: String,
        version_id: String,
        rule: Option<String>,
    },
    /// Permanently delete a noncurrent version.
    DeleteNoncurrent {
        key: String,
        version_id: String,
        rule: Option<String>,
    },
    /// Remove a delete marker that has no versions behind it.
    RemoveDeleteMarker {
        key: String,
        version_id: String,
        rule: Option<String>,
    },
    AbortUpload {
        key: String,
        upload_id: String,
        rule: Option<String>,
    },
    /// Move the current version to a colder storage class.
    TransitionCurrent {
        key: String,
        version_id: String,
        from_storage_class: String,
        storage_class: String,
        rule: Option<String>,
    },
    /// Move a noncurrent version to a colder storage class.
    TransitionNoncurrent {
        key: String,
        version_id: String,
        from_storage_class: String,
        storage_class: String,
        rule: Option<String>,
    },
}

/// A planned action plus what it must still find when it runs.
#[derive(Debug, Clone)]
struct Planned {
    action: LifecycleAction,
    precondition: DeletePrecondition,
}

/// Plan the actions for one key. `versions` are all versions and delete
/// markers of the key, newest first. `tags_of(version_id)` loads the tags
/// of a version (only called for rules with tag filters).
fn plan_key(
    rules: &[&LifecycleRule],
    versions: &[VersionSummary],
    now: DateTime<Utc>,
    tags_of: &mut impl FnMut(&str) -> Vec<Tag>,
) -> Vec<Planned> {
    let mut out = Vec::new();
    let Some(latest) = versions.first().filter(|v| v.is_latest) else {
        return out;
    };
    let key = &latest.key;
    let rule_id = |rule: &LifecycleRule| rule.id.clone();
    let mut tags_cache: std::collections::HashMap<String, Vec<Tag>> = Default::default();
    let mut tags = |version_id: &str| {
        tags_cache
            .entry(version_id.to_owned())
            .or_insert_with(|| tags_of(version_id))
            .clone()
    };
    let applies =
        |rule: &LifecycleRule, v: &VersionSummary, tags: &mut dyn FnMut(&str) -> Vec<Tag>| {
            let size = (!v.is_delete_marker).then_some(v.size);
            rule.matches_key_and_size(&v.key, size)
                && (!rule.needs_tags() || rule.matches_tags(&tags(&v.version_id)))
        };

    // Current version.
    if latest.is_delete_marker {
        let only_marker = versions.len() == 1;
        if only_marker
            && let Some(rule) = rules.iter().find(|r| {
                matches!(r.expiration, Some(Expiration::ExpiredObjectDeleteMarker))
                    && r.matches_key_and_size(key, None)
            })
        {
            out.push(Planned {
                action: LifecycleAction::RemoveDeleteMarker {
                    key: key.clone(),
                    version_id: latest.version_id.clone(),
                    rule: rule_id(rule),
                },
                precondition: DeletePrecondition::LatestSeq(latest.seq),
            });
        }
    } else if let Some(rule) = rules.iter().find(|r| {
        let due = match &r.expiration {
            Some(Expiration::Days(days)) => due_after(latest.last_modified, *days) <= now,
            Some(Expiration::Date(date)) => *date <= now,
            _ => false,
        };
        due && applies(r, latest, &mut tags)
    }) {
        out.push(Planned {
            action: LifecycleAction::ExpireCurrent {
                key: key.clone(),
                version_id: latest.version_id.clone(),
                rule: rule_id(rule),
            },
            precondition: DeletePrecondition::LatestSeq(latest.seq),
        });
    } else {
        // The coldest due transition that is colder than where it is now.
        let mut best: Option<(&LifecycleRule, &str)> = None;
        for rule in rules.iter().copied() {
            for t in &rule.transitions {
                let due = match t.when {
                    TransitionTime::Days(days) => due_after(latest.last_modified, days) <= now,
                    TransitionTime::Date(date) => date <= now,
                };
                if due
                    && colder(&t.storage_class, &latest.storage_class, best)
                    && applies(rule, latest, &mut tags)
                {
                    best = Some((rule, &t.storage_class));
                }
            }
        }
        if let Some((rule, class)) = best {
            out.push(Planned {
                action: LifecycleAction::TransitionCurrent {
                    key: key.clone(),
                    version_id: latest.version_id.clone(),
                    from_storage_class: latest.storage_class.clone(),
                    storage_class: class.to_owned(),
                    rule: rule_id(rule),
                },
                precondition: DeletePrecondition::None,
            });
        }
    }

    // Noncurrent versions: each became noncurrent when its successor (the
    // next newer version) was written.
    for (index, version) in versions.iter().enumerate().skip(1) {
        let noncurrent_since = versions[index - 1].last_modified;
        // Newer noncurrent versions of this one (index 1 is the newest).
        let newer_noncurrent = (index - 1) as u32;
        let rule = rules.iter().find(|r| {
            r.noncurrent_expiration.as_ref().is_some_and(|n| {
                due_after(noncurrent_since, n.days) <= now
                    && n.newer_noncurrent_versions
                        .is_none_or(|keep| newer_noncurrent >= keep)
            }) && applies(r, version, &mut tags)
        });
        if let Some(rule) = rule {
            out.push(Planned {
                action: LifecycleAction::DeleteNoncurrent {
                    key: key.clone(),
                    version_id: version.version_id.clone(),
                    rule: rule_id(rule),
                },
                precondition: DeletePrecondition::NotLatest,
            });
            continue;
        }
        if version.is_delete_marker {
            continue;
        }
        let mut best: Option<(&LifecycleRule, &str)> = None;
        for rule in rules.iter().copied() {
            for t in &rule.noncurrent_transitions {
                let due = due_after(noncurrent_since, t.days) <= now
                    && t.newer_noncurrent_versions
                        .is_none_or(|keep| newer_noncurrent >= keep);
                if due
                    && colder(&t.storage_class, &version.storage_class, best)
                    && applies(rule, version, &mut tags)
                {
                    best = Some((rule, &t.storage_class));
                }
            }
        }
        if let Some((rule, class)) = best {
            out.push(Planned {
                action: LifecycleAction::TransitionNoncurrent {
                    key: key.clone(),
                    version_id: version.version_id.clone(),
                    from_storage_class: version.storage_class.clone(),
                    storage_class: class.to_owned(),
                    rule: rule_id(rule),
                },
                precondition: DeletePrecondition::None,
            });
        }
    }
    out
}

/// `target` is colder than the version's `current` class and than the best
/// candidate found so far.
fn colder(target: &str, current: &str, best: Option<(&LifecycleRule, &str)>) -> bool {
    let rank = storage_class::rank(target);
    rank > storage_class::rank(current) && best.is_none_or(|(_, b)| rank > storage_class::rank(b))
}

/// What a lifecycle pass did (or, for a dry run, would do).
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LifecycleReport {
    pub bucket: String,
    pub dry_run: bool,
    pub expired: u64,
    pub noncurrent_deleted: u64,
    pub delete_markers_removed: u64,
    pub uploads_aborted: u64,
    /// Current versions moved to a colder storage class.
    pub transitioned: u64,
    /// Noncurrent versions moved to a colder storage class.
    pub noncurrent_transitioned: u64,
    /// Actions skipped because the object changed since planning (or the
    /// target storage class is no longer configured).
    pub skipped: u64,
    /// The pass stopped at `max_actions`; the next pass continues.
    pub truncated: bool,
    /// The planned actions (dry runs only).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<LifecycleAction>,
}

impl LifecycleReport {
    /// Objects, versions and uploads changed (or, for a dry run, to change).
    pub fn changes(&self) -> u64 {
        self.expired
            + self.noncurrent_deleted
            + self.delete_markers_removed
            + self.uploads_aborted
            + self.transitioned
            + self.noncurrent_transitioned
    }
}

/// Lifecycle runs as the bucket owner's tenant, under a fixed system user.
pub const LIFECYCLE_USER: &str = "usr_lifecycle";

impl StorageCore {
    pub async fn get_bucket_lifecycle(
        &self,
        ctx: &RequestContext,
        name: &str,
    ) -> Result<Option<LifecycleConfiguration>> {
        let bucket = self.bucket_for(ctx, name).await?;
        self.lifecycle_of(&bucket).await
    }

    pub async fn put_bucket_lifecycle(
        &self,
        ctx: &RequestContext,
        name: &str,
        config: &LifecycleConfiguration,
    ) -> Result<()> {
        config.validate()?;
        config.check_storage_classes(&self.limits.storage_classes)?;
        let bucket = self.bucket_for(ctx, name).await?;
        let document = serde_json::to_string(config)
            .map_err(|e| StorageError::internal(format!("cannot encode lifecycle: {e}")))?;
        self.meta
            .put_bucket_config(&bucket.id, BucketConfigKind::Lifecycle, &document)
            .await?;
        tracing::info!(
            bucket = name,
            rules = config.rules.len(),
            "bucket lifecycle configured"
        );
        Ok(())
    }

    pub async fn delete_bucket_lifecycle(&self, ctx: &RequestContext, name: &str) -> Result<()> {
        let bucket = self.bucket_for(ctx, name).await?;
        self.meta
            .delete_bucket_config(&bucket.id, BucketConfigKind::Lifecycle)
            .await?;
        Ok(())
    }

    async fn lifecycle_of(&self, bucket: &Bucket) -> Result<Option<LifecycleConfiguration>> {
        let Some(document) = self
            .meta
            .get_bucket_config(&bucket.id, BucketConfigKind::Lifecycle)
            .await?
        else {
            return Ok(None);
        };
        serde_json::from_str(&document).map(Some).map_err(|e| {
            StorageError::internal(format!(
                "stored lifecycle of bucket {} is unreadable: {e}",
                bucket.name
            ))
        })
    }

    /// Apply (or, with `dry_run`, plan) the lifecycle of one bucket as of
    /// `now`, performing at most `max_actions` changes.
    pub async fn run_lifecycle(
        &self,
        bucket: &Bucket,
        now: DateTime<Utc>,
        dry_run: bool,
        max_actions: usize,
    ) -> Result<LifecycleReport> {
        let mut report = LifecycleReport {
            bucket: bucket.name.clone(),
            dry_run,
            ..Default::default()
        };
        let Some(config) = self.lifecycle_of(bucket).await? else {
            return Ok(report);
        };
        let rules: Vec<&LifecycleRule> = config.rules.iter().filter(|r| r.enabled).collect();
        if rules.is_empty() {
            return Ok(report);
        }
        let ctx = RequestContext {
            tenant_id: bucket.tenant_id.clone(),
            user_id: UserId::from_raw(LIFECYCLE_USER),
            access_key_id: None,
            request_id: format!("lifecycle-{}", now.timestamp()),
        };
        let mut budget = max_actions;

        // Objects and versions, one key at a time.
        let versions_rules: Vec<&LifecycleRule> = rules
            .iter()
            .copied()
            .filter(|r| {
                r.expiration.is_some()
                    || r.noncurrent_expiration.is_some()
                    || !r.transitions.is_empty()
                    || !r.noncurrent_transitions.is_empty()
            })
            .collect();
        if !versions_rules.is_empty() {
            let mut start = VersionStart {
                key: String::new(),
                after_seq: None,
                inclusive_key: true,
            };
            let mut group: Vec<VersionSummary> = Vec::new();
            'scan: loop {
                let page = self
                    .meta
                    .scan_versions(&bucket.id, &start, None, SCAN_PAGE)
                    .await?;
                let exhausted = (page.len() as u32) < SCAN_PAGE;
                if let Some(last) = page.last() {
                    start = VersionStart {
                        key: last.key.clone(),
                        after_seq: Some(last.seq),
                        inclusive_key: false,
                    };
                }
                for version in page {
                    if group.first().is_some_and(|g| g.key != version.key) {
                        let versions = std::mem::take(&mut group);
                        if !self
                            .apply_key(
                                bucket,
                                &ctx,
                                &versions_rules,
                                &versions,
                                now,
                                dry_run,
                                &mut budget,
                                &mut report,
                            )
                            .await?
                        {
                            break 'scan;
                        }
                    }
                    group.push(version);
                }
                if exhausted {
                    if !group.is_empty() {
                        let versions = std::mem::take(&mut group);
                        self.apply_key(
                            bucket,
                            &ctx,
                            &versions_rules,
                            &versions,
                            now,
                            dry_run,
                            &mut budget,
                            &mut report,
                        )
                        .await?;
                    }
                    break;
                }
            }
        }

        // Abandoned multipart uploads.
        let upload_rules: Vec<&LifecycleRule> = rules
            .iter()
            .copied()
            .filter(|r| r.abort_incomplete_multipart_days.is_some())
            .collect();
        if !upload_rules.is_empty() && !report.truncated {
            let mut after: Option<(String, String)> = None;
            'uploads: loop {
                let page = self
                    .meta
                    .list_uploads(
                        &bucket.id,
                        "",
                        after.as_ref().map(|(k, _)| k.as_str()),
                        after.as_ref().map(|(_, u)| u.as_str()),
                        SCAN_PAGE,
                    )
                    .await?;
                let exhausted = (page.len() as u32) < SCAN_PAGE;
                for upload in &page {
                    let rule = upload_rules.iter().find(|r| {
                        r.matches_key_and_size(&upload.key, None)
                            && r.abort_incomplete_multipart_days
                                .is_some_and(|days| due_after(upload.initiated, days) <= now)
                    });
                    let Some(rule) = rule else { continue };
                    if budget == 0 {
                        report.truncated = true;
                        break 'uploads;
                    }
                    budget -= 1;
                    let action = LifecycleAction::AbortUpload {
                        key: upload.key.clone(),
                        upload_id: upload.upload_id.clone(),
                        rule: rule.id.clone(),
                    };
                    if dry_run {
                        report.uploads_aborted += 1;
                        report.actions.push(action);
                    } else if self.meta.abort_upload(&upload.upload_id).await? {
                        report.uploads_aborted += 1;
                    } else {
                        report.skipped += 1;
                    }
                }
                match page.last() {
                    Some(last) if !exhausted => {
                        after = Some((last.key.clone(), last.upload_id.clone()));
                    }
                    _ => break,
                }
            }
        }

        if !dry_run && report.changes() > 0 {
            tracing::info!(?report, "lifecycle pass");
        }
        Ok(report)
    }

    /// Plan and apply the actions of one key. Returns `false` when the
    /// action budget is exhausted.
    #[allow(clippy::too_many_arguments)]
    async fn apply_key(
        &self,
        bucket: &Bucket,
        ctx: &RequestContext,
        rules: &[&LifecycleRule],
        versions: &[VersionSummary],
        now: DateTime<Utc>,
        dry_run: bool,
        budget: &mut usize,
        report: &mut LifecycleReport,
    ) -> Result<bool> {
        // Tag filters need the full version record; load lazily.
        let mut loaded: Vec<(String, Vec<Tag>)> = Vec::new();
        if rules.iter().any(|r| r.needs_tags()) {
            for v in versions.iter().filter(|v| !v.is_delete_marker) {
                let tags = self
                    .meta
                    .get_version(&bucket.id, &v.key, Some(&v.version_id))
                    .await?
                    .map(|full| full.tags)
                    .unwrap_or_default();
                loaded.push((v.version_id.clone(), tags));
            }
        }
        let mut tags_of = |version_id: &str| {
            loaded
                .iter()
                .find(|(id, _)| id == version_id)
                .map(|(_, t)| t.clone())
                .unwrap_or_default()
        };
        for planned in plan_key(rules, versions, now, &mut tags_of) {
            if *budget == 0 {
                report.truncated = true;
                return Ok(false);
            }
            *budget -= 1;
            if let LifecycleAction::TransitionCurrent {
                key,
                version_id,
                from_storage_class,
                storage_class,
                ..
            }
            | LifecycleAction::TransitionNoncurrent {
                key,
                version_id,
                from_storage_class,
                storage_class,
                ..
            } = &planned.action
            {
                let current = matches!(planned.action, LifecycleAction::TransitionCurrent { .. });
                let counter = if current {
                    &mut report.transitioned
                } else {
                    &mut report.noncurrent_transitioned
                };
                if dry_run {
                    *counter += 1;
                    report.actions.push(planned.action.clone());
                    continue;
                }
                let classes = &self.limits.storage_classes;
                if !classes.accepts(storage_class) {
                    tracing::warn!(bucket = %bucket.name, storage_class,
                        "lifecycle transition skipped: the storage class is not configured");
                    report.skipped += 1;
                    continue;
                }
                let applied = self
                    .meta
                    .transition_version(&TransitionVersion {
                        bucket_id: bucket.id.clone(),
                        key: key.clone(),
                        version_id: version_id.clone(),
                        from_class: from_storage_class.clone(),
                        to_class: storage_class.clone(),
                        tier_move: classes.backend(storage_class).is_some(),
                    })
                    .await?;
                if applied {
                    *counter += 1;
                } else {
                    report.skipped += 1;
                }
                continue;
            }
            let (key, version_id, counter) = match &planned.action {
                LifecycleAction::ExpireCurrent { key, .. } => (key, None, &mut report.expired),
                LifecycleAction::DeleteNoncurrent {
                    key, version_id, ..
                } => (key, Some(version_id), &mut report.noncurrent_deleted),
                LifecycleAction::RemoveDeleteMarker {
                    key, version_id, ..
                } => (key, Some(version_id), &mut report.delete_markers_removed),
                LifecycleAction::AbortUpload { .. }
                | LifecycleAction::TransitionCurrent { .. }
                | LifecycleAction::TransitionNoncurrent { .. } => {
                    unreachable!("uploads are planned separately, transitions handled above")
                }
            };
            if dry_run {
                *counter += 1;
                report.actions.push(planned.action.clone());
                continue;
            }
            let result = self
                .meta
                .delete_object(DeleteObjectRequest {
                    tenant_id: ctx.tenant_id.clone(),
                    bucket_id: bucket.id.clone(),
                    bucket_name: bucket.name.clone(),
                    key: key.clone(),
                    version_id: version_id.cloned(),
                    precondition: planned.precondition,
                })
                .await;
            match result {
                Ok(_) => *counter += 1,
                // Changed since planning: leave it for the next pass.
                Err(StorageError::PreconditionFailed) => report.skipped += 1,
                Err(err) => return Err(err),
            }
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(ts: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(ts).unwrap().into()
    }

    fn version(
        key: &str,
        seq: i64,
        latest: bool,
        marker: bool,
        size: u64,
        ts: &str,
    ) -> VersionSummary {
        VersionSummary {
            key: key.into(),
            version_id: format!("v{seq}"),
            seq,
            is_latest: latest,
            is_delete_marker: marker,
            size,
            etag: String::new(),
            last_modified: at(ts),
            storage_class: "STANDARD".into(),
        }
    }

    fn rule(prefix: &str) -> LifecycleRule {
        LifecycleRule {
            id: Some(format!("r-{prefix}")),
            enabled: true,
            filter: LifecycleFilter {
                prefix: prefix.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn no_tags(_: &str) -> Vec<Tag> {
        Vec::new()
    }

    fn actions(
        rules: &[&LifecycleRule],
        versions: &[VersionSummary],
        now: &str,
    ) -> Vec<LifecycleAction> {
        plan_key(rules, versions, at(now), &mut no_tags)
            .into_iter()
            .map(|p| p.action)
            .collect()
    }

    #[test]
    fn due_dates_round_up_to_midnight() {
        assert_eq!(
            due_after(at("2026-11-27T10:30:00Z"), 1),
            at("2026-11-29T00:00:00Z")
        );
        assert_eq!(
            due_after(at("2026-11-27T00:00:00Z"), 1),
            at("2026-11-28T00:00:00Z")
        );
        assert_eq!(
            due_after(at("2026-11-27T23:59:59Z"), 30),
            at("2026-12-28T00:00:00Z")
        );
    }

    #[test]
    fn current_versions_expire_after_days() {
        let mut stories = rule("stories/");
        stories.expiration = Some(Expiration::Days(1));
        let v = [version(
            "stories/a.jpg",
            7,
            true,
            false,
            10,
            "2026-11-27T10:00:00Z",
        )];
        assert!(actions(&[&stories], &v, "2026-11-28T23:59:59Z").is_empty());
        assert_eq!(
            actions(&[&stories], &v, "2026-11-29T00:00:00Z"),
            [LifecycleAction::ExpireCurrent {
                key: "stories/a.jpg".into(),
                version_id: "v7".into(),
                rule: Some("r-stories/".into())
            }]
        );
        let other = [version(
            "posts/a.jpg",
            7,
            true,
            false,
            10,
            "2020-01-01T00:00:00Z",
        )];
        assert!(actions(&[&stories], &other, "2026-11-29T00:00:00Z").is_empty());
        // Disabled-by-date rules and size filters.
        let mut big = rule("");
        big.expiration = Some(Expiration::Date(at("2026-12-01T00:00:00Z")));
        big.filter.size_greater_than = Some(100);
        let small = [version("x", 1, true, false, 50, "2020-01-01T00:00:00Z")];
        let large = [version("x", 1, true, false, 500, "2020-01-01T00:00:00Z")];
        assert!(actions(&[&big], &large, "2026-11-30T00:00:00Z").is_empty());
        assert_eq!(actions(&[&big], &large, "2026-12-01T00:00:00Z").len(), 1);
        assert!(actions(&[&big], &small, "2026-12-01T00:00:00Z").is_empty());
    }

    #[test]
    fn noncurrent_versions_and_markers() {
        let mut history = rule("");
        history.noncurrent_expiration = Some(NoncurrentExpiration {
            days: 1,
            newer_noncurrent_versions: Some(1),
        });
        let mut markers = rule("");
        markers.id = Some("markers".into());
        markers.expiration = Some(Expiration::ExpiredObjectDeleteMarker);

        // v4 current, v3 noncurrent since v4 (Nov 20), v2 since Nov 10, v1 since Nov 5.
        let v = [
            version("k", 4, true, false, 1, "2026-11-20T00:00:00Z"),
            version("k", 3, false, false, 1, "2026-11-10T00:00:00Z"),
            version("k", 2, false, false, 1, "2026-11-05T00:00:00Z"),
            version("k", 1, false, false, 1, "2026-11-01T00:00:00Z"),
        ];
        let planned = actions(&[&history, &markers], &v, "2026-11-27T00:00:00Z");
        // v3 is the one newer noncurrent version that is kept.
        let ids: Vec<_> = planned
            .iter()
            .map(|a| match a {
                LifecycleAction::DeleteNoncurrent { version_id, .. } => version_id.as_str(),
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        assert_eq!(ids, ["v2", "v1"]);

        // A lone delete marker goes; one with history stays.
        let lone = [version("gone", 9, true, true, 0, "2026-11-01T00:00:00Z")];
        assert!(matches!(
            actions(&[&markers], &lone, "2026-11-27T00:00:00Z")[..],
            [LifecycleAction::RemoveDeleteMarker { .. }]
        ));
        let with_history = [
            version("gone", 9, true, true, 0, "2026-11-01T00:00:00Z"),
            version("gone", 8, false, false, 5, "2026-10-01T00:00:00Z"),
        ];
        assert!(actions(&[&markers], &with_history, "2026-11-27T00:00:00Z").is_empty());
    }

    #[test]
    fn tag_filters_use_the_version_tags() {
        let mut temp = rule("");
        temp.expiration = Some(Expiration::Days(1));
        temp.filter.tags = vec![Tag {
            key: "kind".into(),
            value: "temp".into(),
        }];
        let v = [version("k", 1, true, false, 1, "2026-11-01T00:00:00Z")];
        let mut tagged = |_: &str| {
            vec![Tag {
                key: "kind".into(),
                value: "temp".into(),
            }]
        };
        assert_eq!(
            plan_key(&[&temp], &v, at("2026-11-27T00:00:00Z"), &mut tagged).len(),
            1
        );
        assert!(actions(&[&temp], &v, "2026-11-27T00:00:00Z").is_empty());
    }

    #[test]
    fn validation() {
        let mut ok = rule("x/");
        ok.expiration = Some(Expiration::Days(1));
        LifecycleConfiguration {
            rules: vec![ok.clone()],
        }
        .validate()
        .unwrap();

        let no_action = rule("x/");
        let mut zero = rule("x/");
        zero.expiration = Some(Expiration::Days(0));
        let mut not_midnight = rule("x/");
        not_midnight.expiration = Some(Expiration::Date(at("2026-12-01T10:00:00Z")));
        let mut marker_with_tags = rule("x/");
        marker_with_tags.expiration = Some(Expiration::ExpiredObjectDeleteMarker);
        marker_with_tags.filter.tags = vec![Tag {
            key: "a".into(),
            value: "b".into(),
        }];
        let mut bad_sizes = ok.clone();
        bad_sizes.filter.size_greater_than = Some(10);
        bad_sizes.filter.size_less_than = Some(10);
        let mut abort_with_size = rule("x/");
        abort_with_size.abort_incomplete_multipart_days = Some(1);
        abort_with_size.filter.size_less_than = Some(10);
        for bad in [
            no_action,
            zero,
            not_midnight,
            marker_with_tags,
            bad_sizes,
            abort_with_size,
        ] {
            assert!(
                LifecycleConfiguration {
                    rules: vec![bad.clone()]
                }
                .validate()
                .is_err(),
                "{bad:?}"
            );
        }
        assert!(LifecycleConfiguration { rules: vec![] }.validate().is_err());
        assert!(
            LifecycleConfiguration {
                rules: vec![ok.clone(), ok]
            }
            .validate()
            .is_err(),
            "duplicate ids"
        );
    }

    fn classed(mut v: VersionSummary, class: &str) -> VersionSummary {
        v.storage_class = class.into();
        v
    }

    fn days(days: u32, class: &str) -> Transition {
        Transition {
            when: TransitionTime::Days(days),
            storage_class: class.into(),
        }
    }

    fn targets(planned: &[LifecycleAction]) -> Vec<(String, String)> {
        planned
            .iter()
            .map(|a| match a {
                LifecycleAction::TransitionCurrent {
                    version_id,
                    storage_class,
                    ..
                }
                | LifecycleAction::TransitionNoncurrent {
                    version_id,
                    storage_class,
                    ..
                } => (version_id.clone(), storage_class.clone()),
                other => (format!("{other:?}"), String::new()),
            })
            .collect()
    }

    #[test]
    fn transitions_move_down_the_waterfall_only() {
        let mut tiers = rule("logs/");
        tiers.transitions = vec![days(30, "STANDARD_IA"), days(90, "GLACIER")];
        let v = |class: &str| {
            [classed(
                version("logs/a", 3, true, false, 10, "2026-01-01T10:00:00Z"),
                class,
            )]
        };
        let fresh = v("STANDARD");
        assert!(actions(&[&tiers], &fresh, "2026-01-31T23:59:59Z").is_empty());
        assert_eq!(
            actions(&[&tiers], &fresh, "2026-02-01T00:00:00Z"),
            [LifecycleAction::TransitionCurrent {
                key: "logs/a".into(),
                version_id: "v3".into(),
                from_storage_class: "STANDARD".into(),
                storage_class: "STANDARD_IA".into(),
                rule: Some("r-logs/".into()),
            }]
        );
        // Missed passes go straight to the coldest due class.
        assert_eq!(
            targets(&actions(&[&tiers], &fresh, "2026-06-01T00:00:00Z")),
            [("v3".into(), "GLACIER".into())]
        );
        assert_eq!(
            targets(&actions(
                &[&tiers],
                &v("STANDARD_IA"),
                "2026-06-01T00:00:00Z"
            )),
            [("v3".into(), "GLACIER".into())]
        );
        // Never back up the waterfall, nor sideways.
        assert!(actions(&[&tiers], &v("GLACIER"), "2026-06-01T00:00:00Z").is_empty());
        assert!(actions(&[&tiers], &v("DEEP_ARCHIVE"), "2026-06-01T00:00:00Z").is_empty());
        // Delete markers and other prefixes are left alone.
        let marker = [version("logs/a", 4, true, true, 0, "2026-01-01T00:00:00Z")];
        assert!(actions(&[&tiers], &marker, "2026-06-01T00:00:00Z").is_empty());
        let other = [version("img/a", 1, true, false, 10, "2026-01-01T00:00:00Z")];
        assert!(actions(&[&tiers], &other, "2026-06-01T00:00:00Z").is_empty());
        // Expiration wins over a transition due at the same time.
        let mut expiring = tiers.clone();
        expiring.expiration = Some(Expiration::Days(120));
        assert!(matches!(
            actions(&[&expiring], &fresh, "2026-06-01T00:00:00Z")[..],
            [LifecycleAction::ExpireCurrent { .. }]
        ));
        // Dates, and the coldest class across rules.
        let mut dated = rule("");
        dated.id = Some("dated".into());
        dated.transitions = vec![Transition {
            when: TransitionTime::Date(at("2026-03-01T00:00:00Z")),
            storage_class: "DEEP_ARCHIVE".into(),
        }];
        assert_eq!(
            targets(&actions(&[&tiers, &dated], &fresh, "2026-02-15T00:00:00Z")),
            [("v3".into(), "STANDARD_IA".into())]
        );
        assert_eq!(
            targets(&actions(&[&tiers, &dated], &fresh, "2026-03-01T00:00:00Z")),
            [("v3".into(), "DEEP_ARCHIVE".into())]
        );
        // Size filters apply.
        let mut big = tiers.clone();
        big.filter.size_greater_than = Some(100);
        assert!(actions(&[&big], &fresh, "2026-06-01T00:00:00Z").is_empty());
    }

    #[test]
    fn noncurrent_transitions_keep_the_newest() {
        let mut history = rule("");
        history.noncurrent_transitions = vec![NoncurrentTransition {
            days: 30,
            newer_noncurrent_versions: Some(1),
            storage_class: "GLACIER".into(),
        }];
        history.noncurrent_expiration = Some(NoncurrentExpiration {
            days: 300,
            newer_noncurrent_versions: None,
        });
        // v4 current; v3 noncurrent since 2026-03-01, v2 since 02-01, v1 since 01-15.
        let v = [
            version("k", 4, true, false, 1, "2026-03-01T00:00:00Z"),
            version("k", 3, false, false, 1, "2026-02-01T00:00:00Z"),
            classed(
                version("k", 2, false, false, 1, "2026-01-15T00:00:00Z"),
                "STANDARD",
            ),
            classed(
                version("k", 1, false, false, 1, "2026-01-10T00:00:00Z"),
                "GLACIER",
            ),
            version("k", 0, false, true, 0, "2024-01-01T00:00:00Z"),
        ];
        // At 2026-04-15: v3 is the kept newest noncurrent, v2 is due (30
        // days after 02-01), v1 is already GLACIER, the marker never moves.
        assert_eq!(
            targets(&actions(&[&history], &v, "2026-04-15T00:00:00Z")),
            [("v2".into(), "GLACIER".into())]
        );
        // Much later, expiration wins.
        let late = actions(&[&history], &v, "2027-06-01T00:00:00Z");
        assert!(
            late.iter()
                .all(|a| matches!(a, LifecycleAction::DeleteNoncurrent { .. })),
            "{late:?}"
        );
    }

    #[test]
    fn transition_validation_follows_s3() {
        let config = |rule: LifecycleRule| LifecycleConfiguration { rules: vec![rule] };
        let with = |transitions: Vec<Transition>, expiration: Option<Expiration>| {
            let mut r = rule("x/");
            r.transitions = transitions;
            r.expiration = expiration;
            config(r)
        };
        for good in [
            with(vec![days(0, "GLACIER")], None),
            with(vec![days(30, "STANDARD_IA"), days(60, "GLACIER")], None),
            with(
                vec![days(90, "DEEP_ARCHIVE"), days(1, "INTELLIGENT_TIERING")],
                Some(Expiration::Days(365)),
            ),
            with(
                vec![Transition {
                    when: TransitionTime::Date(at("2027-01-01T00:00:00Z")),
                    storage_class: "GLACIER_IR".into(),
                }],
                Some(Expiration::Date(at("2028-01-01T00:00:00Z"))),
            ),
        ] {
            good.validate().unwrap();
        }
        let invalid_argument = |c: LifecycleConfiguration| {
            assert!(
                matches!(c.validate(), Err(StorageError::InvalidArgument(_))),
                "{c:?}"
            );
        };
        // Minimum days for infrequent access.
        invalid_argument(with(vec![days(29, "STANDARD_IA")], None));
        invalid_argument(with(vec![days(10, "ONEZONE_IA")], None));
        // Not a transition target.
        invalid_argument(with(vec![days(10, "STANDARD")], None));
        invalid_argument(with(vec![days(10, "REDUCED_REDUNDANCY")], None));
        // One transition per class.
        invalid_argument(with(vec![days(1, "GLACIER"), days(5, "GLACIER")], None));
        // Colder classes come later; infrequent access lasts 30 days.
        invalid_argument(with(
            vec![days(60, "STANDARD_IA"), days(30, "GLACIER")],
            None,
        ));
        invalid_argument(with(
            vec![days(30, "STANDARD_IA"), days(45, "GLACIER")],
            None,
        ));
        invalid_argument(with(vec![days(5, "GLACIER_IR"), days(5, "GLACIER")], None));
        // Expiration after every transition, and no mixing Days and Date.
        invalid_argument(with(vec![days(30, "GLACIER")], Some(Expiration::Days(30))));
        invalid_argument(with(
            vec![days(30, "GLACIER")],
            Some(Expiration::Date(at("2027-01-01T00:00:00Z"))),
        ));
        invalid_argument(with(
            vec![
                days(30, "GLACIER"),
                Transition {
                    when: TransitionTime::Date(at("2027-01-01T00:00:00Z")),
                    storage_class: "DEEP_ARCHIVE".into(),
                },
            ],
            None,
        ));
        invalid_argument(with(
            vec![Transition {
                when: TransitionTime::Date(at("2027-01-01T12:00:00Z")),
                storage_class: "GLACIER".into(),
            }],
            None,
        ));
        // Unknown classes are malformed documents.
        assert!(matches!(
            with(vec![days(1, "COLD")], None).validate(),
            Err(StorageError::MalformedXml(_))
        ));

        let noncurrent = |t: Vec<NoncurrentTransition>, expire: Option<u32>| {
            let mut r = rule("x/");
            r.noncurrent_transitions = t;
            r.noncurrent_expiration = expire.map(|days| NoncurrentExpiration {
                days,
                newer_noncurrent_versions: None,
            });
            config(r)
        };
        let nt = |days: u32, keep: Option<u32>, class: &str| NoncurrentTransition {
            days,
            newer_noncurrent_versions: keep,
            storage_class: class.into(),
        };
        noncurrent(
            vec![nt(30, Some(3), "STANDARD_IA"), nt(60, None, "GLACIER")],
            Some(90),
        )
        .validate()
        .unwrap();
        invalid_argument(noncurrent(vec![nt(10, None, "STANDARD_IA")], None));
        invalid_argument(noncurrent(vec![nt(10, Some(0), "GLACIER")], None));
        invalid_argument(noncurrent(vec![nt(10, Some(101), "GLACIER")], None));
        invalid_argument(noncurrent(vec![nt(10, None, "GLACIER")], Some(10)));
        invalid_argument(noncurrent(
            vec![nt(10, None, "DEEP_ARCHIVE"), nt(20, None, "GLACIER")],
            None,
        ));

        // A valid document still needs every class configured.
        let tiered = with(vec![days(30, "GLACIER")], None);
        tiered
            .check_storage_classes(&StorageClasses::default())
            .unwrap();
        assert!(matches!(
            tiered.check_storage_classes(&StorageClasses::standard_only()),
            Err(StorageError::InvalidStorageClass(_))
        ));
        // Stored documents without transitions still read.
        let stored: LifecycleRule =
            serde_json::from_str(r#"{"enabled":true,"expiration":{"days":3}}"#).unwrap();
        assert!(stored.transitions.is_empty() && stored.noncurrent_transitions.is_empty());
    }
}
