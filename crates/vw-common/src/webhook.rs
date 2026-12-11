use std::time::Duration;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use reqwest::Client;
use serde::Serialize;
use sha2::Sha256;

use crate::config::{WebhookConfig, WebhookFormat};

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Clone, Serialize)]
pub struct WebhookPayload {
    pub event: String,
    pub status: String,
    pub timestamp: DateTime<Utc>,
    pub target_id: String,
    pub archive: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub duration_ms: u64,
    pub error: Option<String>,
}

impl WebhookPayload {
    pub fn to_human_text(&self) -> String {
        match &self.error {
            Some(err) => format!(
                "[{}] {} target={} archive={} duration={}ms error={}",
                self.status.to_uppercase(),
                self.event,
                self.target_id,
                self.archive,
                self.duration_ms,
                err
            ),
            None => format!(
                "[{}] {} target={} archive={} size={}B sha256={} duration={}ms",
                self.status.to_uppercase(),
                self.event,
                self.target_id,
                self.archive,
                self.size_bytes,
                &self.sha256.chars().take(12).collect::<String>(),
                self.duration_ms
            ),
        }
    }
}

pub fn compute_hmac_signature(secret: &str, body: &[u8]) -> Result<String> {
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).context("invalid HMAC secret key")?;
    mac.update(body);
    let result = mac.finalize().into_bytes();
    Ok(format!("sha256={}", hex::encode(result)))
}

pub async fn send_webhook(cfg: &WebhookConfig, payload: &WebhookPayload) -> Result<()> {
    if !cfg.enabled {
        return Ok(());
    }

    let client = Client::builder()
        .timeout(Duration::from_secs(cfg.timeout_secs))
        .build()
        .context("failed to initialize HTTP client for webhook")?;

    let (content_type, body_bytes) = match cfg.format {
        WebhookFormat::Json => (
            "application/json",
            serde_json::to_vec(payload).context("failed to serialize webhook JSON payload")?,
        ),
        WebhookFormat::Text => ("text/plain; charset=utf-8", payload.to_human_text().into_bytes()),
    };

    let mut req = client
        .post(&cfg.url)
        .header("Content-Type", content_type)
        .header("User-Agent", format!("vw-shipper/{}", env!("CARGO_PKG_VERSION")));

    let auth_value = std::env::var("VW_WEBHOOK_AUTH")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            if cfg.auth_header.trim().is_empty() {
                None
            } else {
                Some(cfg.auth_header.clone())
            }
        });

    if let Some(auth) = auth_value {
        req = req.header("Authorization", auth);
    }

    if !cfg.hmac_secret_env.trim().is_empty() {
        if let Ok(secret) = std::env::var(&cfg.hmac_secret_env) {
            if !secret.is_empty() {
                let sig = compute_hmac_signature(&secret, &body_bytes)?;
                req = req.header("X-Signature-256", sig);
            }
        }
    }

    let resp = req
        .body(body_bytes)
        .send()
        .await
        .with_context(|| format!("webhook POST to '{}' failed", cfg.url))?;

    let status = resp.status();
    if !status.is_success() {
        let err_body = resp.text().await.unwrap_or_default();
        anyhow::bail!(
            "webhook endpoint '{}' returned HTTP {}: {}",
            cfg.url,
            status,
            err_body.chars().take(256).collect::<String>()
        );
    }

    Ok(())
}
