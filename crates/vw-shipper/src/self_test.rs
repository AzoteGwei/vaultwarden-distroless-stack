use anyhow::{Context, Result};

use crate::rclone::rclone_version;

/// Build-time & runtime smoke test (`vw-shipper --self-test`):
/// 1. Verifies the static `rclone` binary executes (`rclone --version`).
/// 2. Verifies `reqwest` initializes TLS with system root certificates (`ca-certificates`).
pub async fn run_self_test() -> Result<()> {
    let rclone_ver = rclone_version()
        .await
        .context("self-test: rclone binary check failed")?;

    let _client = reqwest::Client::builder()
        .build()
        .context("self-test: failed to build HTTPS client with system TLS root certificates")?;

    println!("vw-shipper self-test PASSED (rclone={rclone_ver}, tls_roots=ok)");
    Ok(())
}
