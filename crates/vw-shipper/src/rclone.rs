use std::path::Path;

use anyhow::{Context, Result, bail};
use tokio::process::Command;

pub fn rclone_binary() -> String {
    std::env::var("RCLONE_BIN").unwrap_or_else(|_| "rclone".to_string())
}

pub async fn rclone_version() -> Result<String> {
    let bin = rclone_binary();
    let out = Command::new(&bin)
        .arg("--version")
        .output()
        .await
        .with_context(|| format!("failed to run '{bin} --version'"))?;
    if !out.status.success() {
        bail!("'{bin} --version' exited with {}", out.status);
    }
    let first_line = String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .unwrap_or("rclone")
        .trim()
        .to_string();
    Ok(first_line)
}

/// Upload a single encrypted archive via `rclone copyto` (Append-Only friendly).
pub async fn rclone_copyto(
    local_file: &Path,
    rclone_remote: &str,
    archive_file: &str,
    rclone_conf: &Path,
) -> Result<()> {
    let bin = rclone_binary();
    let remote_base = rclone_remote.trim_end_matches('/');
    let remote_dest = format!("{remote_base}/{archive_file}");

    let out = Command::new(&bin)
        .arg("copyto")
        .arg(local_file)
        .arg(&remote_dest)
        .arg("--config")
        .arg(rclone_conf)
        .output()
        .await
        .with_context(|| format!("failed to spawn '{bin} copyto'"))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!(
            "rclone copyto '{}' -> '{}' failed ({}): {}",
            local_file.display(),
            remote_dest,
            out.status,
            stderr.trim()
        );
    }
    Ok(())
}

/// Prune old remote files ONLY when explicitly opted-in via `allow_remote_prune = true`.
pub async fn rclone_prune_remote(
    rclone_remote: &str,
    keep_days: u32,
    rclone_conf: &Path,
) -> Result<()> {
    let bin = rclone_binary();
    let min_age = format!("{keep_days}d");
    let out = Command::new(&bin)
        .arg("delete")
        .arg("--min-age")
        .arg(&min_age)
        .arg("--max-depth")
        .arg("1")
        .arg("--include")
        .arg("vw-*.tar.zst.*")
        .arg(rclone_remote)
        .arg("--config")
        .arg(rclone_conf)
        .output()
        .await
        .with_context(|| format!("failed to spawn '{bin} delete'"))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!(
            "rclone delete --min-age {min_age} '{rclone_remote}' failed ({}): {}",
            out.status,
            stderr.trim()
        );
    }
    Ok(())
}

/// Check remote configuration & basic connectivity during preflight.
pub async fn rclone_check_remote(rclone_remote: &str, rclone_conf: &Path) -> Result<()> {
    let bin = rclone_binary();
    let remote_name = rclone_remote
        .split_once(':')
        .map(|(r, _)| format!("{r}:"))
        .unwrap_or_else(|| rclone_remote.to_string());

    let out = Command::new(&bin)
        .arg("listremotes")
        .arg("--config")
        .arg(rclone_conf)
        .output()
        .await
        .with_context(|| format!("failed to run '{bin} listremotes'"))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!("rclone listremotes failed ({}): {}", out.status, stderr.trim());
    }

    let remotes_stdout = String::from_utf8_lossy(&out.stdout);
    let found = remotes_stdout
        .lines()
        .any(|line| line.trim().eq_ignore_ascii_case(&remote_name));
    if !found {
        bail!(
            "rclone remote '{}' not found in '{}'",
            remote_name,
            rclone_conf.display()
        );
    }

    // Light connectivity probe (lsd on remote root with short timeout).
    let probe = Command::new(&bin)
        .arg("lsd")
        .arg(&remote_name)
        .arg("--max-depth")
        .arg("1")
        .arg("--contimeout")
        .arg("10s")
        .arg("--timeout")
        .arg("15s")
        .arg("--retries")
        .arg("1")
        .arg("--config")
        .arg(rclone_conf)
        .output()
        .await
        .with_context(|| format!("failed to run '{bin} lsd' connectivity check"))?;

    if !probe.status.success() {
        let stderr = String::from_utf8_lossy(&probe.stderr);
        bail!(
            "rclone connectivity probe to '{}' failed: {}",
            remote_name,
            stderr.trim()
        );
    }

    Ok(())
}
