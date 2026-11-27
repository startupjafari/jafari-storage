//! Request rate limiting.
//!
//! * [`KeyRateLimiter`] — a token bucket per access key, applied after
//!   successful authentication (so unauthenticated traffic cannot drain a
//!   legitimate key's budget).
//! * [`AuthFailureThrottle`] — blocks a client address for a while after too
//!   many failed authentication attempts within a window (credential
//!   guessing, misconfigured clients hammering the server).
//!
//! Both are in-memory and per node. Memory is bounded: the limiter only
//! tracks authenticated keys, and the throttle caps the number of addresses
//! it remembers (failing open beyond that, with a metric).

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Most addresses the failure throttle remembers at once.
pub const MAX_TRACKED_ADDRESSES: usize = 100_000;
const MAX_TRACKED_KEYS: usize = 100_000;

struct TokenBucket {
    tokens: f64,
    updated: Instant,
}

pub struct KeyRateLimiter {
    rate: f64,
    burst: f64,
    buckets: Mutex<HashMap<String, TokenBucket>>,
}

impl KeyRateLimiter {
    /// `None` when `requests_per_second` is 0 (limiting disabled). A `burst`
    /// of 0 defaults to twice the rate.
    pub fn new(requests_per_second: u32, burst: u32) -> Option<Self> {
        if requests_per_second == 0 {
            return None;
        }
        let rate = f64::from(requests_per_second);
        let burst = if burst == 0 {
            rate * 2.0
        } else {
            f64::from(burst).max(1.0)
        };
        Some(Self {
            rate,
            burst,
            buckets: Mutex::new(HashMap::new()),
        })
    }

    /// Take one token for `access_key_id`. On refusal, returns how long until
    /// a token is available.
    pub fn check(&self, access_key_id: &str) -> Result<(), Duration> {
        self.check_at(access_key_id, Instant::now())
    }

