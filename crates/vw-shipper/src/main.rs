mod rclone;
mod self_test;
mod shipper;
mod state;

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use tracing::{error, info};

use vw_common::config::BackupConfig;
use vw_common::logging::init_logging;
use vw_common::preflight::PreflightReport;

use crate::state::RetryTracker;

#[derive(Parser, Debug)]
#[command(name = "vw-shipper", version, about = "Read-only Vaultwarden backup uploader & webhook notifier")]
struct Cli {
    /// Path to backup.toml configuration file
    #[arg(long, env = "VW_CONFIG", default_value = "/config/backup.toml")]
    config: PathBuf,

    /// Path to rclone.conf file
    #[arg(long, env = "RCLONE_CONFIG", default_value = "/rclone/rclone.conf")]
    rclone_config: PathBuf,

    /// Path to private shipper state directory (stores shipped.json)
    #[arg(long, env = "VW_STATE_DIR", default_value = "/state")]
    state_dir: PathBuf,

    /// Polling interval in seconds for daemon mode
    #[arg(long, env = "VW_POLL_INTERVAL_SECS", default_value_t = 60)]
    poll_interval_secs: u64,

    /// Skip live remote connectivity check during preflight
    #[arg(long, env = "VW_SKIP_REMOTE_PROBE", default_value_t = false)]
    skip_remote_probe: bool,

    /// Run built-in smoke test (rclone + TLS root certificates) and exit
    #[arg(long)]
    self_test: bool,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Poll /staging/ready every 60s and ship new manifests with graceful shutdown (default)
    Daemon,
    /// Execute shipper commands
    Run {
        /// Scan and ship pending backups once, then exit
        #[arg(long)]
        once: bool,
    },
    /// Run preflight diagnostics and exit
    Preflight,
}

async fn run_preflight(
    config_path: &Path,
    rclone_conf: &Path,
    state_dir: &Path,
    skip_remote_probe: bool,
) -> Result<(BackupConfig, PreflightReport)> {
    let mut report = PreflightReport::new("vw-shipper");

    let cfg = match BackupConfig::load_from_path(config_path) {
        Ok(c) => {
            report.pass(
                "config",
                format!(
                    "loaded '{}' ({} target(s), webhook={})",
                    config_path.display(),
                    c.targets.len(),
                    if c.webhook.enabled { "enabled" } else { "disabled" }
                ),
            );
            c
        }
        Err(err) => {
            report.fail(
                "config",
                format!("{err:#}"),
                "Mount backup.toml to /config/backup.toml (:ro) and check permissions.",
            );
            report.log_summary();
            return Err(err);
        }
    };

    // Check staging dir readable
    if cfg.staging.dir.is_dir() {
        report.pass("staging_dir", format!("readable '{}'", cfg.staging.dir.display()));
    } else {
        report.fail(
            "staging_dir",
            format!("'{}' does not exist or is not readable", cfg.staging.dir.display()),
            "Mount vw-staging to /staging (:ro) and verify PUID:PGID read permissions.",
        );
    }

    // Check state_dir writable
    let probe = state_dir.join(format!(".vw-shipper-probe-{}", std::process::id()));
    match std::fs::create_dir_all(state_dir).and_then(|_| std::fs::File::create(&probe)) {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            report.pass("state_dir", format!("writable '{}'", state_dir.display()));
        }
        Err(err) => {
            report.fail(
                "state_dir",
                format!("cannot write to '{}': {err}", state_dir.display()),
                "Mount shipper-state to /state (:rw) with write permissions for PUID:PGID.",
            );
        }
    }

    // Check rclone binary
    match rclone::rclone_version().await {
        Ok(ver) => report.pass("rclone_binary", ver),
        Err(err) => report.fail(
            "rclone_binary",
            format!("{err:#}"),
            "Ensure static rclone binary is installed or set RCLONE_BIN.",
        ),
    }

    // Check rclone.conf presence
    if rclone_conf.is_file() {
        report.pass("rclone_config", format!("found '{}'", rclone_conf.display()));
    } else {
        report.fail(
            "rclone_config",
            format!("'{}' not found", rclone_conf.display()),
            "Mount rclone config directory to /rclone (:rw for OAuth token refresh) containing rclone.conf.",
        );
    }

    // Remote connectivity probe per target
    if rclone_conf.is_file() && !skip_remote_probe {
        for target in &cfg.targets {
            let check_name = format!("rclone_remote:{}", target.id);
            match rclone::rclone_check_remote(&target.rclone_remote, rclone_conf).await {
                Ok(()) => report.pass(check_name, format!("reachable '{}'", target.rclone_remote)),
                Err(err) => report.warn(
                    check_name,
                    format!("{err:#}"),
                    "Verify rclone.conf credentials and network egress. If using an Append-Only (PutObject-only) key without ListBucket, this warning is expected; set VW_SKIP_REMOTE_PROBE=1 to silence it.",
                ),
            }
        }
    }

    report.log_summary();
    Ok((cfg, report))
}

