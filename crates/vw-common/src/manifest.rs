use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::EncryptorKind;

pub const MANIFEST_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BackupManifest {
    pub schema_version: u32,
    pub backup_id: String,
    pub target_id: String,
    pub created_at: DateTime<Utc>,
    pub archive_file: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub encryptor: EncryptorKind,
    pub source_files_count: usize,
}

impl BackupManifest {
    pub fn load_from_path(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let data = fs::read_to_string(path)
            .with_context(|| format!("failed to read manifest '{}'", path.display()))?;
        let manifest: Self = serde_json::from_str(&data)
            .with_context(|| format!("failed to parse manifest JSON '{}'", path.display()))?;
        if manifest.schema_version != MANIFEST_SCHEMA_VERSION {
            anyhow::bail!(
                "unsupported manifest schema_version {} in '{}'",
                manifest.schema_version,
                path.display()
            );
        }
        Ok(manifest)
    }
}

/// Compute lowercase hex SHA-256 of a file on disk using streaming reads.
pub fn sha256_file(path: impl AsRef<Path>) -> Result<(String, u64)> {
    let path = path.as_ref();
    let mut file = File::open(path)
        .with_context(|| format!("failed to open '{}' for SHA-256", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = file
            .read(&mut buf)
            .with_context(|| format!("failed reading '{}' for SHA-256", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((hex::encode(hasher.finalize()), total))
}

/// Atomically write bytes to `final_path` via `tmp_path` on the same filesystem:
/// write -> flush -> fsync(file) -> rename -> fsync(parent_dir).
/// Never calls chmod/chown to stay compatible with ZFS aclmode=restricted.
pub fn atomic_write_file(tmp_path: &Path, final_path: &Path, content: &[u8]) -> Result<()> {
    if let Some(parent) = tmp_path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create temp dir '{}'", parent.display()))?;
    }
    if let Some(parent) = final_path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create destination dir '{}'", parent.display()))?;
    }

    {
        let mut f = File::create(tmp_path)
            .with_context(|| format!("failed to create temp file '{}'", tmp_path.display()))?;
        f.write_all(content)
            .with_context(|| format!("failed to write temp file '{}'", tmp_path.display()))?;
        f.sync_all()
            .with_context(|| format!("failed to fsync temp file '{}'", tmp_path.display()))?;
    }

    fs::rename(tmp_path, final_path).with_context(|| {
        format!(
            "failed to atomically rename '{}' -> '{}'",
            tmp_path.display(),
            final_path.display()
        )
    })?;

    if let Some(parent) = final_path.parent() {
        sync_dir(parent)?;
    }

    Ok(())
}

/// Call fsync on a directory file descriptor to make renames durable.
pub fn sync_dir(dir: &Path) -> Result<()> {
    let f = File::open(dir)
        .with_context(|| format!("failed to open directory '{}' for fsync", dir.display()))?;
    // Some filesystems (e.g. certain virtual filesystems) return EINVAL on dir fsync.
    if let Err(err) = f.sync_all() {
        if err.kind() != io::ErrorKind::InvalidInput {
            return Err(err).with_context(|| format!("failed to fsync dir '{}'", dir.display()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn atomic_write_and_sha256_roundtrip() {
        let dir = tempdir().unwrap();
        let tmp = dir.path().join("test.json.part");
        let dst = dir.path().join("test.json");
        let manifest = BackupManifest {
            schema_version: MANIFEST_SCHEMA_VERSION,
            backup_id: "20261211T030000Z-s3".to_string(),
            target_id: "s3".to_string(),
            created_at: Utc::now(),
            archive_file: "vw-20261211T030000Z.tar.zst.age".to_string(),
            size_bytes: 1234,
            sha256: "abcd".to_string(),
            encryptor: EncryptorKind::Age,
            source_files_count: 3,
        };
        let bytes = serde_json::to_vec_pretty(&manifest).unwrap();
        atomic_write_file(&tmp, &dst, &bytes).unwrap();
        assert!(!tmp.exists());
        assert!(dst.exists());

        let loaded = BackupManifest::load_from_path(&dst).unwrap();
        assert_eq!(loaded, manifest);

        let (digest, size) = sha256_file(&dst).unwrap();
        assert_eq!(size, bytes.len() as u64);
        assert_eq!(digest.len(), 64);
    }
}
