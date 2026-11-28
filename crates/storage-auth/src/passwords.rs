//! Admin account passwords: the policy, argon2id hashing and the
//! per-username sign-in lockout.
//!
//! * **Policy:** 12 to 256 characters, not the username (compared without
//!   regard to case). Nothing else is imposed (NIST SP 800-63B: length
//!   beats composition rules).
//! * **Hashing:** argon2id (RustCrypto `argon2`) with the OWASP parameters
//!   m = 19 456 KiB, t = 2, p = 1 and a random 16-byte salt, stored as a
//!   PHC string. Verification takes the parameters from the stored string
//!   and compares the output in constant time. Hashing is CPU- and
//!   memory-heavy, so it runs on the blocking pool and at most
//!   [`MAX_CONCURRENT_HASHES`] run at once (about 19 MiB each).
//! * **Unknown users** cost the same as known ones: [`verify`] with no
//!   stored hash checks the password against a dummy hash made once per
//!   process, then fails.
//! * **Lockout:** [`LoginLockout`] counts failed sign-ins per username,
//!   known or not (so a lock reveals nothing), in memory per node.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use argon2::{Algorithm, Argon2, Params, Version};
use tokio::sync::Semaphore;
use zeroize::Zeroizing;

/// Shortest and longest password (characters).
pub const MIN_PASSWORD: usize = 12;
pub const MAX_PASSWORD: usize = 256;
/// argon2id memory cost (KiB), iterations and lanes (OWASP minimum).
pub const ARGON2_M_COST: u32 = 19_456;
pub const ARGON2_T_COST: u32 = 2;
pub const ARGON2_P_COST: u32 = 1;
/// Most hash computations running at once on one node.
pub const MAX_CONCURRENT_HASHES: usize = 8;

/// Failed sign-ins of one username before it is locked.
pub const LOCKOUT_THRESHOLD: u32 = 10;
/// Failures older than this are forgotten.
pub const LOCKOUT_WINDOW: Duration = Duration::from_secs(15 * 60);
/// How long a locked username stays locked.
pub const LOCKOUT_DURATION: Duration = Duration::from_secs(15 * 60);
/// Most usernames the lockout remembers at once.
pub const MAX_TRACKED_USERNAMES: usize = 100_000;

static PERMITS: Semaphore = Semaphore::const_new(MAX_CONCURRENT_HASHES);
static DUMMY_HASH: OnceLock<String> = OnceLock::new();

/// Why a password is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct WeakPassword(pub String);

/// Hashing failed (no randomness, or a broken thread pool).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("cannot hash the password: {0}")]
pub struct HashError(String);

/// Check a new password against the policy.
pub fn check_policy(username: &str, password: &str) -> Result<(), WeakPassword> {
    let length = password.chars().count();
    if length < MIN_PASSWORD {
        return Err(WeakPassword(format!(
            "passwords need at least {MIN_PASSWORD} characters"
        )));
    }
    if length > MAX_PASSWORD {
        return Err(WeakPassword(format!(
            "passwords have at most {MAX_PASSWORD} characters"
        )));
    }
    if password.trim().eq_ignore_ascii_case(username.trim()) {
        return Err(WeakPassword("the password must not be the username".into()));
    }
    Ok(())
}

fn hasher() -> Argon2<'static> {
    let params = Params::new(ARGON2_M_COST, ARGON2_T_COST, ARGON2_P_COST, None)
        .expect("valid argon2 parameters");
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
}

/// Hash a password (blocking: call it off the async runtime).
pub fn hash_blocking(password: &str) -> Result<String, HashError> {
    hasher()
        .hash_password(password.as_bytes())
        .map(|hash| hash.to_string())
        .map_err(|e| HashError(e.to_string()))
}

/// Whether `password` matches the PHC string (blocking). Malformed hashes
/// never match.
pub fn verify_blocking(hash: &str, password: &str) -> bool {
    hasher().verify_password(password.as_bytes(), hash).is_ok()
}