    fn check_at(&self, access_key_id: &str, now: Instant) -> Result<(), Duration> {
        let mut buckets = self.buckets.lock().expect("rate limiter poisoned");
        if buckets.len() >= MAX_TRACKED_KEYS && !buckets.contains_key(access_key_id) {
            // Only reachable with an absurd number of keys; full buckets carry
            // no state worth keeping.
            buckets.clear();
        }
        let bucket = buckets
            .entry(access_key_id.to_owned())
            .or_insert(TokenBucket {
                tokens: self.burst,
                updated: now,
            });
        let elapsed = now.saturating_duration_since(bucket.updated).as_secs_f64();
        bucket.tokens = (bucket.tokens + elapsed * self.rate).min(self.burst);
        bucket.updated = now;
        if bucket.tokens >= 1.0 {
            bucket.tokens -= 1.0;
            Ok(())
        } else {
            Err(Duration::from_secs_f64((1.0 - bucket.tokens) / self.rate))
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct FailureThrottleConfig {
    /// Failures within `window` that trigger a block; 0 disables the throttle.
    pub threshold: u32,
    pub window: Duration,
    pub block: Duration,
}

struct FailureEntry {
    window_start: Instant,
    failures: u32,
    blocked_until: Option<Instant>,
}

pub struct AuthFailureThrottle {
    config: FailureThrottleConfig,
    entries: Mutex<HashMap<IpAddr, FailureEntry>>,
}

impl AuthFailureThrottle {
    pub fn new(config: FailureThrottleConfig) -> Self {
        Self {
            config,
            entries: Mutex::new(HashMap::new()),
        }
    }

    fn exempt(&self, ip: IpAddr) -> bool {
        // Loopback is the local operator, or a reverse proxy that does not
        // forward client addresses — blocking it would lock everyone out.
        self.config.threshold == 0 || ip.is_loopback()
    }

    /// Remaining block time for `ip`, if it is blocked.
    pub fn blocked(&self, ip: IpAddr) -> Option<Duration> {
        self.blocked_at(ip, Instant::now())
    }

    fn blocked_at(&self, ip: IpAddr, now: Instant) -> Option<Duration> {
        if self.exempt(ip) {
            return None;
        }
        let entries = self.entries.lock().expect("failure throttle poisoned");
        entries
            .get(&ip)?
            .blocked_until
            .filter(|until| *until > now)
            .map(|until| until - now)
    }

    /// Count a failed authentication. Returns `true` when this failure
    /// starts a block.
    pub fn record_failure(&self, ip: IpAddr) -> bool {
        self.record_failure_at(ip, Instant::now())
    }

    fn record_failure_at(&self, ip: IpAddr, now: Instant) -> bool {
        if self.exempt(ip) {
            return false;
        }
        let mut entries = self.entries.lock().expect("failure throttle poisoned");
        if entries.len() >= MAX_TRACKED_ADDRESSES && !entries.contains_key(&ip) {
            let window = self.config.window;
            entries.retain(|_, e| {
                e.blocked_until.is_some_and(|until| until > now)
                    || now.saturating_duration_since(e.window_start) < window
            });
            if entries.len() >= MAX_TRACKED_ADDRESSES {
                metrics::counter!("jafari_auth_throttle_untracked_total").increment(1);
                return false;
            }
        }
        let entry = entries.entry(ip).or_insert(FailureEntry {
            window_start: now,
            failures: 0,
            blocked_until: None,
        });
        if entry.blocked_until.is_some_and(|until| until > now) {
            return false;
        }
        if now.saturating_duration_since(entry.window_start) >= self.config.window {
            entry.window_start = now;
            entry.failures = 0;
            entry.blocked_until = None;
        }
        entry.failures += 1;
        if entry.failures >= self.config.threshold {
            entry.blocked_until = Some(now + self.config.block);
            entry.failures = 0;
            entry.window_start = now;
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_bucket_refills_at_the_configured_rate() {
        let limiter = KeyRateLimiter::new(10, 5).unwrap();
        let t0 = Instant::now();
        for _ in 0..5 {
            limiter.check_at("k", t0).unwrap();
        }
        let wait = limiter.check_at("k", t0).unwrap_err();
        assert!(wait > Duration::ZERO && wait <= Duration::from_millis(100));
        // Other keys have their own budget.
        limiter.check_at("other", t0).unwrap();
        // 100 ms buys one request at 10 rps; it never exceeds the burst.
        limiter
            .check_at("k", t0 + Duration::from_millis(100))
            .unwrap();
        assert!(
            limiter
                .check_at("k", t0 + Duration::from_millis(100))
                .is_err()
        );
        let later = t0 + Duration::from_secs(60);
        for _ in 0..5 {
            limiter.check_at("k", later).unwrap();
        }
        assert!(limiter.check_at("k", later).is_err());

        assert!(KeyRateLimiter::new(0, 10).is_none());
        assert_eq!(KeyRateLimiter::new(3, 0).unwrap().burst, 6.0);
    }

    fn throttle(threshold: u32) -> AuthFailureThrottle {
        AuthFailureThrottle::new(FailureThrottleConfig {
            threshold,
            window: Duration::from_secs(60),
            block: Duration::from_secs(300),
        })
    }

    #[test]
    fn blocks_after_threshold_within_window() {
        let throttle = throttle(3);
        let ip: IpAddr = "203.0.113.9".parse().unwrap();
        let other: IpAddr = "198.51.100.1".parse().unwrap();
        let t0 = Instant::now();
        assert!(!throttle.record_failure_at(ip, t0));
        assert!(!throttle.record_failure_at(ip, t0 + Duration::from_secs(1)));
        assert_eq!(throttle.blocked_at(ip, t0), None);
        assert!(throttle.record_failure_at(ip, t0 + Duration::from_secs(2)));
        let remaining = throttle
            .blocked_at(ip, t0 + Duration::from_secs(2))
            .unwrap();
        assert_eq!(remaining, Duration::from_secs(300));
        assert_eq!(throttle.blocked_at(other, t0), None);
        // The block expires.
        assert_eq!(throttle.blocked_at(ip, t0 + Duration::from_secs(303)), None);
    }

    #[test]
    fn failures_outside_the_window_do_not_add_up() {
        let throttle = throttle(3);
        let ip: IpAddr = "203.0.113.9".parse().unwrap();
        let t0 = Instant::now();
        throttle.record_failure_at(ip, t0);
        throttle.record_failure_at(ip, t0 + Duration::from_secs(30));
        // Window restarts here.
        assert!(!throttle.record_failure_at(ip, t0 + Duration::from_secs(61)));
        assert!(!throttle.record_failure_at(ip, t0 + Duration::from_secs(62)));
        assert_eq!(throttle.blocked_at(ip, t0 + Duration::from_secs(62)), None);
        assert!(throttle.record_failure_at(ip, t0 + Duration::from_secs(63)));
    }

    #[test]
    fn loopback_and_disabled_are_exempt() {
        let throttle = throttle(1);
        for ip in ["127.0.0.1", "::1"] {
            let ip: IpAddr = ip.parse().unwrap();
            assert!(!throttle.record_failure(ip));
            assert_eq!(throttle.blocked(ip), None);
        }
        let disabled = self::throttle(0);
        let ip: IpAddr = "203.0.113.9".parse().unwrap();
        assert!(!disabled.record_failure(ip));
        assert_eq!(disabled.blocked(ip), None);
    }
}
