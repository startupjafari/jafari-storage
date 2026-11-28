//! `jafari-storage` — server and local administration CLI.

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Context;
use clap::{Parser, Subcommand};
use storage_auth::credentials::{IssuedKey, NewKeyRequest};
use storage_core::audit::{Actor, AuditEvent, AuditOutcome, AuditQuery, actions};
use storage_core::integrity::ScrubOptions;
use storage_core::ports::BlobHealth;
use storage_core::ports::{Quota, QuotaScope};
use storage_core::types::{BlobReference, TenantId};
use storage_core::types::{KeyStatus, Role};
use storage_server::{Config, Runtime, maintenance};
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(
    name = "jafari-storage",
    version,
    about = "Jafari Storage — Beyond Object Storage. Store smarter. Deliver faster."
)]
struct Cli {
    /// Path to a TOML configuration file.
    #[arg(short, long, env = "JAFARI_CONFIG", global = true)]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run the storage server (default).
    Serve,
    /// Initialise the data directory and create the first owner key.
    Init,
    /// Manage S3 access keys.
    Keys {
        #[command(subcommand)]
        command: KeysCommand,
    },
    /// Manage admin accounts (username and password sign-in to the admin
    /// API and console; safe while the server runs).
    AdminUser {
        #[command(subcommand)]
        command: AdminUserCommand,
    },
    /// Re-read stored blobs and verify their BLAKE3 checksums, recording
    /// each blob's health and quarantining corrupted files (safe while the
    /// server runs).
    Verify {
        /// Only report; record nothing and move nothing.
        #[arg(long)]
        read_only: bool,
        /// Skip blobs verified within this many hours (0 = verify all).
        #[arg(long, default_value_t = 0)]
        max_age_hours: u64,
        /// List damaged blobs and the objects they affect, without reading.
        #[arg(long, conflicts_with_all = ["read_only", "max_age_hours"])]
        damaged: bool,
    },
    /// Run one garbage-collection pass (server must be stopped).
    Gc,
    /// Write a consistent copy of the metadata database (safe while running).
    Backup {
        /// Destination file; must not exist.
        path: PathBuf,
    },
    /// Print the effective configuration (secrets redacted).
    Config,
    /// Preview what the lifecycle rules of a bucket would change (dry run).
    Lifecycle {
        bucket: String,
        /// Evaluate as of this RFC 3339 time instead of now.
        #[arg(long)]
        at: Option<String>,
        #[arg(long, default_value_t = 1000)]
        max: usize,
        /// Print the report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show logical usage (objects, bytes) and quotas per tenant and bucket.
    Usage {
        /// Print JSON lines instead of a table.
        #[arg(long)]
        json: bool,
    },
    /// Set or remove a quota (safe while the server runs).
    Quota {
        #[command(subcommand)]
        command: QuotaCommand,
    },
    /// Encryption at rest: status, KEK rotation, data-key re-wrapping.
    Encryption {
        #[command(subcommand)]
        command: EncryptionCommand,
    },
    /// Show the security audit log, newest first.
    Audit {
        /// Exact action, or an area such as `access-key.` or `bucket.*`.
        #[arg(long)]
        action: Option<String>,
        /// Access key id (or CLI user) that acted.
        #[arg(long)]
        actor: Option<String>,
        /// success | failure | denied
        #[arg(long)]
        outcome: Option<String>,
        /// Only entries from the last N hours.
        #[arg(long)]
        hours: Option<i64>,
        #[arg(long, default_value_t = 50)]
        limit: u32,
        /// Print JSON lines instead of a table.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum EncryptionCommand {
    /// Provider, current KEK, blobs per KEK, compression savings.
    Status,
    /// Create a new KEK version and re-wrap every data key under it
    /// (server stopped; use POST /admin/v1/encryption/rotate while it runs).
    Rotate,
    /// Re-wrap data keys still under an older KEK (server stopped).
    Rewrap,
}

#[derive(clap::Args)]
#[group(required = true, multiple = false)]
struct QuotaTarget {
    /// Bucket name.
    #[arg(long)]
    bucket: Option<String>,
    /// Tenant id (standalone mode has one: ten_default).
    #[arg(long)]
    tenant: Option<String>,
}

#[derive(Subcommand)]
enum QuotaCommand {
    /// Limit logical bytes and/or object versions.
    Set {
        #[command(flatten)]
        target: QuotaTarget,
        /// e.g. 500000, 10GiB, 1.5TB
        #[arg(long, value_parser = parse_size)]
        max_bytes: Option<u64>,
        #[arg(long)]
        max_objects: Option<u64>,
    },
    /// Remove the quota.
    Clear {
        #[command(flatten)]
        target: QuotaTarget,
    },
}

#[derive(Subcommand)]
enum AdminUserCommand {
    /// Create an account. The password is read from standard input when it
    /// is not a terminal, otherwise prompted for (twice, without echo).
    Create {
        username: String,
        #[arg(long)]
        display_name: Option<String>,
        /// Role to bind to the account (repeatable), e.g. `admin`, `viewer`.
        #[arg(long = "role")]
        roles: Vec<String>,
    },
    /// Set an account's password (read like `create`); its sessions end.
    ResetPassword { username: String },
    /// List accounts with their roles (password hashes are never shown).
    List,
}

#[derive(Subcommand)]
enum KeysCommand {
    /// Create a new access key and print its secret once.
    Create {
        /// owner | read-write | read-only
        #[arg(long, default_value = "read-write")]
        role: String,
        /// Restrict the key to these buckets (repeatable).
        #[arg(long = "bucket")]
        buckets: Vec<String>,
        #[arg(long)]
        description: Option<String>,
    },
    /// List access keys (secrets are never shown).
    List,
    Disable {
        access_key_id: String,
    },
    Enable {
        access_key_id: String,
    },
    Delete {
        access_key_id: String,
    },
}

/// The operator running the CLI, as recorded in the audit log.
fn cli_actor() -> Actor {
    Actor::cli(
        std::env::var("SUDO_USER")
            .or_else(|_| std::env::var("USER"))
            .ok()
            .filter(|u| !u.is_empty()),
    )
}

async fn audit_key_created(rt: &Runtime, issued: &IssuedKey) {
    rt.audit
        .record(
            AuditEvent::success(
                cli_actor(),
                actions::ACCESS_KEY_CREATE,
                &issued.key.access_key_id,
            )
            .tenant(&issued.key.tenant_id)
            .detail(serde_json::json!({
                "role": issued.key.role.as_str(),
                "bucketScope": issued.key.bucket_scope,
                "description": issued.key.description,
            })),
        )
        .await;
}

/// Logs to stderr and, when `[telemetry]` is enabled for `serve`, spans to
/// an OTLP collector. Must run inside the Tokio runtime's context (gRPC)
/// but not inside an async task.
fn init_logging(
    config: &Config,
    serving: bool,
) -> anyhow::Result<Option<storage_telemetry::Telemetry>> {
    use tracing_subscriber::Layer as _;
    use tracing_subscriber::layer::SubscriberExt as _;
    use tracing_subscriber::util::SubscriberInitExt as _;

    let default = if serving {
        config.logging.level.as_str()
    } else {
        "warn"
    };
    // The filter applies to log output only: a quieter log level must not
    // silence trace export.
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default));
    let output = tracing_subscriber::fmt::layer().with_writer(std::io::stderr);
    let output = if config.logging.format == "json" {
        output.json().with_filter(filter).boxed()
    } else {
        output.with_filter(filter).boxed()
    };
    let telemetry = if serving
        && config.telemetry.enabled
        && !storage_telemetry::disabled_by_env(|name| std::env::var(name).ok())
    {
        let settings = config
            .telemetry
            .settings(&config.cluster.node_id, storage_server::VERSION);
        Some(storage_telemetry::Telemetry::init(&settings).context("telemetry")?)
    } else {
        None
    };
    let mut layers = vec![output];
    if let Some(telemetry) = &telemetry {
        layers.push(telemetry.layer().boxed());
    }
    tracing_subscriber::registry().with(layers).init();
    if let Some(target) = telemetry.as_ref().and_then(|t| t.target()) {
        // Host only: a URL can carry credentials.
        let host = target
            .endpoint
            .parse::<axum::http::Uri>()
            .ok()
            .and_then(|uri| uri.host().map(str::to_owned))
            .unwrap_or_default();
        tracing::info!(
            protocol = target.protocol.as_str(),
            collector = %host,
            "exporting traces over OTLP"
        );
    }
    Ok(telemetry)
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let config = match Config::load(cli.config.as_deref()) {
        Ok(config) => config,
        Err(err) => {
            eprintln!("error: {err:#}");
            return ExitCode::from(2);
        }
    };
    let command = cli.command.unwrap_or(Command::Serve);

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("jafari-worker")
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("error: cannot start async runtime: {err}");
            return ExitCode::FAILURE;
        }
    };
    let telemetry = {
        let _context = runtime.enter();
        match init_logging(&config, matches!(command, Command::Serve)) {
            Ok(telemetry) => telemetry,
            Err(err) => {
                eprintln!("error: {err:#}");
                return ExitCode::from(2);
            }
        }
    };
    let code = match runtime.block_on(execute(command, config)) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    };
    // Flush buffered spans while the runtime (gRPC channel) still runs.
    if let Some(telemetry) = telemetry {
        telemetry.shutdown();
    }
    code
}