fn dummy_hash() -> &'static str {
    DUMMY_HASH.get_or_init(|| {
        let mut random = [0u8; 32];
        // Without randomness the dummy is still a valid hash to spend time on.
        let _ = getrandom::fill(&mut random);
        hash_blocking(&hex::encode(random)).unwrap_or_default()
    })
}

/// Hash a password on the blocking pool.
pub async fn hash(password: &str) -> Result<String, HashError> {
    let _permit = PERMITS
        .acquire()
        .await
        .map_err(|e| HashError(e.to_string()))?;
    let password = Zeroizing::new(password.to_owned());
    tokio::task::spawn_blocking(move || hash_blocking(&password))
        .await
        .map_err(|e| HashError(e.to_string()))?
}

/// Check a password on the blocking pool. Without a stored hash (unknown
/// user) a dummy hash is checked instead, so both take the same time, and
/// the answer is `false`.
pub async fn verify(hash: Option<&str>, password: &str) -> bool {
    let Ok(_permit) = PERMITS.acquire().await else {
        return false;
    };
    let known = hash.is_some();
    let hash = hash.map(str::to_owned);
    let password = Zeroizing::new(password.to_owned());
    tokio::task::spawn_blocking(move || {
        let matched = verify_blocking(hash.as_deref().unwrap_or_else(|| dummy_hash()), &password);
        matched && known
    })
    .await
    .unwrap_or(false)
}

/// Prepare the dummy hash (one hash computation) before the first sign-in,
/// so the first unknown username does not take twice as long.
pub async fn warm_up() {
    let _ = tokio::task::spawn_blocking(dummy_hash).await;
}

struct LockEntry {
    window_start: Instant,
    failures: u32,
    locked_until: Option<Instant>,
}

/// Failed sign-ins per username: [`LOCKOUT_THRESHOLD`] failures within
/// [`LOCKOUT_WINDOW`] lock the username for [`LOCKOUT_DURATION`]. Bounded:
/// beyond [`MAX_TRACKED_USERNAMES`] distinct names, new names are not
/// tracked (the per-address block still applies).
pub struct LoginLockout {
    threshold: u32,
    window: Duration,
    lock: Duration,
    entries: Mutex<HashMap<String, LockEntry>>,
}

impl Default for LoginLockout {
    fn default() -> Self {
        Self::new(LOCKOUT_THRESHOLD, LOCKOUT_WINDOW, LOCKOUT_DURATION)
    }
}

impl LoginLockout {
    pub fn new(threshold: u32, window: Duration, lock: Duration) -> Self {
        Self {
            threshold: threshold.max(1),
            window,
            lock,
            entries: Mutex::new(HashMap::new()),
        }
    }

