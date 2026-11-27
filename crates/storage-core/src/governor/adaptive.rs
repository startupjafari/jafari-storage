//! Resource Governor v2: adaptive operating modes and priority classes.
//!
//! A sampler (OS-specific, in the server) feeds raw resource signals —
//! CPU, memory and disk utilisation (cgroup-aware) and request latency —
//! a few times per second. The governor smooths them with an exponential
//! moving average, folds them into one *pressure* value and moves between
//! operating modes with hysteresis, so that a noisy signal cannot make it
//! flap:
//!
//! ```text
//!   Performance ⇄ Balanced ⇄ Protection → Critical → Recovery → Balanced
//!                                ↑______________________|  (pressure returns)
//! ```
//!
//! Work is classified into priority classes 0–4. Foreground classes (system,
//! interactive reads, writes) are never paused; background classes (derived
//! media work, maintenance) get fewer slots as pressure rises and stop in
//! Critical and Recovery. In Critical, new uploads are additionally limited
//! to a share of the transfer capacity so that reads keep flowing.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde::Serialize;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// Operating mode, ordered by severity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Performance = 0,
    Balanced = 1,
    Protection = 2,
    Critical = 3,
    Recovery = 4,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Performance => "performance",
            Self::Balanced => "balanced",
            Self::Protection => "protection",
            Self::Critical => "critical",
            Self::Recovery => "recovery",
        }
    }

    fn from_u8(raw: u8) -> Self {
        match raw {
            0 => Self::Performance,
            2 => Self::Protection,
            3 => Self::Critical,
            4 => Self::Recovery,
            _ => Self::Balanced,
        }
    }
}

/// Priority classes. Lower numbers are more important.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Priority {
    /// 0 — health, admin, control plane. Never throttled by mode.
    System = 0,
    /// 1 — client reads.
    Interactive = 1,
    /// 2 — client writes.
    Write = 2,
    /// 3 — derived work triggered by writes (intent jobs, media variants).
    Derived = 3,
    /// 4 — maintenance (scrubbing, lifecycle, re-processing).
    Maintenance = 4,
}

impl Priority {
    pub const ALL: [Priority; 5] = [
        Self::System,
        Self::Interactive,
        Self::Write,
        Self::Derived,
        Self::Maintenance,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Interactive => "interactive",
            Self::Write => "write",
            Self::Derived => "derived",
            Self::Maintenance => "maintenance",
        }
    }

    fn is_background(self) -> bool {
        matches!(self, Self::Derived | Self::Maintenance)
    }
}

/// One raw sample. Utilisations are fractions (0.0–1.0); unknown signals
/// are `None` and do not contribute.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Signals {
    pub cpu: Option<f64>,
    pub memory: Option<f64>,
    /// Used fraction of the data volume.
    pub disk: Option<f64>,
    /// Mean request latency over the sample interval (milliseconds).
    pub latency_ms: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct AdaptiveConfig {
    /// EMA weight of a new sample (0 < alpha ≤ 1).
    pub ema_alpha: f64,
    /// Latency at which the latency signal counts as full pressure.
    pub latency_target_ms: f64,
    /// Disk usage where disk pressure starts, and where it is total.
    pub disk_soft: f64,
    pub disk_hard: f64,
    /// Minimum time in a mode before relaxing to a lighter one.
    pub min_dwell: Duration,
    /// Time Recovery holds before returning to Balanced.
    pub recovery_hold: Duration,
    /// Concurrent background slots in Performance mode.
    pub derived_slots: usize,
    pub maintenance_slots: usize,
}

impl Default for AdaptiveConfig {
    fn default() -> Self {
        Self {
            ema_alpha: 0.3,
            latency_target_ms: 500.0,
            disk_soft: 0.85,
            disk_hard: 0.98,
            min_dwell: Duration::from_secs(5),
            recovery_hold: Duration::from_secs(30),
            derived_slots: 2,
            maintenance_slots: 1,
        }
    }
}

// Pressure thresholds (enter / leave), see the module diagram.
const BALANCED_ENTER: f64 = 0.40;
const PERFORMANCE_ENTER: f64 = 0.30;
const PROTECTION_ENTER: f64 = 0.75;
const PROTECTION_LEAVE: f64 = 0.65;
const CRITICAL_ENTER: f64 = 0.90;
const CRITICAL_LEAVE: f64 = 0.80;

/// Point-in-time view for operators.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GovernorSnapshot {
    pub mode: Mode,
    pub pressure: f64,
    /// Smoothed signals.
    pub signals: Signals,
    pub since_secs: f64,
    pub transitions: u64,
    pub background: Vec<ClassState>,
    pub upload_share: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClassState {
    pub class: Priority,
    pub slots: usize,
    pub running: usize,
}

