use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Local};
use cron::Schedule;
use serde::{Deserialize, Serialize};

pub const CONFIG_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupConfig {
    pub version: u32,
    #[serde(default)]
    pub schedule: ScheduleConfig,
    #[serde(default)]
    pub staging: StagingConfig,
    #[serde(default)]
    pub webhook: WebhookConfig,
    #[serde(default)]
    pub targets: Vec<TargetConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduleConfig {
    #[serde(default = "default_cron")]
    pub cron: String,
    #[serde(default = "default_sqlite_busy_timeout_ms")]
    pub sqlite_busy_timeout_ms: u64,
    #[serde(default = "default_sqlite_step_pages")]
    pub sqlite_step_pages: i32,
    #[serde(default = "default_sqlite_step_sleep_ms")]
    pub sqlite_step_sleep_ms: u64,
}

impl Default for ScheduleConfig {
    fn default() -> Self {
        Self {
            cron: default_cron(),
            sqlite_busy_timeout_ms: default_sqlite_busy_timeout_ms(),
            sqlite_step_pages: default_sqlite_step_pages(),
            sqlite_step_sleep_ms: default_sqlite_step_sleep_ms(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StagingConfig {
    #[serde(default = "default_staging_dir")]
    pub dir: PathBuf,
    #[serde(default = "default_retention_floor")]
    pub retention_floor: usize,
}

impl Default for StagingConfig {
    fn default() -> Self {
        Self {
            dir: default_staging_dir(),
            retention_floor: default_retention_floor(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum WebhookFormat {
    #[default]
    Json,
    Text,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebhookConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub format: WebhookFormat,
    #[serde(default)]
    pub auth_header: String,
    #[serde(default)]
    pub hmac_secret_env: String,
    #[serde(default = "default_webhook_timeout_secs")]
    pub timeout_secs: u64,
}

impl Default for WebhookConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            url: String::new(),
            format: WebhookFormat::Json,
            auth_header: String::new(),
            hmac_secret_env: String::new(),
            timeout_secs: default_webhook_timeout_secs(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EncryptorKind {
    Age,
    Openpgp,
}

impl EncryptorKind {
    pub fn file_extension(self) -> &'static str {
        match self {
            EncryptorKind::Age => "age",
            EncryptorKind::Openpgp => "pgp",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TargetConfig {
    pub id: String,
    pub encryptor: EncryptorKind,
    pub public_key_file: PathBuf,
    #[serde(default)]
    pub expected_fingerprint: Option<String>,
    pub rclone_remote: String,
    #[serde(default = "default_keep_local")]
    pub keep_local: usize,
    #[serde(default)]
    pub allow_remote_prune: bool,
    #[serde(default = "default_remote_keep_days")]
    pub remote_keep_days: u32,
}

fn default_cron() -> String {
    "0 3 * * *".to_string()
}

fn default_sqlite_busy_timeout_ms() -> u64 {
    5000
}

fn default_sqlite_step_pages() -> i32 {
    100
}

fn default_sqlite_step_sleep_ms() -> u64 {
    10
}

fn default_staging_dir() -> PathBuf {
    PathBuf::from("/staging")
}

fn default_retention_floor() -> usize {
    1
}

fn default_webhook_timeout_secs() -> u64 {
    15
}

fn default_keep_local() -> usize {
    7
}

fn default_remote_keep_days() -> u32 {
    30
}

/// Normalize a standard 5-field cron expression ("0 3 * * *") into a 6-field
/// expression ("0 0 3 * * *") accepted by the `cron` crate, while keeping
/// 6- or 7-field expressions intact.
pub fn parse_cron_schedule(expr: &str) -> Result<Schedule> {
    let trimmed = expr.trim();
    let field_count = trimmed.split_whitespace().count();
    let normalized = match field_count {
        5 => format!("0 {trimmed}"),
        6 | 7 => trimmed.to_string(),
        _ => bail!(
            "invalid cron expression '{expr}': expected 5, 6, or 7 whitespace-separated fields, got {field_count}"
        ),
    };
    Schedule::from_str(&normalized)
        .with_context(|| format!("failed to parse cron expression '{expr}' (normalized: '{normalized}')"))
}

/// Compute the next scheduled trigger time in local timezone (honors container `TZ`).
pub fn next_cron_trigger(expr: &str) -> Result<DateTime<Local>> {
    let schedule = parse_cron_schedule(expr)?;
    schedule
        .upcoming(Local)
        .next()
        .context("cron expression has no upcoming trigger time")
}

pub fn is_valid_target_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
}

impl BackupConfig {
    pub fn load_from_path(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let raw = std::fs::read_to_string(path).with_context(|| {
            format!(
                "failed to read config file '{}'; verify the bind mount and read permissions",
                path.display()
            )
        })?;
        let cfg: Self = toml::from_str(&raw)
            .with_context(|| format!("failed to parse TOML config '{}'", path.display()))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<()> {
        if self.version != CONFIG_VERSION {
            bail!(
                "unsupported backup.toml version {}: expected {}",
                self.version,
                CONFIG_VERSION
            );
        }

        parse_cron_schedule(&self.schedule.cron)?;

        if self.schedule.sqlite_step_pages <= 0 {
            bail!("schedule.sqlite_step_pages must be > 0");
        }
        if self.staging.retention_floor == 0 {
            bail!("staging.retention_floor must be >= 1 to prevent deleting the latest backup");
        }
        if self.targets.is_empty() {
            bail!("at least one [[targets]] entry must be configured in backup.toml");
        }

        if self.webhook.enabled {
            let url = self.webhook.url.trim();
            if !(url.starts_with("http://") || url.starts_with("https://")) {
                bail!("webhook.url must start with http:// or https:// when webhook.enabled = true");
            }
            if self.webhook.timeout_secs == 0 {
                bail!("webhook.timeout_secs must be > 0");
            }
        }

        let mut seen_ids = HashSet::new();
        for target in &self.targets {
            if !is_valid_target_id(&target.id) {
                bail!(
                    "invalid target id '{}': only lowercase ASCII [a-z0-9_-] (1..=64 chars) is allowed",
                    target.id
                );
            }
            if !seen_ids.insert(target.id.as_str()) {
                bail!("duplicate target id '{}' in backup.toml", target.id);
            }
            if target.public_key_file.as_os_str().is_empty() {
                bail!("target '{}' must specify public_key_file", target.id);
            }
            if target.rclone_remote.trim().is_empty() || !target.rclone_remote.contains(':') {
                bail!(
                    "target '{}' has invalid rclone_remote '{}': expected format '<remote>:<path>'",
                    target.id,
                    target.rclone_remote
                );
            }
            if target.allow_remote_prune && target.remote_keep_days == 0 {
                bail!(
                    "target '{}' has allow_remote_prune = true but remote_keep_days = 0",
                    target.id
                );
            }
        }

        Ok(())
    }

    pub fn find_target(&self, id: &str) -> Option<&TargetConfig> {
        self.targets.iter().find(|t| t.id == id)
    }

    pub fn effective_keep_local(&self, target: &TargetConfig) -> usize {
        target.keep_local.max(self.staging.retention_floor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_TOML: &str = r#"
version = 1

[schedule]
cron = "0 3 * * *"
sqlite_busy_timeout_ms = 5000
sqlite_step_pages = 100
sqlite_step_sleep_ms = 10

[staging]
dir = "/staging"
retention_floor = 1

[webhook]
enabled = true
url = "https://example.com/hook"
format = "json"
auth_header = ""
hmac_secret_env = "VW_WEBHOOK_HMAC_SECRET"
timeout_secs = 15

[[targets]]
id = "s3-cold"
encryptor = "age"
public_key_file = "/keys/s3-pq.pub"
rclone_remote = "r2:vw-backups/s3-cold"
keep_local = 7
allow_remote_prune = false
remote_keep_days = 30

[[targets]]
id = "onedrive-pgp"
encryptor = "openpgp"
public_key_file = "/keys/backup.asc"
expected_fingerprint = "ABCD1234"
rclone_remote = "od:VaultwardenBackups"
keep_local = 3
allow_remote_prune = false
"#;

    #[test]
    fn parses_valid_config() {
        let cfg: BackupConfig = toml::from_str(SAMPLE_TOML).expect("valid toml");
        cfg.validate().expect("valid config");
        assert_eq!(cfg.targets.len(), 2);
        assert_eq!(cfg.targets[0].encryptor, EncryptorKind::Age);
        assert_eq!(cfg.targets[1].encryptor, EncryptorKind::Openpgp);
        assert_eq!(cfg.effective_keep_local(&cfg.targets[0]), 7);
    }

    #[test]
    fn rejects_invalid_target_id() {
        let bad = SAMPLE_TOML.replace("s3-cold", "../evil");
        let cfg: BackupConfig = toml::from_str(&bad).unwrap();
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn parses_five_and_six_field_cron() {
        assert!(parse_cron_schedule("0 3 * * *").is_ok());
        assert!(parse_cron_schedule("30 0 3 * * *").is_ok());
        assert!(parse_cron_schedule("0 3 *").is_err());
    }
}
