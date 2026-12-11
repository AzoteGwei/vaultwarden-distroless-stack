use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use chrono::Utc;
use tracing::{info, warn};

use vw_common::config::{BackupConfig, TargetConfig};
use vw_common::manifest::{BackupManifest, MANIFEST_SCHEMA_VERSION, atomic_write_file, sync_dir};

use crate::crypto::TargetStreamEncryptor;
use crate::fs_guard::check_nfs_guard;
use crate::sqlite::hot_backup_sqlite;

/// Fan-out writer that mirrors compressed archive bytes to all target encryptors in a single pass.
struct TeeWriter {
    writers: Vec<(String, TargetStreamEncryptor)>,
}

impl Write for TeeWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        for (target_id, writer) in &mut self.writers {
            writer.write_all(buf).map_err(|e| {
                io::Error::new(
                    e.kind(),
                    format!("encryptor write failed for target '{target_id}': {e}"),
                )
            })?;
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        for (target_id, writer) in &mut self.writers {
            writer.flush().map_err(|e| {
                io::Error::new(
                    e.kind(),
                    format!("encryptor flush failed for target '{target_id}': {e}"),
                )
            })?;
        }
        Ok(())
    }
}

struct TargetRuntime {
    target: TargetConfig,
    archive_name: String,
    part_path: PathBuf,
    ready_archive_path: PathBuf,
    manifest_part_path: PathBuf,
    ready_manifest_path: PathBuf,
}

/// Execute one complete backup cycle:
/// 1. Check NFS circuit breaker on `data_dir`.
/// 2. Hot-backup SQLite to `tmp_dir` (tmpfs).
/// 3. Stream tar -> zstd(3) -> TeeWriter -> per-target encryptors (plaintext archive never touches disk).
/// 4. POSIX atomic commit (.part -> fsync -> rename -> manifest.json -> fsync(dir)).
/// 5. Local GC per target honoring `max(keep_local, retention_floor)`.
pub fn run_backup_once(
    cfg: &BackupConfig,
    data_dir: &Path,
    tmp_dir: &Path,
) -> Result<Vec<BackupManifest>> {
    let started = Instant::now();
    check_nfs_guard(data_dir)?;

    let now = Utc::now();
    let ts = now.format("%Y%m%dT%H%M%SZ").to_string();

    // 1. Hot-backup SQLite into tmpfs.
    fs::create_dir_all(tmp_dir)
        .with_context(|| format!("failed to create tmp dir '{}'", tmp_dir.display()))?;
    let staging_db = tmp_dir.join(format!("db-{ts}.sqlite3"));
    let src_db = data_dir.join("db.sqlite3");
    hot_backup_sqlite(
        &src_db,
        &staging_db,
        cfg.schedule.sqlite_busy_timeout_ms,
        cfg.schedule.sqlite_step_pages,
        cfg.schedule.sqlite_step_sleep_ms,
    )?;

    // Ensure temp SQLite snapshot is removed regardless of outcome.
    let result = execute_streaming_pipeline(cfg, data_dir, &staging_db, &ts, now);
    let _ = fs::remove_file(&staging_db);

    let manifests = result?;
    let duration_ms = started.elapsed().as_millis() as u64;
    info!(
        targets = manifests.len(),
        duration_ms,
        "backup cycle completed across all targets"
    );
    Ok(manifests)
}

