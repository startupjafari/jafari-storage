//! Resource Governor — first iteration.
//!
//! Bounds concurrent transfers with semaphores and sheds load instead of
//! queueing without limit. Permits are held for the *whole* transfer
//! (including response streaming), not just the handler call.
//!
//! The adaptive part ([`adaptive`]: EMA-smoothed resource signals,
//! operating modes with hysteresis, priority classes for background work)
//! lives inside the transfer governor, so one shared object answers both
//! "may this transfer start?" and "may background work run now?".

pub mod adaptive;

pub use adaptive::{AdaptiveConfig, AdaptiveGovernor, Mode, Priority, Signals};

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::errors::{Result, StorageError};

#[derive(Debug, Clone, Copy)]
pub struct GovernorLimits {
    pub max_concurrent_uploads: usize,
    pub max_concurrent_downloads: usize,
    /// How long a request may wait for a permit before being shed with `SlowDown`.
    pub admission_timeout: Duration,
}

impl Default for GovernorLimits {
    fn default() -> Self {
        Self {
            max_concurrent_uploads: 128,
            max_concurrent_downloads: 256,
            admission_timeout: Duration::from_millis(500),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferClass {
    Upload,
    Download,
}

#[derive(Debug)]
pub struct TransferGovernor {
    limits: GovernorLimits,
    uploads: Arc<Semaphore>,
    downloads: Arc<Semaphore>,
    adaptive: AdaptiveGovernor,
}

/// Proof of admission. Dropping it releases capacity.
#[derive(Debug)]
pub struct TransferPermit {
    _permit: OwnedSemaphorePermit,
}

impl TransferGovernor {
    pub fn new(limits: GovernorLimits) -> Self {
        Self::with_adaptive(limits, AdaptiveConfig::default())
    }

    pub fn with_adaptive(limits: GovernorLimits, adaptive: AdaptiveConfig) -> Self {
        Self {
            uploads: Arc::new(Semaphore::new(limits.max_concurrent_uploads.max(1))),
            downloads: Arc::new(Semaphore::new(limits.max_concurrent_downloads.max(1))),
            limits,
            adaptive: AdaptiveGovernor::new(adaptive),
        }
    }

    /// Operating mode, signals and background priority classes.
    pub fn adaptive(&self) -> &AdaptiveGovernor {
        &self.adaptive
    }

    pub fn limits(&self) -> GovernorLimits {
        self.limits
    }

    /// Wait (briefly) for capacity; shed the request with `SlowDown` otherwise.
    pub async fn admit(&self, class: TransferClass) -> Result<TransferPermit> {
        let semaphore = match class {
            TransferClass::Upload => &self.uploads,
            TransferClass::Download => &self.downloads,
        };
        // Under pressure, uploads only get a share of their capacity so
        // that reads keep flowing; the rest are shed at once.
        if class == TransferClass::Upload {
            let share = self.adaptive.upload_share();
            let allowed = ((self.limits.max_concurrent_uploads as f64) * share).ceil() as usize;
            if share < 1.0 && self.in_flight(TransferClass::Upload) >= allowed.max(1) {
                metrics::counter!("jafari_governor_shed_total", "class" => "upload").increment(1);
                return Err(StorageError::SlowDown);
            }
        }
        let acquire = Arc::clone(semaphore).acquire_owned();
        match tokio::time::timeout(self.limits.admission_timeout, acquire).await {
            Ok(Ok(permit)) => Ok(TransferPermit { _permit: permit }),
            Ok(Err(_closed)) => Err(StorageError::SlowDown),
            Err(_elapsed) => {
                tracing::warn!(?class, "transfer admission timed out; shedding request");
                Err(StorageError::SlowDown)
            }
        }
    }

    /// Fraction of transfer capacity in use (0.0–1.0), for the busier
    /// class. Background work yields above a threshold of this.
    pub fn load(&self) -> f64 {
        let up = self.in_flight(TransferClass::Upload) as f64
            / self.limits.max_concurrent_uploads.max(1) as f64;
        let down = self.in_flight(TransferClass::Download) as f64
            / self.limits.max_concurrent_downloads.max(1) as f64;
        up.max(down)
    }

    pub fn in_flight(&self, class: TransferClass) -> usize {
        match class {
            TransferClass::Upload => {
                self.limits.max_concurrent_uploads - self.uploads.available_permits()
            }
            TransferClass::Download => {
                self.limits.max_concurrent_downloads - self.downloads.available_permits()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sheds_when_saturated() {
        let governor = TransferGovernor::new(GovernorLimits {
            max_concurrent_uploads: 1,
            max_concurrent_downloads: 1,
            admission_timeout: Duration::from_millis(10),
        });
        let held = governor.admit(TransferClass::Upload).await.unwrap();
        assert!(matches!(
            governor.admit(TransferClass::Upload).await,
            Err(StorageError::SlowDown)
        ));
        assert_eq!(governor.load(), 1.0);
        // Downloads are accounted separately.
        governor.admit(TransferClass::Download).await.unwrap();
        drop(held);
        governor.admit(TransferClass::Upload).await.unwrap();
    }
}