async fn run_daemon(
    cfg: BackupConfig,
    state_dir: PathBuf,
    rclone_conf: PathBuf,
    poll_interval_secs: u64,
) -> Result<()> {
    let mut sigterm =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .context("failed to install SIGTERM handler")?;
    let mut retry_tracker = RetryTracker::default();
    let interval = Duration::from_secs(poll_interval_secs.max(5));

    loop {
        match shipper::scan_and_ship_once(&cfg, &state_dir, &rclone_conf, &mut retry_tracker, false)
            .await
        {
            Ok(stats) => {
                if stats.shipped > 0 || stats.failed > 0 {
                    info!(
                        scanned = stats.scanned,
                        shipped = stats.shipped,
                        skipped = stats.skipped_already_shipped,
                        backoff = stats.skipped_backoff,
                        failed = stats.failed,
                        "shipper poll cycle finished"
                    );
                }
            }
            Err(err) => {
                error!(error = %format!("{err:#}"), "shipper poll cycle failed");
            }
        }

        tokio::select! {
            _ = tokio::time::sleep(interval) => {}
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
        return self_test::run_self_test().await;
    }

    init_logging();

    match cli.command.unwrap_or(Commands::Daemon) {
        Commands::Preflight => {
            let (_cfg, report) = run_preflight(
                &cli.config,
                &cli.rclone_config,
                &cli.state_dir,
                cli.skip_remote_probe,
            )
            .await?;
            if report.has_failures() {
                anyhow::bail!("preflight checks failed; see log output for remediation hints");
            }
            Ok(())
        }
        Commands::Run { once } => {
            let (cfg, report) = run_preflight(
                &cli.config,
                &cli.rclone_config,
                &cli.state_dir,
                cli.skip_remote_probe,
            )
            .await?;
            if report.has_failures() {
                anyhow::bail!("preflight checks failed; aborting shipper run");
            }
            if once {
                let mut tracker = RetryTracker::default();
                let stats = shipper::scan_and_ship_once(
                    &cfg,
                    &cli.state_dir,
                    &cli.rclone_config,
                    &mut tracker,
                    true,
                )
                .await?;
                if stats.failed > 0 {
                    anyhow::bail!("{} backup(s) failed to ship", stats.failed);
                }
                Ok(())
            } else {
                run_daemon(cfg, cli.state_dir, cli.rclone_config, cli.poll_interval_secs).await
            }
        }
        Commands::Daemon => {
            let (cfg, report) = run_preflight(
                &cli.config,
                &cli.rclone_config,
                &cli.state_dir,
                cli.skip_remote_probe,
            )
            .await?;
            if report.has_failures() {
                anyhow::bail!("preflight checks failed; refusing to start daemon");
            }
            run_daemon(cfg, cli.state_dir, cli.rclone_config, cli.poll_interval_secs).await
        }
    }
}