    fn entries(&self) -> std::sync::MutexGuard<'_, HashMap<String, LockEntry>> {
        self.entries.lock().expect("login lockout poisoned")
    }

    /// Remaining lock time of `username`, if it is locked.
    pub fn locked(&self, username: &str) -> Option<Duration> {
        self.locked_at(username, Instant::now())
    }

    fn locked_at(&self, username: &str, now: Instant) -> Option<Duration> {
        self.entries()
            .get(username)?
            .locked_until
            .filter(|until| *until > now)
            .map(|until| until - now)
    }

    /// Count a failed sign-in. Returns the lock time when this failure
    /// locks the username.
    pub fn record_failure(&self, username: &str) -> Option<Duration> {
        self.record_failure_at(username, Instant::now())
    }

    fn record_failure_at(&self, username: &str, now: Instant) -> Option<Duration> {
        let mut entries = self.entries();
        if entries.len() >= MAX_TRACKED_USERNAMES && !entries.contains_key(username) {
            let window = self.window;
            entries.retain(|_, e| {
                e.locked_until.is_some_and(|until| until > now)
                    || now.saturating_duration_since(e.window_start) < window
            });
            if entries.len() >= MAX_TRACKED_USERNAMES {
                metrics::counter!("jafari_login_lockout_untracked_total").increment(1);
                return None;
            }
        }
        let entry = entries.entry(username.to_owned()).or_insert(LockEntry {
            window_start: now,
            failures: 0,
            locked_until: None,
        });
        if entry.locked_until.is_some_and(|until| until > now) {
            return None;
        }
        if entry.locked_until.is_some()
            || now.saturating_duration_since(entry.window_start) >= self.window
        {
            entry.window_start = now;
            entry.failures = 0;
            entry.locked_until = None;
        }
        entry.failures += 1;
        if entry.failures >= self.threshold {
            entry.locked_until = Some(now + self.lock);
            metrics::counter!("jafari_login_lockouts_total").increment(1);
            return Some(self.lock);
        }
        None
    }

    /// A successful sign-in forgets earlier failures.
    pub fn record_success(&self, username: &str) {
        self.entries().remove(username);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy() {
        assert!(check_policy("alice", "correct horse").is_ok());
        assert!(
            check_policy("alice", &"é".repeat(12)).is_ok(),
            "characters, not bytes"
        );
        assert!(check_policy("alice", &"x".repeat(256)).is_ok());
        assert!(check_policy("alice", "short-pass1").is_err());
        assert!(check_policy("alice", &"x".repeat(257)).is_err());
        assert!(check_policy("administrator", "Administrator").is_err());
        assert!(check_policy("administrator", "administrator2").is_ok());
    }

    #[test]
    fn hashing_is_argon2id_with_owasp_parameters() {
        let hash = hash_blocking("correct horse battery").unwrap();
        assert!(
            hash.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"),
            "{hash}"
        );
        assert!(verify_blocking(&hash, "correct horse battery"));
        assert!(!verify_blocking(&hash, "correct horse battery!"));
        assert!(!verify_blocking("not a hash", "correct horse battery"));
        assert!(!verify_blocking("", ""));
        // Salted: the same password hashes differently.
        assert_ne!(hash, hash_blocking("correct horse battery").unwrap());
    }

    #[tokio::test]
    async fn async_hash_and_verify() {
        let hash = hash("a long enough password").await.unwrap();
        assert!(verify(Some(&hash), "a long enough password").await);
        assert!(!verify(Some(&hash), "another password!!").await);
        // Unknown users never match, not even the dummy's own password.
        assert!(!verify(None, "a long enough password").await);
    }

    #[test]
    fn lockout_counts_per_username_and_expires() {
        let lockout = LoginLockout::new(3, Duration::from_secs(60), Duration::from_secs(300));
        let t0 = Instant::now();
        assert_eq!(lockout.record_failure_at("alice", t0), None);
        assert_eq!(lockout.record_failure_at("alice", t0), None);
        assert_eq!(lockout.record_failure_at("bob", t0), None);
        assert_eq!(
            lockout.record_failure_at("alice", t0),
            Some(Duration::from_secs(300))
        );
        assert_eq!(
            lockout.locked_at("alice", t0 + Duration::from_secs(100)),
            Some(Duration::from_secs(200))
        );
        assert_eq!(lockout.locked_at("bob", t0), None);
        // Failures while locked do not extend the lock.
        assert_eq!(
            lockout.record_failure_at("alice", t0 + Duration::from_secs(10)),
            None
        );
        let after = t0 + Duration::from_secs(301);
        assert_eq!(lockout.locked_at("alice", after), None);
        // After the lock, counting starts over.
        assert_eq!(lockout.record_failure_at("alice", after), None);
        // Failures outside the window are forgotten.
        let later = t0 + Duration::from_secs(61);
        assert_eq!(lockout.record_failure_at("bob", later), None);
        assert_eq!(lockout.record_failure_at("bob", later), None);
        assert_eq!(lockout.locked_at("bob", later), None);
        // Success forgets failures.
        lockout.record_success("bob");
        assert_eq!(lockout.record_failure_at("bob", later), None);
        assert_eq!(lockout.record_failure_at("bob", later), None);
        assert_eq!(lockout.locked_at("bob", later), None);
    }
}