async fn execute(command: Command, config: Config) -> anyhow::Result<ExitCode> {
    match command {
        Command::Serve => {
            storage_server::run(config).await?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Config => {
            println!("{config:#?}");
            Ok(ExitCode::SUCCESS)
        }
        Command::Init => {
            let rt = Runtime::open(config, true).await?;
            rt.recover().await?;
            if !rt.metadata.list_access_keys().await?.is_empty() {
                println!("Jafari Storage is already initialised (access keys exist).");
                return Ok(ExitCode::SUCCESS);
            }
            let issued = rt
                .credentials
                .issue(NewKeyRequest {
                    tenant_id: rt.tenant.clone(),
                    user_id: rt.user.clone(),
                    role: Role::Owner,
                    bucket_scope: None,
                    description: Some("initial owner key".into()),
                    fixed: None,
                })
                .await?;
            audit_key_created(&rt, &issued).await;
            println!(
                "Jafari Storage initialised in {}",
                rt.config.storage.data_dir.display()
            );
            println!();
            println!("  Access key id:     {}", issued.key.access_key_id);
            println!("  Secret access key: {}", issued.secret);
            println!();
            println!("The secret is shown only once. Store it in a password manager.");
            println!(
                "Back up {} — without it existing keys cannot be used.",
                rt.config.master_key_path().display()
            );
            rt.close().await;
            Ok(ExitCode::SUCCESS)
        }
        Command::Keys { command } => keys(command, config).await,
        Command::AdminUser { command } => admin_users(command, config).await,
        Command::Lifecycle {
            bucket,
            at,
            max,
            json,
        } => {
            let now = match at {
                None => chrono::Utc::now(),
                Some(raw) => chrono::DateTime::parse_from_rfc3339(&raw)
                    .context("--at must be an RFC 3339 timestamp")?
                    .with_timezone(&chrono::Utc),
            };
            let rt = Runtime::open(config, false).await?;
            let found = rt
                .metadata
                .get_bucket(&bucket)
                .await?
                .with_context(|| format!("no such bucket: {bucket}"))?;
            let report = rt.core.run_lifecycle(&found, now, true, max.max(1)).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                for action in &report.actions {
                    println!("{}", serde_json::to_string(action)?);
                }
                println!(
                    "dry run for {bucket} at {}: {} expire, {} noncurrent, {} delete markers, {} uploads, \
                     {} transitions, {} noncurrent transitions{}",
                    now.to_rfc3339(),
                    report.expired,
                    report.noncurrent_deleted,
                    report.delete_markers_removed,
                    report.uploads_aborted,
                    report.transitioned,
                    report.noncurrent_transitioned,
                    if report.truncated { " (truncated)" } else { "" }
                );
            }
            rt.close().await;
            Ok(ExitCode::SUCCESS)
        }
        Command::Audit {
            action,
            actor,
            outcome,
            hours,
            limit,
            json,
        } => {
            let outcome = outcome
                .map(|o| {
                    AuditOutcome::parse(&o).context("--outcome must be success, failure or denied")
                })
                .transpose()?;
            let rt = Runtime::open(config, false).await?;
            let records = rt
                .audit
                .query(&AuditQuery {
                    before_id: None,
                    since: hours.map(|h| chrono::Utc::now() - chrono::Duration::hours(h)),
                    action,
                    actor_id: actor,
                    outcome,
                    limit: limit.clamp(1, 1000),
                })
                .await?;
            for record in &records {
                let e = &record.event;
                if json {
                    println!("{}", storage_api::audit_record_json(record));
                    continue;
                }
                println!(
                    "{:>6}  {}  {:<8} {:<22} {:<24} {:<12} {:<16} {}",
                    record.id,
                    e.occurred_at.format("%Y-%m-%d %H:%M:%S"),
                    e.outcome.as_str(),
                    e.action,
                    e.resource.as_deref().unwrap_or("-"),
                    e.actor.kind.as_str(),
                    e.actor
                        .id
                        .as_deref()
                        .or(e.actor.source_ip.as_deref())
                        .unwrap_or("-"),
                    e.detail.as_ref().map(|d| d.to_string()).unwrap_or_default(),
                );
            }
            if records.is_empty() {
                println!("no audit entries");
            }
            rt.close().await;
            Ok(ExitCode::SUCCESS)
        }
        Command::Verify {
            read_only,
            max_age_hours,
            damaged,
        } => {
            let rt = Runtime::open(config, false).await?;
            if damaged {
                let mut after = None;
                let mut total = 0;
                loop {
                    let page = rt.core.damaged_blobs(after.as_ref(), 100).await?;
                    let Some(last) = page.last() else { break };
                    after = Some(last.blob.id.clone());
                    for entry in &page {
                        total += 1;
                        println!(
                            "blob {} {} ({} bytes, checked {})",
                            entry.blob.id,
                            entry.blob.health.as_str().to_uppercase(),
                            entry.blob.size,
                            entry
                                .blob
                                .verified_at
                                .map(|t| t.format("%Y-%m-%d %H:%M:%S").to_string())
                                .unwrap_or_else(|| "-".into()),
                        );
                        for reference in &entry.references {
                            println!("    {}", describe_reference(reference));
                        }
                    }
                }
                println!("{total} damaged blob(s)");
                rt.close().await;
                return Ok(if total == 0 {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::from(3)
                });
            }
            let options = ScrubOptions {
                max_age: std::time::Duration::from_secs(max_age_hours.saturating_mul(3600)),
                bytes_per_sec: 0,
                yield_load: f64::INFINITY,
                quarantine: !read_only && rt.config.maintenance.scrub_quarantine,
                record: !read_only,
                max_blobs: None,
            };
            let stop = tokio_util::sync::CancellationToken::new();
            let cancel = stop.clone();
            tokio::spawn(async move {
                if tokio::signal::ctrl_c().await.is_ok() {
                    cancel.cancel();
                }
            });
            let report = rt
                .core
                .scrub(&options, None, Some(&rt.audit), &stop, |blob, health| {
                    let what = match health {
                        BlobHealth::Missing => "MISSING".to_owned(),
                        BlobHealth::SizeMismatch { actual } => {
                            format!("SIZE MISMATCH (on disk: {actual} bytes)")
                        }
                        BlobHealth::Corrupted { .. } => "CORRUPTED (checksum mismatch)".to_owned(),
                        BlobHealth::Healthy => "ok".to_owned(),
                    };
                    println!("blob {}: {what}", blob.id);
                })
                .await?;
            println!(
                "verified {} blobs ({} bytes): {} healthy, {} missing, {} corrupted ({} quarantined), {} recovered, {} unreadable{}",
                report.checked,
                report.bytes_read,
                report.healthy,
                report.missing,
                report.corrupted,
                report.quarantined,
                report.recovered,
                report.errors,
                if report.interrupted {
                    " — interrupted"
                } else {
                    ""
                },
            );
            rt.close().await;
            Ok(
                if report.missing + report.corrupted + report.errors == 0 && !report.interrupted {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::from(3)
                },
            )
        }
        Command::Usage { json } => {
            let rt = Runtime::open(config, false).await?;
            let all = rt.metadata.list_usage().await?;
            if !json {
                println!(
                    "{:<7} {:<28} {:>12} {:>16} {:>8}  quota",
                    "SCOPE", "NAME", "OBJECTS", "BYTES", "MARKERS"
                );
            }
            for entry in &all {
                if json {
                    println!("{}", storage_api::usage_json(entry));
                    continue;
                }
                let quota = entry.quota.map_or_else(
                    || "-".to_owned(),
                    |q| {
                        format!(
                            "{} bytes, {} objects",
                            q.max_bytes.map_or("∞".into(), |v| v.to_string()),
                            q.max_objects.map_or("∞".into(), |v| v.to_string())
                        )
                    },
                );
                println!(
                    "{:<7} {:<28} {:>12} {:>16} {:>8}  {quota}",
                    entry.scope.kind(),
                    entry.name.as_deref().unwrap_or(entry.scope.id()),
                    entry.usage.objects,
                    entry.usage.bytes,
                    entry.usage.delete_markers,
                );
            }
            rt.close().await;
            Ok(ExitCode::SUCCESS)
        }
        Command::Quota { command } => {
            let rt = Runtime::open(config, false).await?;
            let (target, quota) = match command {
                QuotaCommand::Set {
                    target,
                    max_bytes,
                    max_objects,
                } => {
                    if max_bytes.is_none() && max_objects.is_none() {
                        anyhow::bail!(
                            "give --max-bytes and/or --max-objects (or use `quota clear`)"
                        );
                    }
                    (
                        target,
                        Some(Quota {
                            max_bytes,
                            max_objects,
                        }),
                    )
                }
                QuotaCommand::Clear { target } => (target, None),
            };
            let (scope, tenant, resource) = match (target.bucket, target.tenant) {
                (Some(bucket), _) => {
                    let found = rt
                        .metadata
                        .get_bucket(&bucket)
                        .await?
                        .with_context(|| format!("bucket {bucket} does not exist"))?;
                    (
                        QuotaScope::Bucket(found.id),
                        found.tenant_id,
                        format!("bucket:{bucket}"),
                    )
                }
                (None, Some(tenant)) => {
                    let tenant = TenantId::from_raw(tenant);
                    let known = rt
                        .metadata
                        .list_usage()
                        .await?
                        .iter()
                        .any(|u| u.scope == QuotaScope::Tenant(tenant.clone()));
                    anyhow::ensure!(known, "tenant {tenant} does not exist");
                    let resource = format!("tenant:{tenant}");
                    (QuotaScope::Tenant(tenant.clone()), tenant, resource)
                }
                (None, None) => unreachable!("clap requires a target"),
            };
            rt.metadata.set_quota(&scope, quota).await?;
            let mut event = AuditEvent::success(
                cli_actor(),
                if quota.is_some() {
                    actions::QUOTA_PUT
                } else {
                    actions::QUOTA_DELETE
                },
                &resource,
            )
            .tenant(&tenant);
            if let Some(quota) = quota {
                event = event.detail(serde_json::to_value(quota)?);
            }
            rt.audit.record(event).await;
            let entry = rt.metadata.scope_usage(&scope).await?;
            println!("{}", storage_api::usage_json(&entry));
            rt.close().await;
            Ok(ExitCode::SUCCESS)
        }
        Command::Encryption { command } => {
            let exclusive = !matches!(command, EncryptionCommand::Status);
            let rt = Runtime::open(config, exclusive).await?;
            let Some(keys) = rt.keys.clone() else {
                println!("encryption at rest is not configured (see [encryption])");
                rt.close().await;
                return Ok(ExitCode::SUCCESS);
            };
            if matches!(command, EncryptionCommand::Rotate) {
                let id = keys.rotate().await?;
                rt.audit
                    .record(AuditEvent::success(cli_actor(), actions::KEK_ROTATE, &id))
                    .await;
                println!("new KEK: {id}");
            }
            if !matches!(command, EncryptionCommand::Status) {
                let report = rt.core.rewrap_keys(keys.as_ref(), u64::MAX).await?;
                println!(
                    "re-wrapped {} data keys under {} ({} failed)",
                    report.rewrapped, report.current_key_id, report.failed
                );
            }
            let current = keys.current_key_id().await?;
            println!(
                "provider {} · new blobs {} · current KEK {current}",
                keys.name(),
                if rt.config.encryption.enabled {
                    "encrypted"
                } else {
                    "not encrypted"
                }
            );
            for (key, blobs, bytes) in rt.metadata.key_usage().await? {
                let label = key.as_deref().unwrap_or("(not encrypted)");
                let mark = if key.as_deref() == Some(current.as_str()) {
                    "  ← current"
                } else {
                    ""
                };
                println!("  {label:<28} {blobs:>10} blobs {bytes:>16} bytes{mark}");
            }
            let stats = rt.metadata.stats().await?;
            println!(
                "logical {} bytes · on disk {} bytes",
                stats.blob_bytes, stats.stored_bytes
            );
            rt.close().await;
            Ok(ExitCode::SUCCESS)
        }
        Command::Gc => {
            let rt = Runtime::open(config, true).await?;
            rt.recover().await?;
            let report = maintenance::gc_pass(&rt).await?;
            println!(
                "deleted {} blobs ({} bytes), removed {} stale pending blobs, expired {} uploads",
                report.blobs_deleted,
                report.bytes_reclaimed,
                report.stale_pending_removed,
                report.uploads_expired
            );
            rt.close().await;
            Ok(ExitCode::SUCCESS)
        }
        Command::Backup { path } => {
            let rt = Runtime::open(config, false).await?;
            rt.metadata_backend
                .backup_to(&path)
                .await
                .with_context(|| format!("backup to {} failed", path.display()))?;
            println!("metadata backup written to {}", path.display());
            rt.close().await;
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// A new password: the first line of standard input when it is not a
/// terminal, otherwise prompted for twice without echo.
async fn read_new_password() -> anyhow::Result<String> {
    tokio::task::spawn_blocking(|| {
        use std::io::{BufRead, IsTerminal};
        let stdin = std::io::stdin();
        if !stdin.is_terminal() {
            let mut line = String::new();
            stdin
                .lock()
                .read_line(&mut line)
                .context("cannot read the password from standard input")?;
            return Ok(line.trim_end_matches(['\r', '\n']).to_owned());
        }
        let first = rpassword::prompt_password("New password: ")?;
        let second = rpassword::prompt_password("Repeat it: ")?;
        anyhow::ensure!(first == second, "the passwords do not match");
        Ok(first)
    })
    .await?
}

async fn admin_users(command: AdminUserCommand, config: Config) -> anyhow::Result<ExitCode> {
    use storage_server::accounts;
    let rt = Runtime::open(config, false).await?;
    let result = async {
        match command {
            AdminUserCommand::Create {
                username,
                display_name,
                roles,
            } => {
                let password = read_new_password().await?;
                let user = accounts::create_admin_user(
                    &rt,
                    accounts::NewAdminUser {
                        username: &username,
                        display_name: display_name.as_deref(),
                        password: &password,
                        roles: &roles,
                    },
                    cli_actor(),
                    "cli",
                )
                .await?;
                println!(
                    "created admin account {} (roles: {})",
                    user.username,
                    if user.roles.is_empty() {
                        "none; bind one with --role or /admin/v1/bindings".to_owned()
                    } else {
                        user.roles.join(", ")
                    }
                );
            }
            AdminUserCommand::ResetPassword { username } => {
                let password = read_new_password().await?;
                accounts::reset_admin_password(&rt, &username, &password, cli_actor()).await?;
                println!(
                    "password of {} changed; its sessions end",
                    username.to_lowercase()
                );
            }
            AdminUserCommand::List => {
                let users = accounts::list_admin_users(&rt).await?;
                if users.is_empty() {
                    println!("no admin accounts");
                }
                for user in users {
                    println!(
                        "{:<24} {:<9} {:<25} {:<25} {}",
                        user.username,
                        if user.disabled { "disabled" } else { "enabled" },
                        user.last_login_at.map_or_else(
                            || "never signed in".to_owned(),
                            |t| t.format("%Y-%m-%d %H:%M:%S UTC").to_string()
                        ),
                        user.display_name,
                        user.roles.join(",")
                    );
                }
            }
        }
        anyhow::Ok(ExitCode::SUCCESS)
    }
    .await;
    rt.close().await;
    result
}

async fn keys(command: KeysCommand, config: Config) -> anyhow::Result<ExitCode> {
    let rt = Runtime::open(config, false).await?;
    let code = match command {
        KeysCommand::Create {
            role,
            buckets,
            description,
        } => {
            let role =
                Role::parse(&role).context("--role must be owner, read-write or read-only")?;
            let issued = rt
                .credentials
                .issue(NewKeyRequest {
                    tenant_id: rt.tenant.clone(),
                    user_id: rt.user.clone(),
                    role,
                    bucket_scope: (!buckets.is_empty()).then_some(buckets),
                    description,
                    fixed: None,
                })
                .await?;
            audit_key_created(&rt, &issued).await;
            println!("Access key id:     {}", issued.key.access_key_id);
            println!("Secret access key: {}", issued.secret);
            println!("Role:              {}", issued.key.role.as_str());
            println!("(the secret is shown only once)");
            ExitCode::SUCCESS
        }
        KeysCommand::List => {
            let keys = rt.credentials.list().await?;
            if keys.is_empty() {
                println!("no access keys");
            }
            for key in keys {
                println!(
                    "{:<24} {:<10} {:<9} {:<25} {}",
                    key.access_key_id,
                    key.role.as_str(),
                    key.status.as_str(),
                    key.created_at.format("%Y-%m-%d %H:%M:%S UTC"),
                    key.bucket_scope
                        .map(|b| format!("buckets={}", b.join(",")))
                        .or(key.description)
                        .unwrap_or_default()
                );
            }
            ExitCode::SUCCESS
        }
        KeysCommand::Disable { access_key_id } => {
            status(&rt, &access_key_id, KeyStatus::Disabled).await?
        }
        KeysCommand::Enable { access_key_id } => {
            status(&rt, &access_key_id, KeyStatus::Active).await?
        }
        KeysCommand::Delete { access_key_id } => {
            if rt.credentials.revoke(&access_key_id).await? {
                rt.audit
                    .record(AuditEvent::success(
                        cli_actor(),
                        actions::ACCESS_KEY_DELETE,
                        &access_key_id,
                    ))
                    .await;
                println!("deleted {access_key_id}");
                ExitCode::SUCCESS
            } else {
                eprintln!("no such access key: {access_key_id}");
                ExitCode::from(4)
            }
        }
    };
    rt.close().await;
    Ok(code)
}

async fn status(rt: &Runtime, id: &str, status: KeyStatus) -> anyhow::Result<ExitCode> {
    if rt.credentials.set_status(id, status).await? {
        let action = match status {
            KeyStatus::Active => actions::ACCESS_KEY_ENABLE,
            KeyStatus::Disabled => actions::ACCESS_KEY_DISABLE,
        };
        rt.audit
            .record(AuditEvent::success(cli_actor(), action, id))
            .await;
        println!("{id} is now {}", status.as_str());
        Ok(ExitCode::SUCCESS)
    } else {
        eprintln!("no such access key: {id}");
        Ok(ExitCode::from(4))
    }
}

fn describe_reference(reference: &BlobReference) -> String {
    match reference {
        BlobReference::Version {
            bucket,
            key,
            version_id,
            is_latest,
        } => format!(
            "{bucket}/{key} version {version_id}{}",
            if *is_latest { " (latest)" } else { "" }
        ),
        BlobReference::Part {
            bucket,
            key,
            upload_id,
            part_number,
        } => format!("{bucket}/{key} upload {upload_id} part {part_number}"),
        BlobReference::Variant {
            bucket,
            key,
            version_id,
            name,
        } => format!("{bucket}/{key} version {version_id} rendition {name}"),
    }
}

/// Byte sizes for the CLI: plain numbers or K/M/G/T with B (decimal) or iB
/// (binary) suffixes, e.g. `10GiB`, `1.5TB`.
fn parse_size(raw: &str) -> Result<u64, String> {
    let raw = raw.trim();
    let split = raw
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(raw.len());
    let (number, unit) = raw.split_at(split);
    let number: f64 = number.parse().map_err(|_| format!("invalid size: {raw}"))?;
    let factor: f64 = match unit.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 1.0,
        "k" | "kb" => 1e3,
        "m" | "mb" => 1e6,
        "g" | "gb" => 1e9,
        "t" | "tb" => 1e12,
        "ki" | "kib" => 1024.0,
        "mi" | "mib" => 1024f64.powi(2),
        "gi" | "gib" => 1024f64.powi(3),
        "ti" | "tib" => 1024f64.powi(4),
        other => return Err(format!("unknown size unit: {other}")),
    };
    let bytes = number * factor;
    if !bytes.is_finite() || bytes < 0.0 || bytes > u64::MAX as f64 {
        return Err(format!("size out of range: {raw}"));
    }
    Ok(bytes.round() as u64)
}

#[cfg(test)]
mod tests {
    use super::parse_size;

    #[test]
    fn sizes() {
        assert_eq!(parse_size("123"), Ok(123));
        assert_eq!(parse_size("10GiB"), Ok(10 * 1024 * 1024 * 1024));
        assert_eq!(parse_size("1.5TB"), Ok(1_500_000_000_000));
        assert_eq!(parse_size("2 mb"), Ok(2_000_000));
        assert!(parse_size("ten").is_err());
        assert!(parse_size("5XB").is_err());
    }
}
