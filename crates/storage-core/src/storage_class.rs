//! S3 storage classes and the tiers that hold their data.
//!
//! `STANDARD` always lives on this node or cluster. Every other class is
//! accepted only when it is configured, and is then either *local* (a
//! label: the data stays where `STANDARD` data lives) or mapped to an
//! external backend of the backend registry (Portable Objects): objects of
//! that class — written in it, copied into it or moved there by a
//! lifecycle transition — have their data moved to the backend by the
//! tiering worker, and are read back from it transparently.
//!
//! The *archive* classes (`GLACIER`, `DEEP_ARCHIVE`) accept `RestoreObject`.
//! By default they read instantly like every other class and a restore
//! completes at once; classes the operator lists as *restore required*
//! behave like Amazon S3's: their objects are readable only while a
//! restore is valid (see [`crate::restore`]).
//!
//! The classes form Amazon S3's transition waterfall: lifecycle rules only
//! ever move an object to a *colder* class (higher [`rank`]).

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use crate::errors::{Result, StorageError};

pub const STANDARD: &str = "STANDARD";

/// A known storage class.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClassInfo {
    pub name: &'static str,
    /// Position in the transition waterfall (0 = hottest).
    pub rank: u8,
    /// A lifecycle rule may transition objects to this class.
    pub transition_target: bool,
    /// Minimum `Days` / `NoncurrentDays` of a transition to this class.
    pub min_transition_days: u32,
}

const fn class(
    name: &'static str,
    rank: u8,
    transition_target: bool,
    min_transition_days: u32,
) -> ClassInfo {
    ClassInfo {
        name,
        rank,
        transition_target,
        min_transition_days,
    }
}

/// Every class Jafari understands, hottest first (S3's waterfall:
/// Standard → Standard-IA → Intelligent-Tiering → One Zone-IA → Glacier
/// Instant Retrieval → Glacier Flexible Retrieval → Glacier Deep Archive).
pub const KNOWN: &[ClassInfo] = &[
    class(STANDARD, 0, false, 0),
    class("REDUCED_REDUNDANCY", 0, false, 0),
    class("STANDARD_IA", 1, true, 30),
    class("INTELLIGENT_TIERING", 2, true, 0),
    class("ONEZONE_IA", 3, true, 30),
    class("GLACIER_IR", 4, true, 0),
    class("GLACIER", 5, true, 0),
    class("DEEP_ARCHIVE", 6, true, 0),
];

pub fn info(name: &str) -> Option<&'static ClassInfo> {
    KNOWN.iter().find(|c| c.name == name)
}

pub fn is_known(name: &str) -> bool {
    info(name).is_some()
}

/// Waterfall rank; unknown (legacy) classes count as the hottest.
pub fn rank(name: &str) -> u8 {
    info(name).map_or(0, |c| c.rank)
}

/// Archive classes: the ones Amazon S3 restores with `RestoreObject`
/// (`GLACIER_IR` is instant retrieval and refuses a restore, as in S3).
pub const ARCHIVE: &[&str] = &["GLACIER", "DEEP_ARCHIVE"];

pub fn is_archive(name: &str) -> bool {
    ARCHIVE.contains(&name)
}

/// Where the data of a class lives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", tag = "kind", content = "backend")]
pub enum ClassTier {
    /// On this node or cluster, like `STANDARD`.
    Local,
    /// On the external backend with this name or id.
    Backend(String),
}

fn invalid_class(name: &str) -> StorageError {
    StorageError::InvalidStorageClass(name.to_owned())
}

/// The configured storage classes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageClasses {
    classes: BTreeMap<String, ClassTier>,
    /// Archive classes whose objects must be restored before they are read.
    restore_required: BTreeSet<String>,
}

impl Default for StorageClasses {
    /// Every known class, local: what Jafari accepted before tiers existed.
    fn default() -> Self {
        Self {
            classes: KNOWN
                .iter()
                .filter(|c| c.name != STANDARD)
                .map(|c| (c.name.to_owned(), ClassTier::Local))
                .collect(),
            restore_required: BTreeSet::new(),
        }
    }
}

impl StorageClasses {
    /// Only `STANDARD`.
    pub fn standard_only() -> Self {
        Self {
            classes: BTreeMap::new(),
            restore_required: BTreeSet::new(),
        }
    }

