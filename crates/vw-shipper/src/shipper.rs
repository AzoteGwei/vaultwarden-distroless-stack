use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use chrono::Utc;
use tracing::{error, info, warn};

use vw_common::config::BackupConfig;
use vw_common::manifest::{BackupManifest, sha256_file};
use vw_common::webhook::{WebhookPayload, send_webhook};

use crate::rclone::{rclone_copyto, rclone_prune_remote};
use crate::state::{RetryTracker, ShippedRecord, ShippedState};

#[derive(Debug, Default)]
pub struct ShipCycleStats {
    pub scanned: usize,
    pub shipped: usize,
    pub skipped_already_shipped: usize,
    pub skipped_backoff: usize,
    pub failed: usize,
}

fn discover_manifests(staging_dir: &Path) -> Result<Vec<PathBuf>> {
    let ready_root = staging_dir.join("ready");
    if !ready_root.is_dir() {
        return Ok(Vec::new());
    }

    let mut manifests = Vec::new();
    for target_entry in fs::read_dir(&ready_root)
        .with_context(|| format!("failed to read '{}'", ready_root.display()))?
    {
        let target_entry = target_entry?;
        if !target_entry.file_type()?.is_dir() {
            continue;
        }
        for file_entry in fs::read_dir(target_entry.path())? {
            let file_entry = file_entry?;
            let path = file_entry.path();
            if path
                .file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.ends_with(".manifest.json"))
                .unwrap_or(false)
            {
                manifests.push(path);
            }
        }
    }

    manifests.sort();
    Ok(manifests)
}

pub async fn scan_and_ship_once(
    cfg: &BackupConfig,
    state_dir: &Path,
    rclone_conf: &Path,
    retry_tracker: &mut RetryTracker,
    ignore_backoff: bool,
) -> Result<ShipCycleStats> {
    let mut state = ShippedState::load(state_dir)?;
    let manifests = discover_manifests(&cfg.staging.dir)?;
    let mut stats = ShipCycleStats {
        scanned: manifests.len(),
        ..Default::default()
    };

    for manifest_path in manifests {
        let manifest = match BackupManifest::load_from_path(&manifest_path) {
            Ok(m) => m,
            Err(err) => {
                warn!(
                    path = %manifest_path.display(),
                    error = %format!("{err:#}"),
                    "skipping unreadable manifest"
                );
                stats.failed += 1;
                continue;
            }
        };

        if state.is_shipped(&manifest.target_id, &manifest.sha256) {
            stats.skipped_already_shipped += 1;
            continue;
        }

        let Some(target) = cfg.find_target(&manifest.target_id) else {
            warn!(
                target_id = %manifest.target_id,
                manifest = %manifest_path.display(),
                "manifest target_id not present in backup.toml; skipping"
            );
            continue;
        };

        let retry_key = ShippedState::record_key(&manifest.target_id, &manifest.sha256);
        if !ignore_backoff && !retry_tracker.can_attempt(&retry_key) {
            stats.skipped_backoff += 1;
            continue;
        }

        let archive_path = manifest_path
            .parent()
            .unwrap_or(&cfg.staging.dir)
            .join(&manifest.archive_file);

        let started = Instant::now();
        let ship_result = async {
            if !archive_path.is_file() {
                bail!("archive file '{}' referenced by manifest is missing", archive_path.display());
            }

            // Recompute SHA-256 before upload to catch silent disk corruption.
            let (actual_sha256, actual_size) = sha256_file(&archive_path)?;
            if actual_sha256 != manifest.sha256 {
                bail!(
                    "SHA-256 mismatch for '{}': expected {}, computed {}",
                    archive_path.display(),
                    manifest.sha256,
                    actual_sha256
                );
            }
            if actual_size != manifest.size_bytes {
                bail!(
                    "size mismatch for '{}': expected {} bytes, got {} bytes",
                    archive_path.display(),
                    manifest.size_bytes,
                    actual_size
                );
            }

            rclone_copyto(
                &archive_path,
                &target.rclone_remote,
                &manifest.archive_file,
                rclone_conf,
            )
            .await?;

            if target.allow_remote_prune {
                if let Err(err) =
                    rclone_prune_remote(&target.rclone_remote, target.remote_keep_days, rclone_conf)
                        .await
                {
                    warn!(
                        target_id = %target.id,
                        error = %format!("{err:#}"),
                        "upload succeeded, but optional remote prune failed"
                    );
                }
            }

            Ok::<(), anyhow::Error>(())
        }
        .await;

        let duration_ms = started.elapsed().as_millis() as u64;

        match ship_result {
            Ok(()) => {
                retry_tracker.clear(&retry_key);
                state.mark_shipped(ShippedRecord {
                    backup_id: manifest.backup_id.clone(),
                    target_id: manifest.target_id.clone(),
                    archive_file: manifest.archive_file.clone(),
                    sha256: manifest.sha256.clone(),
                    size_bytes: manifest.size_bytes,
                    shipped_at: Utc::now(),
                });
                state.save(state_dir)?;
                stats.shipped += 1;

                info!(
                    target_id = %manifest.target_id,
                    archive = %manifest.archive_file,
                    size_bytes = manifest.size_bytes,
                    duration_ms,
                    "shipped encrypted backup archive to remote"
                );

                let payload = WebhookPayload {
                    event: "backup.shipped".to_string(),
                    status: "success".to_string(),
                    timestamp: Utc::now(),
                    target_id: manifest.target_id.clone(),
                    archive: manifest.archive_file.clone(),
                    size_bytes: manifest.size_bytes,
                    sha256: manifest.sha256.clone(),
                    duration_ms,
                    error: None,
                };
                if let Err(err) = send_webhook(&cfg.webhook, &payload).await {
                    warn!(
                        target_id = %manifest.target_id,
                        error = %format!("{err:#}"),
                        "backup shipped, but webhook notification failed"
                    );
                }
            }
            Err(err) => {
                stats.failed += 1;
                let (attempts, next_delay) = retry_tracker.record_failure(&retry_key);
                error!(
                    target_id = %manifest.target_id,
                    archive = %manifest.archive_file,
                    attempts,
                    next_retry_secs = next_delay.as_secs(),
                    error = %format!("{err:#}"),
                    "failed to ship backup archive"
                );

                let payload = WebhookPayload {
                    event: "backup.failed".to_string(),
                    status: "failure".to_string(),
                    timestamp: Utc::now(),
                    target_id: manifest.target_id.clone(),
                    archive: manifest.archive_file.clone(),
                    size_bytes: manifest.size_bytes,
                    sha256: manifest.sha256.clone(),
                    duration_ms,
                    error: Some(format!("{err:#}")),
                };
                if let Err(wh_err) = send_webhook(&cfg.webhook, &payload).await {
                    warn!(
                        target_id = %manifest.target_id,
                        error = %format!("{wh_err:#}"),
                        "failed to send failure webhook notification"
                    );
                }
            }
        }
    }

    Ok(stats)
}