fn execute_streaming_pipeline(
    cfg: &BackupConfig,
    data_dir: &Path,
    staging_db: &Path,
    ts: &str,
    created_at: chrono::DateTime<Utc>,
) -> Result<Vec<BackupManifest>> {
    let mut runtimes = Vec::with_capacity(cfg.targets.len());
    let mut writers = Vec::with_capacity(cfg.targets.len());

    for target in &cfg.targets {
        let ext = target.encryptor.file_extension();
        let archive_name = format!("vw-{ts}.tar.zst.{ext}");
        let tmp_target_dir = cfg.staging.dir.join(".tmp").join(&target.id);
        let ready_target_dir = cfg.staging.dir.join("ready").join(&target.id);
        fs::create_dir_all(&tmp_target_dir).with_context(|| {
            format!(
                "failed to create staging tmp dir '{}'",
                tmp_target_dir.display()
            )
        })?;
        fs::create_dir_all(&ready_target_dir).with_context(|| {
            format!(
                "failed to create staging ready dir '{}'",
                ready_target_dir.display()
            )
        })?;

        let part_path = tmp_target_dir.join(format!("{archive_name}.part"));
        let ready_archive_path = ready_target_dir.join(&archive_name);
        let manifest_part_path = tmp_target_dir.join(format!("{ts}.manifest.json.part"));
        let ready_manifest_path = ready_target_dir.join(format!("{ts}.manifest.json"));

        let encryptor = TargetStreamEncryptor::start(
            target.encryptor,
            &target.public_key_file,
            target.expected_fingerprint.as_deref(),
            &part_path,
        )
        .with_context(|| format!("failed to start encryptor for target '{}'", target.id))?;

        writers.push((target.id.clone(), encryptor));
        runtimes.push(TargetRuntime {
            target: target.clone(),
            archive_name,
            part_path,
            ready_archive_path,
            manifest_part_path,
            ready_manifest_path,
        });
    }

    let tee = TeeWriter { writers };
    let zstd_enc = zstd::stream::write::Encoder::new(tee, 3)
        .context("failed to initialize zstd level-3 streaming encoder")?;
    let mut tar_builder = tar::Builder::new(zstd_enc);

    let source_files_count = append_vaultwarden_files(&mut tar_builder, data_dir, staging_db)?;

    let zstd_enc = tar_builder
        .into_inner()
        .context("failed to finalize tar archive stream")?;
    let tee = zstd_enc
        .finish()
        .context("failed to finalize zstd compression stream")?;

    // Finalize all encryptors (flush + fsync), then POSIX atomic rename archive & manifest.
    let mut manifests = Vec::with_capacity(runtimes.len());
    for ((_id, encryptor), rt) in tee.writers.into_iter().zip(runtimes.into_iter()) {
        let stats = encryptor
            .finish()
            .with_context(|| format!("failed to finalize encryption for target '{}'", rt.target.id))?;

        fs::rename(&rt.part_path, &rt.ready_archive_path).with_context(|| {
            format!(
                "failed to atomically commit '{}' -> '{}'",
                rt.part_path.display(),
                rt.ready_archive_path.display()
            )
        })?;

        let manifest = BackupManifest {
            schema_version: MANIFEST_SCHEMA_VERSION,
            backup_id: format!("{ts}-{}", rt.target.id),
            target_id: rt.target.id.clone(),
            created_at,
            archive_file: rt.archive_name.clone(),
            size_bytes: stats.size_bytes,
            sha256: stats.sha256,
            encryptor: rt.target.encryptor,
            source_files_count,
        };

        let manifest_bytes =
            serde_json::to_vec_pretty(&manifest).context("failed to serialize manifest.json")?;
        atomic_write_file(&rt.manifest_part_path, &rt.ready_manifest_path, &manifest_bytes)?;

        if let Some(ready_dir) = rt.ready_manifest_path.parent() {
            sync_dir(ready_dir)?;
        }

        info!(
            target_id = %manifest.target_id,
            archive = %manifest.archive_file,
            size_bytes = manifest.size_bytes,
            sha256 = %manifest.sha256,
            source_files_count = manifest.source_files_count,
            "committed encrypted backup archive and manifest"
        );

        let keep = cfg.effective_keep_local(&rt.target);
        if let Err(err) = gc_target_ready_dir(
            &cfg.staging.dir.join("ready").join(&rt.target.id),
            keep,
        ) {
            warn!(
                target_id = %rt.target.id,
                error = %err,
                "local GC encountered an error"
            );
        }

        manifests.push(manifest);
    }

    Ok(manifests)
}