struct State {
    smoothed: Signals,
    pressure: f64,
    mode: Mode,
    since: Instant,
    transitions: u64,
    running: [usize; 5],
}

/// Latency accumulator fed by request handlers (lock-free).
#[derive(Default)]
struct LatencyWindow {
    total_us: AtomicU64,
    count: AtomicU64,
}

impl std::fmt::Debug for AdaptiveGovernor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdaptiveGovernor")
            .field("mode", &self.mode())
            .finish_non_exhaustive()
    }
}

pub struct AdaptiveGovernor {
    config: AdaptiveConfig,
    state: Mutex<State>,
    mode: AtomicU8,
    latency: LatencyWindow,
    /// Bumped on every mode change and slot release; waiters re-check.
    changes: watch::Sender<u64>,
}

/// A background slot; released on drop.
pub struct BackgroundPermit<'a> {
    governor: &'a AdaptiveGovernor,
    class: Priority,
}

impl Drop for BackgroundPermit<'_> {
    fn drop(&mut self) {
        let mut state = self.governor.state.lock().expect("governor poisoned");
        state.running[self.class as usize] -= 1;
        drop(state);
        self.governor.changes.send_modify(|v| *v += 1);
    }
}

fn ema(previous: Option<f64>, sample: Option<f64>, alpha: f64) -> Option<f64> {
    match (previous, sample) {
        (Some(p), Some(s)) => Some(p + alpha * (s - p)),
        (None, s) => s,
        (p, None) => p,
    }
}

impl AdaptiveGovernor {
    pub fn new(config: AdaptiveConfig) -> Self {
        Self {
            config,
            state: Mutex::new(State {
                smoothed: Signals::default(),
                pressure: 0.0,
                mode: Mode::Balanced,
                since: Instant::now(),
                transitions: 0,
                running: [0; 5],
            }),
            mode: AtomicU8::new(Mode::Balanced as u8),
            latency: LatencyWindow::default(),
            changes: watch::channel(0).0,
        }
    }

    pub fn config(&self) -> &AdaptiveConfig {
        &self.config
    }

    pub fn mode(&self) -> Mode {
        Mode::from_u8(self.mode.load(Ordering::Relaxed))
    }

    /// Record the duration of one client request.
    pub fn record_latency(&self, elapsed: Duration) {
        self.latency
            .total_us
            .fetch_add(elapsed.as_micros() as u64, Ordering::Relaxed);
        self.latency.count.fetch_add(1, Ordering::Relaxed);
    }

    /// Mean latency since the previous call (for the sampler).
    pub fn take_latency(&self) -> Option<f64> {
        let count = self.latency.count.swap(0, Ordering::Relaxed);
        let total = self.latency.total_us.swap(0, Ordering::Relaxed);
        (count > 0).then(|| total as f64 / count as f64 / 1000.0)
    }

    fn pressure_of(&self, s: &Signals) -> f64 {
        let disk = s.disk.map(|d| {
            ((d - self.config.disk_soft) / (self.config.disk_hard - self.config.disk_soft))
                .clamp(0.0, 1.0)
        });
        let latency = s
            .latency_ms
            .map(|l| (l / self.config.latency_target_ms).clamp(0.0, 1.0));
        [s.cpu, s.memory, disk, latency]
            .into_iter()
            .flatten()
            .fold(0.0, f64::max)
            .clamp(0.0, 1.0)
    }

    fn next_mode(&self, current: Mode, pressure: f64, in_mode: Duration) -> Mode {
        // Escalation is immediate; relaxing waits for the dwell time.
        let may_relax = in_mode >= self.config.min_dwell;
        match current {
            _ if pressure >= CRITICAL_ENTER && current != Mode::Critical => Mode::Critical,
            Mode::Performance if pressure >= PROTECTION_ENTER => Mode::Protection,
            Mode::Performance if pressure >= BALANCED_ENTER => Mode::Balanced,
            Mode::Balanced if pressure >= PROTECTION_ENTER => Mode::Protection,
            Mode::Balanced if pressure < PERFORMANCE_ENTER && may_relax => Mode::Performance,
            Mode::Protection if pressure < PROTECTION_LEAVE && may_relax => Mode::Balanced,
            Mode::Critical if pressure < CRITICAL_LEAVE && may_relax => Mode::Recovery,
            Mode::Recovery if pressure >= PROTECTION_ENTER => Mode::Protection,
            Mode::Recovery
                if in_mode >= self.config.recovery_hold && pressure < PROTECTION_LEAVE =>
            {
                Mode::Balanced
            }
            other => other,
        }
    }

