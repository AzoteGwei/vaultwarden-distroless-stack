use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use anyhow::{Context, Result, bail};
use tracing::warn;

/// Linux statfs f_type magic for over-the-wire NFS (`NFS_SUPER_MAGIC`).
pub const NFS_SUPER_MAGIC: i64 = 0x6969;

#[derive(Debug, Clone)]
pub struct FsInfo {
    pub f_type: i64,
    pub name: &'static str,
}

pub fn fs_type_name(f_type: i64) -> &'static str {
    match f_type {
        0x2fc1_2fc1 => "zfs",
        0xef53 => "ext2/ext3/ext4",
        0x9123_683e => "btrfs",
        0x5846_5342 => "xfs",
        0x0102_1994 => "tmpfs",
        0x794c_7630 => "overlayfs",
        0x6969 => "nfs",
        0xfe53_4d42 | 0xff53_4d42 => "smb/cifs",
        0x6573_5546 => "fuse",
        0x6165_676c => "pstore",
        _ => "unknown",
    }
}

pub fn inspect_filesystem(path: &Path) -> Result<FsInfo> {
    let c_path = CString::new(path.as_os_str().as_bytes())
        .with_context(|| format!("path '{}' contains interior NUL byte", path.display()))?;
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statfs(c_path.as_ptr(), &mut stat) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("statfs('{}') failed", path.display()));
    }
    let f_type = stat.f_type as i64;
    Ok(FsInfo {
        f_type,
        name: fs_type_name(f_type),
    })
}

/// Enforce the over-the-wire NFS circuit breaker.
/// Local ZFS datasets (POSIX ACL or NFSv4 ACL) report ZFS_SUPER_MAGIC and pass immediately.
/// True network NFS mounts report 0x6969 and are rejected unless ALLOW_UNSAFE_NFS=1 is set.
pub fn check_nfs_guard(data_dir: &Path) -> Result<FsInfo> {
    let info = inspect_filesystem(data_dir)?;
    if info.f_type == NFS_SUPER_MAGIC {
        let allow = std::env::var("ALLOW_UNSAFE_NFS")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        if allow {
            warn!(
                path = %data_dir.display(),
                f_type = format_args!("0x{:x}", info.f_type),
                "HIGH RISK: /data is on over-the-wire NFS (0x6969); proceeding only because ALLOW_UNSAFE_NFS=1 is set. SQLite WAL mmap over NFS can corrupt the database!"
            );
        } else {
            bail!(
                "refusing to run SQLite hot backup on over-the-wire NFS mount '{}' (f_type=0x{:x}). \
SQLite WAL mode relies on shared-memory (-shm) mmap which is unsafe over network NFS. \
Mount a local host path / ZFS dataset instead, or set ALLOW_UNSAFE_NFS=1 to override at your own risk.",
                data_dir.display(),
                info.f_type
            );
        }
    }
    Ok(info)
}