    /// Make reads of objects in these archive classes (any case) require a
    /// restore first (Amazon S3's archive behaviour). Only archive classes
    /// qualify.
    pub fn with_restore_required<'a>(
        mut self,
        names: impl IntoIterator<Item = &'a str>,
    ) -> std::result::Result<Self, String> {
        for name in names {
            let name = name.trim().to_ascii_uppercase();
            if !is_archive(&name) {
                return Err(format!(
                    "storage class {name:?} cannot require a restore (archive classes: {})",
                    ARCHIVE.join(", ")
                ));
            }
            self.restore_required.insert(name);
        }
        Ok(self)
    }

    /// Objects of `name` are readable only while a restore is valid.
    pub fn requires_restore(&self, name: &str) -> bool {
        self.restore_required.contains(name)
    }

    /// The classes that require a restore, for status pages.
    pub fn restore_required(&self) -> impl Iterator<Item = &str> {
        self.restore_required.iter().map(String::as_str)
    }

    /// From configuration: class name (any case) → `"local"`, `"off"`
    /// (not accepted) or the name or id of a registered backend.
    pub fn from_config<'a>(
        entries: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> std::result::Result<Self, String> {
        let mut classes = BTreeMap::new();
        for (name, target) in entries {
            let name = name.trim().to_ascii_uppercase();
            if name == STANDARD {
                return Err("STANDARD is always local and cannot be configured".into());
            }
            if !is_known(&name) {
                return Err(format!(
                    "unknown storage class {name:?} (known: {})",
                    KNOWN
                        .iter()
                        .filter(|c| c.name != STANDARD)
                        .map(|c| c.name)
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            let target = target.trim();
            let tier = match target {
                "" => {
                    return Err(format!(
                        "storage class {name} needs \"local\", \"off\" or a backend name"
                    ));
                }
                "off" => {
                    classes.remove(&name);
                    continue;
                }
                "local" => ClassTier::Local,
                backend if backend.len() <= 64 => ClassTier::Backend(backend.to_owned()),
                _ => return Err(format!("storage class {name}: backend name is too long")),
            };
            classes.insert(name, tier);
        }
        Ok(Self {
            classes,
            restore_required: BTreeSet::new(),
        })
    }

    /// Whether objects may be written in (or transitioned to) `name`.
    pub fn accepts(&self, name: &str) -> bool {
        name == STANDARD || self.classes.contains_key(name)
    }

    /// Where the class keeps its data (`None`: not accepted).
    pub fn tier(&self, name: &str) -> Option<ClassTier> {
        if name == STANDARD {
            return Some(ClassTier::Local);
        }
        self.classes.get(name).cloned()
    }

    /// The backend holding the class's data, when it is not local.
    pub fn backend(&self, name: &str) -> Option<&str> {
        match self.classes.get(name) {
            Some(ClassTier::Backend(b)) => Some(b),
            _ => None,
        }
    }

    /// Accept `name` for a write (`InvalidStorageClass` otherwise).
    pub fn check(&self, name: &str) -> Result<()> {
        if self.accepts(name) {
            Ok(())
        } else {
            Err(invalid_class(name))
        }
    }

    /// The configured classes (without `STANDARD`), for status pages.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &ClassTier)> {
        self.classes.iter().map(|(k, v)| (k.as_str(), v))
    }

    /// Backends referenced by any class.
    pub fn backends(&self) -> impl Iterator<Item = &str> {
        self.classes.values().filter_map(|t| match t {
            ClassTier::Backend(b) => Some(b.as_str()),
            ClassTier::Local => None,
        })
    }
}

impl crate::StorageCore {
    pub fn storage_classes(&self) -> &StorageClasses {
        &self.limits.storage_classes
    }

    /// Refuse writes in classes that are not configured.
    pub(crate) fn check_storage_class(
        &self,
        attributes: &crate::types::ObjectAttributes,
    ) -> Result<()> {
        self.limits
            .storage_classes
            .check(attributes.storage_class())
    }

    /// Whether a new version with these attributes needs a tier move.
    pub(crate) fn needs_tier_move(&self, attributes: &crate::types::ObjectAttributes) -> bool {
        self.limits
            .storage_classes
            .backend(attributes.storage_class())
            .is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waterfall_and_defaults() {
        assert!(rank("DEEP_ARCHIVE") > rank("GLACIER"));
        assert!(rank("GLACIER") > rank("GLACIER_IR"));
        assert!(rank("ONEZONE_IA") > rank("INTELLIGENT_TIERING"));
        assert!(rank("INTELLIGENT_TIERING") > rank("STANDARD_IA"));
        assert_eq!(rank("OUTPOSTS"), 0);
        let all = StorageClasses::default();
        for c in KNOWN {
            assert!(all.accepts(c.name));
            assert_eq!(all.tier(c.name), Some(ClassTier::Local));
        }
        assert!(!all.accepts("COLD"));
        assert!(StorageClasses::standard_only().accepts(STANDARD));
        assert!(!StorageClasses::standard_only().accepts("GLACIER"));
    }

    #[test]
    fn configuration() {
        let classes = StorageClasses::from_config([
            ("glacier", "archive"),
            ("STANDARD_IA", "local"),
            ("DEEP_ARCHIVE", "off"),
        ])
        .unwrap();
        assert_eq!(classes.backend("GLACIER"), Some("archive"));
        assert_eq!(classes.tier("STANDARD_IA"), Some(ClassTier::Local));
        assert!(!classes.accepts("DEEP_ARCHIVE"));
        assert!(matches!(
            classes.check("DEEP_ARCHIVE"),
            Err(StorageError::InvalidStorageClass(_))
        ));
        assert_eq!(classes.backends().collect::<Vec<_>>(), ["archive"]);
        assert!(StorageClasses::from_config([("STANDARD", "local")]).is_err());
        assert!(StorageClasses::from_config([("COLD", "local")]).is_err());
        assert!(StorageClasses::from_config([("GLACIER", " ")]).is_err());
    }

    #[test]
    fn restore_required_only_for_archive_classes() {
        assert!(is_archive("GLACIER") && is_archive("DEEP_ARCHIVE"));
        assert!(!is_archive("GLACIER_IR") && !is_archive(STANDARD));
        let classes = StorageClasses::default();
        assert!(!classes.requires_restore("GLACIER"), "instant by default");
        let classes = classes
            .with_restore_required(["glacier", " DEEP_ARCHIVE "])
            .unwrap();
        assert!(classes.requires_restore("GLACIER"));
        assert!(classes.requires_restore("DEEP_ARCHIVE"));
        assert!(!classes.requires_restore("GLACIER_IR"));
        assert_eq!(
            classes.restore_required().collect::<Vec<_>>(),
            ["DEEP_ARCHIVE", "GLACIER"]
        );
        for refused in ["GLACIER_IR", "STANDARD", "STANDARD_IA", "COLD"] {
            assert!(
                StorageClasses::default()
                    .with_restore_required([refused])
                    .is_err(),
                "{refused}"
            );
        }
    }
}