    /// Feed one sample; returns the (possibly new) mode.
    pub fn observe(&self, sample: Signals) -> Mode {
        self.observe_at(sample, Instant::now())
    }

    pub fn observe_at(&self, sample: Signals, now: Instant) -> Mode {
        let alpha = self.config.ema_alpha.clamp(0.01, 1.0);
        let mut state = self.state.lock().expect("governor poisoned");
        let smoothed = Signals {
            cpu: ema(state.smoothed.cpu, sample.cpu, alpha),
            memory: ema(state.smoothed.memory, sample.memory, alpha),
            disk: ema(state.smoothed.disk, sample.disk, alpha),
            latency_ms: ema(state.smoothed.latency_ms, sample.latency_ms, alpha),
        };
        let pressure = self.pressure_of(&smoothed);
        state.smoothed = smoothed;
        state.pressure = pressure;
        let current = state.mode;
        let next = self.next_mode(
            current,
            pressure,
            now.saturating_duration_since(state.since),
        );
        if next != current {
            state.mode = next;
            state.since = now;
            state.transitions += 1;
            self.mode.store(next as u8, Ordering::Relaxed);
            drop(state);
            tracing::warn!(
                from = current.as_str(),
                to = next.as_str(),
                pressure,
                "governor mode changed"
            );
            metrics::counter!(
                "jafari_governor_transitions_total",
                "from" => current.as_str(),
                "to" => next.as_str()
            )
            .increment(1);
            self.changes.send_modify(|v| *v += 1);
        }
        metrics::gauge!("jafari_governor_mode").set(f64::from(next as u8));
        metrics::gauge!("jafari_governor_pressure").set(pressure);
        next
    }

    /// Background slots a class gets in `mode` (foreground: unlimited).
    pub fn slots(&self, class: Priority, mode: Mode) -> usize {
        let base = match class {
            Priority::Derived => self.config.derived_slots.max(1),
            Priority::Maintenance => self.config.maintenance_slots.max(1),
            _ => return usize::MAX,
        };
        match (mode, class) {
            (Mode::Performance, _) => base,
            (Mode::Balanced, Priority::Derived) => base,
            (Mode::Balanced, _) => base.div_ceil(2),
            (Mode::Protection, Priority::Derived) => 1,
            (Mode::Protection, _) => 0,
            (Mode::Critical | Mode::Recovery, _) => 0,
        }
    }

    /// Whether `class` may start work now (a free slot in the current mode).
    pub fn allows(&self, class: Priority) -> bool {
        if !class.is_background() {
            return true;
        }
        let state = self.state.lock().expect("governor poisoned");
        state.running[class as usize] < self.slots(class, state.mode)
    }

    /// Share of upload capacity admitted in the current mode.
    pub fn upload_share(&self) -> f64 {
        match self.mode() {
            Mode::Critical => 0.25,
            Mode::Protection | Mode::Recovery => 0.75,
            _ => 1.0,
        }
    }