fn append_vaultwarden_files<W: Write>(
    tar: &mut tar::Builder<W>,
    data_dir: &Path,
    staging_db: &Path,
) -> Result<usize> {
    let mut count = 0usize;

    // 1. Hot-backed-up db.sqlite3
    tar.append_path_with_name(staging_db, "db.sqlite3")
        .with_context(|| format!("failed to archive '{}'", staging_db.display()))?;
    count += 1;

    // 2. rsa_key* files in data_dir
    for entry in fs::read_dir(data_dir)
        .with_context(|| format!("failed to read data dir '{}'", data_dir.display()))?
    {
        let entry = entry?;
        let file_name = entry.file_name();
        let name_str = file_name.to_string_lossy();
        if name_str.starts_with("rsa_key") && entry.file_type()?.is_file() {
            tar.append_path_with_name(entry.path(), name_str.as_ref())
                .with_context(|| format!("failed to archive '{}'", entry.path().display()))?;
            count += 1;
        }
    }

    // 3. config.json (optional)
    let config_json = data_dir.join("config.json");
    if config_json.is_file() {
        tar.append_path_with_name(&config_json, "config.json")
            .with_context(|| format!("failed to archive '{}'", config_json.display()))?;
        count += 1;
    }

    // 4. attachments/ and sends/ (optional directories)
    for subdir in ["attachments", "sends"] {
        let dir_path = data_dir.join(subdir);
        if dir_path.is_dir() {
            count += append_dir_recursive(tar, &dir_path, Path::new(subdir))?;
        }
    }

    Ok(count)
}

fn append_dir_recursive<W: Write>(
    tar: &mut tar::Builder<W>,
    src_dir: &Path,
    rel_prefix: &Path,
) -> Result<usize> {
    let mut count = 0usize;
    let mut entries: Vec<_> = fs::read_dir(src_dir)
        .with_context(|| format!("failed to read directory '{}'", src_dir.display()))?
        .collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let path = entry.path();
        let rel = rel_prefix.join(entry.file_name());
        let ft = entry.file_type()?;
        if ft.is_dir() {
            count += append_dir_recursive(tar, &path, &rel)?;
        } else if ft.is_file() {
            tar.append_path_with_name(&path, &rel)
                .with_context(|| format!("failed to archive '{}'", path.display()))?;
            count += 1;
        }
    }
    Ok(count)
}

/// Remove old backups beyond `keep_count`, sorted ascending by manifest filename (UTC timestamp).
/// Never removes the newest `keep_count` (>= retention_floor >= 1) items.
pub fn gc_target_ready_dir(ready_dir: &Path, keep_count: usize) -> Result<usize> {
    if keep_count == 0 {
        bail!("GC keep_count must be >= 1");
    }
    if !ready_dir.is_dir() {
        return Ok(0);
    }

    let mut manifests: Vec<PathBuf> = fs::read_dir(ready_dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.ends_with(".manifest.json"))
                .unwrap_or(false)
        })
        .collect();

    manifests.sort();

    if manifests.len() <= keep_count {
        return Ok(0);
    }

    let to_remove = manifests.len() - keep_count;
    let mut removed = 0usize;
    for manifest_path in manifests.into_iter().take(to_remove) {
        if let Ok(manifest) = BackupManifest::load_from_path(&manifest_path) {
            let archive_path = ready_dir.join(&manifest.archive_file);
            if archive_path.exists() {
                let _ = fs::remove_file(&archive_path);
            }
        }
        if fs::remove_file(&manifest_path).is_ok() {
            removed += 1;
        }
    }
    if removed > 0 {
        let _ = sync_dir(ready_dir);
        info!(
            dir = %ready_dir.display(),
            removed,
            retained = keep_count,
            "local staging GC pruned old backups"
        );
    }
    Ok(removed)
}
