//! `jafari-storage` — server and local administration CLI.

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Context;
use clap::{Parser, Subcommand};
use storage_auth::credentials::NewKeyRequest;
use storage_core::ports::{BlobHealth, MetadataStore};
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
    /// Re-read every stored blob and verify its BLAKE3 checksum.
    Verify,
    /// Run one garbage-collection pass (server must be stopped).
    Gc,
    /// Write a consistent copy of the metadata database (safe while running).
    Backup {
        /// Destination file; must not exist.
        path: PathBuf,
    },
    /// Print the effective configuration (secrets redacted).
    Config,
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

fn init_logging(config: &Config, serving: bool) {
    let default = if serving {
        config.logging.level.as_str()
    } else {
        "warn"
    };
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default));
    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr);
    if config.logging.format == "json" {
        builder.json().init();
    } else {
        builder.init();
    }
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
    init_logging(&config, matches!(command, Command::Serve));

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
    match runtime.block_on(execute(command, config)) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    }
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
        Command::Verify => {
            let rt = Runtime::open(config, false).await?;
            let report =
                maintenance::verify_all(rt.metadata.as_ref(), rt.blobs.as_ref(), |id, health| {
                    let what = match health {
                        BlobHealth::Missing => "MISSING".to_owned(),
                        BlobHealth::SizeMismatch { actual } => {
                            format!("SIZE MISMATCH (on disk: {actual} bytes)")
                        }
                        BlobHealth::Corrupted { .. } => "CORRUPTED (checksum mismatch)".to_owned(),
                        BlobHealth::Healthy => "ok".to_owned(),
                    };
                    println!("blob {id}: {what}");
                })
                .await?;
            println!(
                "verified {} blobs ({} bytes): {} healthy, {} missing, {} corrupted",
                report.checked, report.bytes_read, report.healthy, report.missing, report.corrupted
            );
            rt.close().await;
            Ok(if report.missing + report.corrupted == 0 {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(3)
            })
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
            rt.metadata
                .backup_to(&path)
                .await
                .with_context(|| format!("backup to {} failed", path.display()))?;
            println!("metadata backup written to {}", path.display());
            rt.close().await;
            Ok(ExitCode::SUCCESS)
        }
    }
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
        println!("{id} is now {}", status.as_str());
        Ok(ExitCode::SUCCESS)
    } else {
        eprintln!("no such access key: {id}");
        Ok(ExitCode::from(4))
    }
}