    /// Try to take a background slot without waiting.
    pub fn try_background(&self, class: Priority) -> Option<BackgroundPermit<'_>> {
        let mut state = self.state.lock().expect("governor poisoned");
        if class.is_background() && state.running[class as usize] >= self.slots(class, state.mode) {
            return None;
        }
        state.running[class as usize] += 1;
        Some(BackgroundPermit {
            governor: self,
            class,
        })
    }

    /// Wait for a background slot. `None` once `shutdown` is cancelled.
    pub async fn background(
        &self,
        class: Priority,
        shutdown: &CancellationToken,
    ) -> Option<BackgroundPermit<'_>> {
        let mut changes = self.changes.subscribe();
        loop {
            if shutdown.is_cancelled() {
                return None;
            }
            if let Some(permit) = self.try_background(class) {
                return Some(permit);
            }
            // Re-check on every change, and periodically in case the
            // sampler stalls.
            tokio::select! {
                _ = changes.changed() => {}
                () = tokio::time::sleep(Duration::from_secs(1)) => {}
                () = shutdown.cancelled() => return None,
            }
        }
    }

    pub fn snapshot(&self) -> GovernorSnapshot {
        let state = self.state.lock().expect("governor poisoned");
        let background = [Priority::Derived, Priority::Maintenance]
            .into_iter()
            .map(|class| ClassState {
                class,
                slots: self.slots(class, state.mode),
                running: state.running[class as usize],
            })
            .collect();
        GovernorSnapshot {
            mode: state.mode,
            pressure: state.pressure,
            signals: state.smoothed,
            since_secs: state.since.elapsed().as_secs_f64(),
            transitions: state.transitions,
            background,
            upload_share: match state.mode {
                Mode::Critical => 0.25,
                Mode::Protection | Mode::Recovery => 0.75,
                _ => 1.0,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn governor() -> AdaptiveGovernor {
        AdaptiveGovernor::new(AdaptiveConfig {
            ema_alpha: 1.0, // no smoothing: transitions follow samples
            min_dwell: Duration::from_secs(5),
            recovery_hold: Duration::from_secs(30),
            ..Default::default()
        })
    }

    fn cpu(v: f64) -> Signals {
        Signals {
            cpu: Some(v),
            ..Default::default()
        }
    }

    #[test]
    fn modes_follow_pressure_with_hysteresis() {
        let g = governor();
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        assert_eq!(g.observe_at(cpu(0.1), at(10)), Mode::Performance);
        // Between the Performance and Balanced thresholds nothing changes.
        assert_eq!(g.observe_at(cpu(0.35), at(11)), Mode::Performance);
        assert_eq!(g.observe_at(cpu(0.5), at(12)), Mode::Balanced);
        assert_eq!(g.observe_at(cpu(0.8), at(13)), Mode::Protection);
        // 0.7 is below "enter" but above "leave": stays in Protection.
        assert_eq!(g.observe_at(cpu(0.7), at(30)), Mode::Protection);
        // Escalation to Critical is immediate.
        assert_eq!(g.observe_at(cpu(0.95), at(31)), Mode::Critical);
        // Relaxing waits for the dwell time, then goes through Recovery.
        assert_eq!(g.observe_at(cpu(0.5), at(32)), Mode::Critical);
        assert_eq!(g.observe_at(cpu(0.5), at(40)), Mode::Recovery);
        assert_eq!(g.observe_at(cpu(0.5), at(50)), Mode::Recovery);
        assert_eq!(g.observe_at(cpu(0.5), at(71)), Mode::Balanced);
    }

    #[test]
    fn pressure_takes_the_worst_signal() {
        let g = governor();
        let p = g.pressure_of(&Signals {
            cpu: Some(0.2),
            memory: Some(0.3),
            disk: Some(0.5), // below the soft limit: no pressure
            latency_ms: Some(400.0),
        });
        assert!((p - 0.8).abs() < 1e-9, "{p}");
        let full_disk = g.pressure_of(&Signals {
            disk: Some(0.99),
            ..Default::default()
        });
        assert_eq!(full_disk, 1.0);
    }

    #[test]
    fn ema_smooths_spikes() {
        let g = AdaptiveGovernor::new(AdaptiveConfig::default());
        let t0 = Instant::now();
        g.observe_at(cpu(0.1), t0);
        // One spike does not reach Critical with alpha 0.3.
        assert!(g.observe_at(cpu(1.0), t0 + Duration::from_secs(1)) < Mode::Critical);
    }

    #[test]
    fn background_slots_shrink_with_pressure() {
        let g = governor();
        let t0 = Instant::now();
        g.observe_at(cpu(0.1), t0 + Duration::from_secs(10));
        let a = g.try_background(Priority::Derived).unwrap();
        let _b = g.try_background(Priority::Derived).unwrap();
        assert!(g.try_background(Priority::Derived).is_none(), "2 slots");
        assert!(g.allows(Priority::Interactive));
        drop(a);
        g.observe_at(cpu(0.8), t0 + Duration::from_secs(11));
        assert_eq!(g.mode(), Mode::Protection);
        assert!(
            g.try_background(Priority::Derived).is_none(),
            "1 slot, taken"
        );
        assert!(!g.allows(Priority::Maintenance), "maintenance pauses");
        g.observe_at(cpu(0.99), t0 + Duration::from_secs(12));
        assert_eq!(g.upload_share(), 0.25);
        assert!(g.allows(Priority::Write), "foreground is never paused");
    }

    #[tokio::test]
    async fn waiters_resume_when_pressure_drops() {
        let g = std::sync::Arc::new(governor());
        let t0 = Instant::now();
        g.observe_at(cpu(0.99), t0);
        let stop = CancellationToken::new();
        let waiter = {
            let g = g.clone();
            let stop = stop.clone();
            tokio::spawn(async move { g.background(Priority::Derived, &stop).await.is_some() })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!waiter.is_finished());
        g.observe_at(cpu(0.1), t0 + Duration::from_secs(10)); // → Recovery: still 0
        g.observe_at(cpu(0.1), t0 + Duration::from_secs(41)); // → Balanced
        assert!(waiter.await.unwrap());
    }
}
