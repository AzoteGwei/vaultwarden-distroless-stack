mod crypto;
mod fs_guard;
mod pipeline;
mod self_test;
mod sqlite;

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use tracing::{error, info};

use vw_common::config::{BackupConfig, EncryptorKind, next_cron_trigger};
use vw_common::logging::init_logging;
use vw_common::preflight::PreflightReport;

#[derive(Parser, Debug)]
#[command(name = "vw-packer", version, about = "Air-gapped Vaultwarden backup packer & decryptor")]
struct Cli {
    /// Path to backup.toml configuration file
    #[arg(long, env = "VW_CONFIG", default_value = "/config/backup.toml")]
    config: PathBuf,

    /// Path to Vaultwarden /data directory
    #[arg(long, env = "VW_DATA_DIR", default_value = "/data")]
    data_dir: PathBuf,

    /// Path to temporary directory (tmpfs) for SQLite hot backup
    #[arg(long, env = "VW_TMP_DIR", default_value = "/tmp")]
    tmp_dir: PathBuf,

    /// Run built-in smoke test (SQLite + age + Sequoia OpenSSL) and exit
    #[arg(long)]
    self_test: bool,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Run as PID 1 cron daemon with graceful SIGTERM/SIGINT shutdown (default)
    Daemon,
    /// Execute backup commands
    Run {
        /// Run a single backup cycle and exit
        #[arg(long)]
        once: bool,
    },
    /// Run preflight diagnostics and exit
    Preflight,
    /// Decrypt a backup archive (.age or .pgp) and unpack to output directory
    Decrypt {
        #[arg(long)]
        input: PathBuf,
        #[arg(long)]
        key: PathBuf,
        #[arg(long)]
        output: PathBuf,
        #[arg(long, value_enum)]
        encryptor: Option<CliEncryptor>,
    },
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum CliEncryptor {
    Age,
    Openpgp,
}

impl From<CliEncryptor> for EncryptorKind {
    fn from(value: CliEncryptor) -> Self {
        match value {
            CliEncryptor::Age => EncryptorKind::Age,
            CliEncryptor::Openpgp => EncryptorKind::Openpgp,
        }
    }
}

fn run_preflight(config_path: &Path, data_dir: &Path, tmp_dir: &Path) -> Result<(BackupConfig, PreflightReport)> {
    let mut report = PreflightReport::new("vw-packer");

    let cfg = match BackupConfig::load_from_path(config_path) {
        Ok(c) => {
            report.pass(
                "config",
                format!(
                    "loaded '{}' ({} target(s), cron='{}')",
                    config_path.display(),
                    c.targets.len(),
                    c.schedule.cron
                ),
            );
            c
        }
        Err(err) => {
            report.fail(
                "config",
                format!("{err:#}"),
                "Mount a valid backup.toml to /config/backup.toml (:ro) and check permissions.",
            );
            report.log_summary();
            return Err(err);
        }
    };

    // Check /data existence & db.sqlite3
    if !data_dir.is_dir() {
        report.fail(
            "data_dir",
            format!("'{}' does not exist or is not a directory", data_dir.display()),
            "Bind-mount your Vaultwarden data directory to /data.",
        );
    } else {
        match fs_guard::check_nfs_guard(data_dir) {
            Ok(fs_info) => {
                report.pass(
                    "data_filesystem",
                    format!(
                        "'{}' fs_type={} (0x{:x})",
                        data_dir.display(),
                        fs_info.name,
                        fs_info.f_type
                    ),
                );
            }
            Err(err) => {
                report.fail(
                    "data_filesystem",
                    format!("{err:#}"),
                    "Use a local filesystem / local ZFS dataset instead of over-the-wire NFS, or set ALLOW_UNSAFE_NFS=1 at your own risk.",
                );
            }
        }

        let db_path = data_dir.join("db.sqlite3");
        if db_path.is_file() {
            report.pass("sqlite_db", format!("found '{}'", db_path.display()));
        } else {
            report.fail(
                "sqlite_db",
                format!("'{}' not found", db_path.display()),
                "Ensure Vaultwarden has initialized db.sqlite3 and PUID:PGID has read/traverse access.",
            );
        }
    }

    // Check staging & tmp_dir writability (without chmod/chown)
    for (name, dir) in [("staging_dir", cfg.staging.dir.as_path()), ("tmp_dir", tmp_dir)] {
        let probe = dir.join(format!(".vw-packer-probe-{}", std::process::id()));
        match std::fs::create_dir_all(dir).and_then(|_| std::fs::File::create(&probe)) {
            Ok(_) => {
                let _ = std::fs::remove_file(&probe);
                report.pass(name, format!("writable '{}'", dir.display()));
            }
            Err(err) => {
                report.fail(
                    name,
                    format!("cannot write to '{}': {err}", dir.display()),
                    "Verify PUID:PGID / ZFS ACL Modify permission on this directory (do not rely on container chmod).",
                );
            }
        }
    }

    // Check age binary if any target uses age
    if cfg.targets.iter().any(|t| t.encryptor == EncryptorKind::Age) {
        let bin = crypto::age_binary();
        match Command::new(&bin).arg("--version").output() {
            Ok(out) if out.status.success() => {
                let ver = String::from_utf8_lossy(&out.stdout).trim().to_string();
                report.pass("age_binary", format!("{bin} {ver}"));
            }
            Ok(out) => {
                report.fail(
                    "age_binary",
                    format!("{bin} --version exited with {}", out.status),
                    "Ensure the static age binary is installed and executable.",
                );
            }
            Err(err) => {
                report.fail(
                    "age_binary",
                    format!("failed to run '{bin}': {err}"),
                    "Install age (v1.3.0+) or set AGE_BIN.",
                );
            }
        }
    }

    // Check each target's public key & fingerprint
    for target in &cfg.targets {
        let check_name = format!("target_key:{}", target.id);
        let inspection = match target.encryptor {
            EncryptorKind::Age => crypto::inspect_age_public_key(&target.public_key_file),
            EncryptorKind::Openpgp => crypto::inspect_openpgp_public_key(
                &target.public_key_file,
                target.expected_fingerprint.as_deref(),
            ),
        };
        match inspection {
            Ok(info) => {
                report.pass(
                    check_name,
                    format!(
                        "file='{}' type='{}' fingerprint={}",
                        target.public_key_file.display(),
                        info.kind_label,
                        info.fingerprint
                    ),
                );
            }
            Err(err) => {
                report.fail(
                    check_name,
                    format!("{err:#}"),
                    "Verify the public key file is mounted (:ro) and matches expected_fingerprint if configured.",
                );
            }
        }
    }

    // Next cron trigger
    match next_cron_trigger(&cfg.schedule.cron) {
        Ok(next) => report.pass(
            "cron_schedule",
            format!("expr='{}' next_trigger={}", cfg.schedule.cron, next.to_rfc3339()),
        ),
        Err(err) => report.fail(
            "cron_schedule",
            format!("{err:#}"),
            "Fix [schedule].cron in backup.toml (5-field or 6-field standard cron).",
        ),
    }

    report.log_summary();
    Ok((cfg, report))
}

async fn run_daemon(cfg: BackupConfig, data_dir: PathBuf, tmp_dir: PathBuf) -> Result<()> {
    let mut sigterm =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .context("failed to install SIGTERM handler")?;

    loop {
        let next = next_cron_trigger(&cfg.schedule.cron)?;
        let now = chrono::Local::now();
        let wait_std = (next - now)
            .to_std()
            .unwrap_or_else(|_| std::time::Duration::from_secs(1));

        info!(
            next_trigger = %next.to_rfc3339(),
            wait_secs = wait_std.as_secs(),
            "waiting for next scheduled backup"
        );

        tokio::select! {
            _ = tokio::time::sleep(wait_std) => {
                info!("scheduled backup triggered");
                let cfg_clone = cfg.clone();
                let data_clone = data_dir.clone();
                let tmp_clone = tmp_dir.clone();
                // Run blocking backup pipeline to completion before honoring shutdown.
                let res = tokio::task::spawn_blocking(move || {
                    pipeline::run_backup_once(&cfg_clone, &data_clone, &tmp_clone)
                })
                .await
                .context("backup task panicked")?;

                if let Err(err) = res {
                    error!(error = %format!("{err:#}"), "scheduled backup failed");
                }
            }
            _ = sigterm.recv() => {
                info!("received SIGTERM, shutting down gracefully");
                break;
            }
            _ = tokio::signal::ctrl_c() => {
                info!("received SIGINT, shutting down gracefully");
                break;
            }
        }
    }

    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    if cli.self_test {
        return self_test::run_self_test();
    }

    init_logging();

    match cli.command.unwrap_or(Commands::Daemon) {
        Commands::Preflight => {
            let (_cfg, report) = run_preflight(&cli.config, &cli.data_dir, &cli.tmp_dir)?;
            if report.has_failures() {
                anyhow::bail!("preflight checks failed; see log output for remediation hints");
            }
            Ok(())
        }
        Commands::Run { once } => {
            let (cfg, report) = run_preflight(&cli.config, &cli.data_dir, &cli.tmp_dir)?;
            if report.has_failures() {
                anyhow::bail!("preflight checks failed; aborting backup run");
            }
            if once {
                pipeline::run_backup_once(&cfg, &cli.data_dir, &cli.tmp_dir)?;
                Ok(())
            } else {
                run_daemon(cfg, cli.data_dir, cli.tmp_dir).await
            }
        }
        Commands::Daemon => {
            let (cfg, report) = run_preflight(&cli.config, &cli.data_dir, &cli.tmp_dir)?;
            if report.has_failures() {
                anyhow::bail!("preflight checks failed; refusing to start daemon");
            }
            run_daemon(cfg, cli.data_dir, cli.tmp_dir).await
        }
        Commands::Decrypt {
            input,
            key,
            output,
            encryptor,
        } => {
            let files = crypto::decrypt_backup_archive(
                &input,
                &key,
                &output,
                encryptor.map(Into::into),
            )?;
            info!(
                input = %input.display(),
                output = %output.display(),
                files_restored = files,
                "backup archive decrypted and unpacked successfully"
            );
            Ok(())
        }
    }
}
