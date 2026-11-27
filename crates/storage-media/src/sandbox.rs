//! Running untrusted-input tools (libvips, FFmpeg) in a sandbox.
//!
//! Every invocation is a separate process:
//!
//! * resource limits via `prlimit`: address space, CPU seconds, largest
//!   file written, open files;
//! * no network (a fresh, empty network namespace via `unshare -rn`) when
//!   user namespaces are available — inputs are local files anyway, and
//!   FFmpeg only gets the `file` protocol;
//! * an empty environment, a private working directory, no stdin;
//! * a wall-clock timeout after which the process is killed;
//! * libvips with untrusted loaders (SVG, PDF, …) blocked
//!   (`VIPS_BLOCK_UNTRUSTED`).
//!
//! Without `prlimit` the engine refuses to run unless the operator
//! explicitly allows unlimited tools.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use crate::MediaError;

#[derive(Debug, Clone)]
pub struct SandboxLimits {
    pub memory_bytes: u64,
    pub cpu_secs: u64,
    pub wall: Duration,
    /// Largest file a tool may write.
    pub max_output_bytes: u64,
    /// Threads a tool may use (libvips concurrency, FFmpeg `-threads`).
    pub threads: u32,
}

impl Default for SandboxLimits {
    fn default() -> Self {
        Self {
            memory_bytes: 2 << 30,
            cpu_secs: 300,
            wall: Duration::from_secs(300),
            max_output_bytes: 1 << 30,
            threads: 2,
        }
    }
}

/// Located tools and sandbox features of this host.
#[derive(Debug, Clone, Default)]
pub struct Tools {
    pub vips: Option<PathBuf>,
    pub vipsheader: Option<PathBuf>,
    pub ffmpeg: Option<PathBuf>,
    pub ffprobe: Option<PathBuf>,
    pub prlimit: Option<PathBuf>,
    pub unshare: Option<PathBuf>,
    /// `unshare -rn` works here (user namespaces enabled).
    pub network_isolation: bool,
    /// Run tools without `prlimit` (development only).
    pub allow_unlimited: bool,
}

fn find(name: &str, configured: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = configured {
        return path.is_file().then(|| path.to_path_buf());
    }
    let path = std::env::var_os("PATH").unwrap_or_else(|| "/usr/local/bin:/usr/bin:/bin".into());
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

impl Tools {
    /// Find the tools on `PATH` (or at configured locations) and probe
    /// whether network isolation works.
    pub async fn discover(
        vips_dir: Option<&Path>,
        ffmpeg_dir: Option<&Path>,
        isolate_network: bool,
        allow_unlimited: bool,
    ) -> Self {
        let at = |dir: Option<&Path>, name: &str| -> Option<PathBuf> {
            find(name, dir.map(|d| d.join(name)).as_deref())
        };
        let mut tools = Self {
            vips: at(vips_dir, "vips"),
            vipsheader: at(vips_dir, "vipsheader"),
            ffmpeg: at(ffmpeg_dir, "ffmpeg"),
            ffprobe: at(ffmpeg_dir, "ffprobe"),
            prlimit: find("prlimit", None),
            unshare: find("unshare", None),
            network_isolation: false,
            allow_unlimited,
        };
        if isolate_network && let Some(unshare) = &tools.unshare {
            tools.network_isolation = tokio::process::Command::new(unshare)
                .args(["--user", "--map-root-user", "--net", "--", "true"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await
                .is_ok_and(|s| s.success());
            if !tools.network_isolation {
                tracing::warn!(
                    "user namespaces unavailable: media tools run without network isolation"
                );
            }
        }
        tools
    }

    pub fn images(&self) -> bool {
        self.vips.is_some() && self.vipsheader.is_some() && self.sandboxed()
    }

    pub fn video(&self) -> bool {
        self.ffmpeg.is_some() && self.ffprobe.is_some() && self.sandboxed()
    }

    fn sandboxed(&self) -> bool {
        self.prlimit.is_some() || self.allow_unlimited
    }
}

/// Output of a finished tool.
pub struct Output {
    pub stdout: Vec<u8>,
}

/// Run `tool args…` inside the sandbox, in `workdir`: the command line is
/// `prlimit <limits> -- [unshare -rn --] tool args…`.
pub async fn run(
    tools: &Tools,
    limits: &SandboxLimits,
    tool: &Path,
    args: &[OsString],
    workdir: &Path,
) -> Result<Output, MediaError> {
    let mut chain: Vec<OsString> = Vec::new();
    match &tools.prlimit {
        Some(prlimit) => chain.extend([
            prlimit.into(),
            format!("--as={}", limits.memory_bytes).into(),
            format!("--cpu={}", limits.cpu_secs).into(),
            format!("--fsize={}", limits.max_output_bytes).into(),
            "--nofile=256".into(),
            "--core=0".into(),
            "--".into(),
        ]),
        None if tools.allow_unlimited => {}
        None => {
            return Err(MediaError::Unavailable(
                "prlimit is not installed; media tools will not run unsandboxed".into(),
            ));
        }
    }
    if tools.network_isolation
        && let Some(unshare) = &tools.unshare
    {
        chain.extend([
            unshare.into(),
            "--user".into(),
            "--map-root-user".into(),
            "--net".into(),
            "--".into(),
        ]);
    }
    chain.push(tool.into());
    chain.extend(args.iter().cloned());
    let program = PathBuf::from(&chain[0]);
    spawn(&program, &chain[1..], limits, workdir, tool).await
}

async fn spawn(
    program: &Path,
    args: &[OsString],
    limits: &SandboxLimits,
    workdir: &Path,
    tool: &Path,
) -> Result<Output, MediaError> {
    let mut command = tokio::process::Command::new(program);
    command
        .args(args)
        .current_dir(workdir)
        .env_clear()
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .env("HOME", workdir)
        .env("TMPDIR", workdir)
        .env("VIPS_BLOCK_UNTRUSTED", "1")
        .env("VIPS_CONCURRENCY", limits.threads.to_string())
        .env("OMP_NUM_THREADS", limits.threads.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = command
        .spawn()
        .map_err(|e| MediaError::Unavailable(format!("cannot start {}: {e}", program.display())))?;
    let output = match tokio::time::timeout(limits.wall, child.wait_with_output()).await {
        Ok(result) => result.map_err(|e| MediaError::Failed(e.to_string()))?,
        // Dropping the future kills the process (kill_on_drop).
        Err(_) => return Err(MediaError::Timeout(limits.wall)),
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail: String = stderr
            .lines()
            .filter(|l| !l.contains("VIPS-WARNING"))
            .collect::<Vec<_>>()
            .join(" | ");
        let tail = tail
            .chars()
            .rev()
            .take(400)
            .collect::<String>()
            .chars()
            .rev()
            .collect::<String>();
        let tool = tool
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "tool".into());
        return Err(match output.status.code() {
            // Killed by a resource limit (SIGXCPU / SIGXFSZ / SIGKILL).
            None => MediaError::Rejected(format!("{tool} exceeded its resource limits")),
            Some(code) => MediaError::Failed(format!("{tool} exited with {code}: {tail}")),
        });
    }
    Ok(Output {
        stdout: output.stdout,
    })
}
