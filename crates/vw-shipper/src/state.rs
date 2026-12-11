use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use vw_common::manifest::atomic_write_file;

const STATE_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShippedRecord {
    pub backup_id: String,
    pub target_id: String,
    pub archive_file: String,
    pub sha256: String,
    pub size_bytes: u64,
    pub shipped_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShippedState {
    pub schema_version: u32,
    /// Indexed by "<target_id>:<sha256>" for idempotent deduplication.
    pub records: BTreeMap<String, ShippedRecord>,
}

impl Default for ShippedState {
    fn default() -> Self {
        Self {
            schema_version: STATE_SCHEMA_VERSION,
            records: BTreeMap::new(),
        }
    }
}

impl ShippedState {
    pub fn state_file_path(state_dir: &Path) -> PathBuf {
        state_dir.join("shipped.json")
    }

    pub fn load(state_dir: &Path) -> Result<Self> {
        let path = Self::state_file_path(state_dir);
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(&path)
            .with_context(|| format!("failed to read shipper state '{}'", path.display()))?;
        let state: Self = serde_json::from_str(&raw)
            .with_context(|| format!("failed to parse shipper state JSON '{}'", path.display()))?;
        Ok(state)
    }

    pub fn save(&self, state_dir: &Path) -> Result<()> {
        let final_path = Self::state_file_path(state_dir);
        let tmp_path = state_dir.join(format!(".shipped.json.{}.part", std::process::id()));
        let bytes = serde_json::to_vec_pretty(self)
            .context("failed to serialize shipper state")?;
        atomic_write_file(&tmp_path, &final_path, &bytes)
    }

    pub fn record_key(target_id: &str, sha256: &str) -> String {
        format!("{target_id}:{sha256}")
    }

    pub fn is_shipped(&self, target_id: &str, sha256: &str) -> bool {
        self.records
            .contains_key(&Self::record_key(target_id, sha256))
    }

    pub fn mark_shipped(&mut self, record: ShippedRecord) {
        let key = Self::record_key(&record.target_id, &record.sha256);
        self.records.insert(key, record);
    }
}

/// Exponential backoff tracker for failed uploads: 1m -> 5m -> 15m -> 1h.
#[derive(Debug, Default)]
pub struct RetryTracker {
    entries: HashMap<String, (u32, Instant)>,
}

impl RetryTracker {
    pub fn backoff_duration(attempt: u32) -> Duration {
        match attempt {
            0 | 1 => Duration::from_secs(60),
            2 => Duration::from_secs(5 * 60),
            3 => Duration::from_secs(15 * 60),
            _ => Duration::from_secs(60 * 60),
        }
    }

    pub fn can_attempt(&self, key: &str) -> bool {
        match self.entries.get(key) {
            None => true,
            Some((_, next_at)) => Instant::now() >= *next_at,
        }
    }

    pub fn record_failure(&mut self, key: &str) -> (u32, Duration) {
        let attempts = self.entries.get(key).map(|(a, _)| a + 1).unwrap_or(1);
        let delay = Self::backoff_duration(attempts);
        self.entries
            .insert(key.to_string(), (attempts, Instant::now() + delay));
        (attempts, delay)
    }

    pub fn clear(&mut self, key: &str) {
        self.entries.remove(key);
    }
}
