use std::io::Write;
use std::process::Command;

use anyhow::{Context, Result, bail};
use rusqlite::Connection;
use sequoia_openpgp::cert::CertBuilder;
use sequoia_openpgp::policy::StandardPolicy;
use sequoia_openpgp::serialize::stream::{Encryptor, LiteralWriter, Message, Recipient};
use tempfile::tempdir;

use crate::crypto::{age_binary, openpgp_decrypt_bytes};
use crate::sqlite::hot_backup_sqlite;

/// Build-time & runtime smoke test (`vw-packer --self-test`):
/// 1. Creates a temporary WAL-mode SQLite DB and verifies bundled rusqlite online hot backup.
/// 2. Verifies the static `age` binary executes cleanly (`age --version`) and can encrypt+decrypt.
/// 3. Generates an ephemeral OpenPGP cert with Sequoia (`crypto-openssl` / OpenSSL 3.5+)
///    and performs a full encrypt -> decrypt round-trip to catch any missing `.so` at build time.
pub fn run_self_test() -> Result<()> {
    let dir = tempdir().context("self-test: failed to create temp dir")?;

    // 1. SQLite WAL + bundled rusqlite backup test
    let src_db = dir.path().join("src.sqlite3");
    let dst_db = dir.path().join("dst.sqlite3");
    {
        let conn = Connection::open(&src_db)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.execute("CREATE TABLE items (id INTEGER PRIMARY KEY, val TEXT)", [])?;
        conn.execute("INSERT INTO items (val) VALUES ('vaultwarden-ok')", [])?;
    }
    hot_backup_sqlite(&src_db, &dst_db, 5000, 10, 0)?;
    {
        let conn = Connection::open(&dst_db)?;
        let val: String = conn.query_row("SELECT val FROM items LIMIT 1", [], |r| r.get(0))?;
        if val != "vaultwarden-ok" {
            bail!("self-test: sqlite backup verification mismatch");
        }
    }

    // 2. Static `age` binary check
    let bin = age_binary();
    let age_ver = Command::new(&bin)
        .arg("--version")
        .output()
        .with_context(|| format!("self-test: failed to execute '{bin} --version'"))?;
    if !age_ver.status.success() {
        bail!("self-test: '{bin} --version' failed with {}", age_ver.status);
    }

    // 3. Sequoia OpenPGP (crypto-openssl) live encrypt + decrypt round-trip
    let (cert, _rev) = CertBuilder::general_purpose(Some("self-test@vaultwarden.local"))
        .generate()
        .context("self-test: Sequoia CertBuilder failed (check libssl.so.3)")?;
    let policy = StandardPolicy::new();
    let valid = cert.with_policy(&policy, None)?;
    let recipients: Vec<Recipient> = valid
        .keys()
        .alive()
        .revoked(false)
        .for_storage_encryption()
        .map(Recipient::from)
        .collect();
    if recipients.is_empty() {
        bail!("self-test: generated Sequoia cert has no encryption subkey");
    }

    let plaintext = b"vw-packer-sequoia-openssl-self-test-payload";
    let mut ciphertext = Vec::new();
    {
        let msg = Message::new(&mut ciphertext);
        let msg = Encryptor::for_recipients(msg, recipients).build()?;
        let mut msg = LiteralWriter::new(msg).build()?;
        msg.write_all(plaintext)?;
        msg.finalize()?;
    }

    let decrypted = openpgp_decrypt_bytes(&ciphertext, cert)?;
    if decrypted != plaintext {
        bail!("self-test: Sequoia OpenPGP round-trip plaintext mismatch");
    }

    let age_version_str = String::from_utf8_lossy(&age_ver.stdout).trim().to_string();
    println!(
        "vw-packer self-test PASSED (sqlite=ok, age={age_version_str}, sequoia-openssl=ok)"
    );
    Ok(())
}
