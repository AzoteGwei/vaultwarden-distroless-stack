use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OpenFlags, backup};
use tracing::{debug, info};

/// Perform an online hot backup of a SQLite database using the native
/// `sqlite3_backup_step` C API via `rusqlite` (bundled SQLite).
/// Yields between page batches so Vaultwarden's writer is not starved.
pub fn hot_backup_sqlite(
    src_db: &Path,
    dst_db: &Path,
    busy_timeout_ms: u64,
    step_pages: i32,
    step_sleep_ms: u64,
) -> Result<()> {
    if !src_db.exists() {
        bail!(
            "SQLite database '{}' does not exist; check your /data volume mount",
            src_db.display()
        );
    }

    let started = Instant::now();
    let max_duration = Duration::from_secs(600);

    let src_conn = Connection::open_with_flags(
        src_db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| {
        format!(
            "failed to open source SQLite DB '{}' (note: SQLite WAL mode requires directory access for -shm/-wal)",
            src_db.display()
        )
    })?;
    src_conn
        .busy_timeout(Duration::from_millis(busy_timeout_ms))
        .context("failed to set sqlite busy_timeout on source connection")?;

    if dst_db.exists() {
        let _ = std::fs::remove_file(dst_db);
    }
    let mut dst_conn = Connection::open(dst_db)
        .with_context(|| format!("failed to create staging SQLite DB '{}'", dst_db.display()))?;

    let backup = backup::Backup::new(&src_conn, &mut dst_conn)
        .context("failed to initialize sqlite3_backup handle")?;

    let step_sleep = Duration::from_millis(step_sleep_ms);
    let mut total_steps = 0u64;

    loop {
        if started.elapsed() > max_duration {
            bail!(
                "SQLite hot backup timed out after {:?} ({} steps)",
                max_duration,
                total_steps
            );
        }

        match backup.step(step_pages) {
            Ok(backup::StepResult::Done) => {
                let progress = backup.progress();
                info!(
                    src = %src_db.display(),
                    pages = progress.pagecount,
                    duration_ms = started.elapsed().as_millis() as u64,
                    "SQLite hot backup completed"
                );
                break;
            }
            Ok(backup::StepResult::More) => {
                total_steps += 1;
                if total_steps % 50 == 0 {
                    let progress = backup.progress();
                    debug!(
                        remaining = progress.remaining,
                        pagecount = progress.pagecount,
                        "SQLite hot backup in progress"
                    );
                }
                if !step_sleep.is_zero() {
                    thread::sleep(step_sleep);
                }
            }
            Ok(backup::StepResult::Busy | backup::StepResult::Locked) => {
                debug!("SQLite source busy/locked during backup step, yielding");
                thread::sleep(Duration::from_millis(step_sleep_ms.max(25)));
            }
            Ok(_) => {
                thread::sleep(step_sleep);
            }
            Err(err) => {
                return Err(err).context("sqlite3_backup_step failed");
            }
        }
    }

    Ok(())
}
