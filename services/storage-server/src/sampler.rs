//! Resource sampling for the adaptive governor (Linux; cgroup v2 aware).
//!
//! Inside a container the host's `/proc` numbers are misleading: a pod
//! limited to 2 CPUs and 1 GiB is overloaded long before the host is. When
//! cgroup v2 limits are present, CPU and memory are measured against them;
//! otherwise against the whole machine. Unreadable signals are `None`.

use std::fs;
use std::time::Instant;

use storage_core::governor::Signals;
use storage_core::ports::BlobStore;

use crate::runtime::Runtime;

const CGROUP: &str = "/sys/fs/cgroup";

/// CPU accounting source, chosen once.
enum CpuSource {
    /// cgroup v2 `cpu.stat` usage, against `cpu.max` (or all cores).
    Cgroup {
        cores: f64,
    },
    /// `/proc/stat` aggregate line.
    Proc,
    None,
}

pub struct Sampler {
    cpu: CpuSource,
    last_cpu: Option<(Instant, u64, u64)>,
}

fn read(path: &str) -> Option<String> {
    fs::read_to_string(path).ok()
}

fn cgroup_cpu_limit() -> Option<f64> {
    let raw = read(&format!("{CGROUP}/cpu.max"))?;
    let mut parts = raw.split_whitespace();
    let quota = parts.next()?;
    let period: f64 = parts.next()?.parse().ok()?;
    if quota == "max" {
        return None;
    }
    Some(quota.parse::<f64>().ok()? / period)
}

fn cgroup_usage_usec() -> Option<u64> {
    read(&format!("{CGROUP}/cpu.stat"))?
        .lines()
        .find_map(|l| l.strip_prefix("usage_usec "))?
        .trim()
        .parse()
        .ok()
}

/// (busy, total) jiffies from the aggregate `cpu` line.
fn proc_cpu() -> Option<(u64, u64)> {
    let stat = read("/proc/stat")?;
    let line = stat.lines().next()?.strip_prefix("cpu ")?;
    let values: Vec<u64> = line
        .split_whitespace()
        .filter_map(|v| v.parse().ok())
        .collect();
    if values.len() < 5 {
        return None;
    }
    let idle = values[3] + values[4]; // idle + iowait
    let total: u64 = values.iter().take(8).sum();
    Some((total - idle, total))
}

fn memory() -> Option<f64> {
    if let (Some(current), Some(max)) = (
        read(&format!("{CGROUP}/memory.current")),
        read(&format!("{CGROUP}/memory.max")),
    ) && let (Ok(current), Ok(max)) = (current.trim().parse::<f64>(), max.trim().parse::<f64>())
        && max > 0.0
    {
        return Some((current / max).clamp(0.0, 1.0));
    }
    let info = read("/proc/meminfo")?;
    let field = |name: &str| -> Option<f64> {
        info.lines()
            .find_map(|l| l.strip_prefix(name))?
            .split_whitespace()
            .next()?
            .parse()
            .ok()
    };
    let total = field("MemTotal:")?;
    let available = field("MemAvailable:")?;
    (total > 0.0).then(|| (1.0 - available / total).clamp(0.0, 1.0))
}

impl Sampler {
    pub fn new() -> Self {
        let cpu = if cgroup_usage_usec().is_some() {
            let cores = cgroup_cpu_limit().unwrap_or_else(|| {
                std::thread::available_parallelism().map_or(1.0, |n| n.get() as f64)
            });
            CpuSource::Cgroup { cores }
        } else if proc_cpu().is_some() {
            CpuSource::Proc
        } else {
            CpuSource::None
        };
        Self {
            cpu,
            last_cpu: None,
        }
    }

    pub fn source(&self) -> &'static str {
        match self.cpu {
            CpuSource::Cgroup { .. } => "cgroup-v2",
            CpuSource::Proc => "proc",
            CpuSource::None => "none",
        }
    }

    fn cpu(&mut self) -> Option<f64> {
        let now = Instant::now();
        let (a, b) = match self.cpu {
            CpuSource::Cgroup { .. } => (cgroup_usage_usec()?, 0),
            CpuSource::Proc => proc_cpu()?,
            CpuSource::None => return None,
        };
        let previous = self.last_cpu.replace((now, a, b));
        let (then, pa, pb) = previous?;
        match self.cpu {
            CpuSource::Cgroup { cores } => {
                let wall_us = now.duration_since(then).as_micros() as f64 * cores;
                (wall_us > 0.0).then(|| ((a - pa) as f64 / wall_us).clamp(0.0, 1.0))
            }
            _ => {
                let total = b.saturating_sub(pb);
                (total > 0).then(|| (a.saturating_sub(pa) as f64 / total as f64).clamp(0.0, 1.0))
            }
        }
    }

    /// One sample of every signal.
    pub async fn sample(&mut self, runtime: &Runtime) -> Signals {
        let disk = runtime.blobs.capacity().await.ok().and_then(|c| {
            (c.total_bytes > 0).then(|| 1.0 - c.available_bytes as f64 / c.total_bytes as f64)
        });
        Signals {
            cpu: self.cpu(),
            memory: memory(),
            disk,
            latency_ms: runtime.governor.adaptive().take_latency(),
        }
    }
}

impl Default for Sampler {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_this_machine() {
        let mut sampler = Sampler::new();
        assert_ne!(sampler.source(), "none", "Linux exposes /proc/stat");
        assert!(sampler.cpu().is_none(), "the first reading has no delta");
        std::thread::sleep(std::time::Duration::from_millis(50));
        let cpu = sampler.cpu().expect("second reading");
        assert!((0.0..=1.0).contains(&cpu));
        let mem = memory().expect("meminfo");
        assert!((0.0..=1.0).contains(&mem));
    }
}
