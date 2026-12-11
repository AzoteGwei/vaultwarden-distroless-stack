use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use anyhow::{Context, Result, bail};
use sequoia_openpgp::cert::Cert;
use sequoia_openpgp::crypto::SessionKey;
use sequoia_openpgp::parse::Parse;
use sequoia_openpgp::parse::stream::{
    DecryptionHelper, DecryptorBuilder, MessageStructure, VerificationHelper,
};
use sequoia_openpgp::policy::StandardPolicy;
use sequoia_openpgp::serialize::stream::{Encryptor, LiteralWriter, Message, Recipient};
use sequoia_openpgp::types::SymmetricAlgorithm;
use sequoia_openpgp::{KeyHandle, packet};
use sha2::{Digest, Sha256};

use vw_common::config::EncryptorKind;

pub fn age_binary() -> String {
    std::env::var("AGE_BIN").unwrap_or_else(|_| "age".to_string())
}

#[derive(Debug, Clone)]
pub struct KeyInspection {
    pub kind_label: String,
    pub fingerprint: String,
}

/// Validate an age recipients file and identify whether it contains post-quantum (age1pq1...) keys.
pub fn inspect_age_public_key(path: &Path) -> Result<KeyInspection> {
    let content = fs::read_to_string(path)
        .with_context(|| format!("failed to read age public key file '{}'", path.display()))?;
    let mut keys = Vec::new();
    let mut has_pq = false;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with("age1pq1") {
            has_pq = true;
            keys.push(trimmed.to_string());
        } else if trimmed.starts_with("age1") {
            keys.push(trimmed.to_string());
        } else {
            bail!(
                "invalid line in age public key file '{}': expected 'age1...' or 'age1pq1...' recipient",
                path.display()
            );
        }
    }
    if keys.is_empty() {
        bail!(
            "age public key file '{}' contains no valid recipients",
            path.display()
        );
    }

    let mut hasher = Sha256::new();
    for k in &keys {
        hasher.update(k.as_bytes());
        hasher.update(b"\n");
    }
    let fp = hex::encode(hasher.finalize());
    let kind_label = if has_pq {
        format!("age-pq ({} recipient(s))", keys.len())
    } else {
        format!("age-x25519 ({} recipient(s))", keys.len())
    };
    Ok(KeyInspection {
        kind_label,
        fingerprint: format!("sha256:{fp}"),
    })
}

/// Validate an OpenPGP public key file (.asc or binary) via Sequoia, checking that
/// it has at least one valid encryption-capable subkey and optionally matches `expected_fingerprint`.
pub fn inspect_openpgp_public_key(
    path: &Path,
    expected_fingerprint: Option<&str>,
) -> Result<KeyInspection> {
    let cert = Cert::from_file(path)
        .with_context(|| format!("failed to parse OpenPGP public key '{}'", path.display()))?;
    let policy = StandardPolicy::new();
    let valid_cert = cert
        .with_policy(&policy, None)
        .with_context(|| format!("OpenPGP certificate '{}' is not valid under StandardPolicy", path.display()))?;

    let enc_keys: Vec<_> = valid_cert
        .keys()
        .alive()
        .revoked(false)
        .for_storage_encryption()
        .collect();
    if enc_keys.is_empty() {
        bail!(
            "OpenPGP certificate '{}' has no valid, non-revoked encryption-capable subkey",
            path.display()
        );
    }

    let fp_hex = cert.fingerprint().to_hex().to_uppercase();
    if let Some(expected) = expected_fingerprint {
        let norm_expected: String = expected
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
            .to_uppercase();
        if !norm_expected.is_empty() && fp_hex != norm_expected {
            bail!(
                "OpenPGP fingerprint mismatch for '{}': got {}, expected {}",
                path.display(),
                fp_hex,
                norm_expected
            );
        }
    }

    let version = cert.primary_key().key().version();
    let kind_label = match version {
        6 => "openpgp-v6 (RFC 9580 / PQC-ready)".to_string(),
        4 => "openpgp-v4 (RFC 4880 classic GPG)".to_string(),
        other => format!("openpgp-v{other}"),
    };

    Ok(KeyInspection {
        kind_label,
        fingerprint: fp_hex,
    })
}

/// Shared file writer that computes streaming SHA-256 and byte count while writing,
/// allowing `'static` ownership inside Sequoia's `Message` stream.
struct SharedWriterInner {
    writer: BufWriter<File>,
    hasher: Sha256,
    bytes_written: u64,
}

#[derive(Clone)]
struct SharedHashingFileWriter {
    inner: Arc<Mutex<SharedWriterInner>>,
}

impl SharedHashingFileWriter {
    fn create(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create directory '{}'", parent.display()))?;
        }
        let file = File::create(path)
            .with_context(|| format!("failed to create part file '{}'", path.display()))?;
        Ok(Self {
            inner: Arc::new(Mutex::new(SharedWriterInner {
                writer: BufWriter::with_capacity(64 * 1024, file),
                hasher: Sha256::new(),
                bytes_written: 0,
            })),
        })
    }

    fn finalize_and_sync(&self) -> Result<(String, u64)> {
        let mut guard = self.inner.lock().expect("writer mutex poisoned");
        guard.writer.flush().context("failed to flush output buffer")?;
        guard
            .writer
            .get_ref()
            .sync_all()
            .context("failed to fsync encrypted part file")?;
        let digest = hex::encode(guard.hasher.clone().finalize());
        let bytes = guard.bytes_written;
        Ok((digest, bytes))
    }
}

impl Write for SharedHashingFileWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut guard = self.inner.lock().expect("writer mutex poisoned");
        let n = guard.writer.write(buf)?;
        guard.hasher.update(&buf[..n]);
        guard.bytes_written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut guard = self.inner.lock().expect("writer mutex poisoned");
        guard.writer.flush()
    }
}

pub struct EncryptedOutputStats {
    pub sha256: String,
    pub size_bytes: u64,
}

pub enum TargetStreamEncryptor {
    Age(AgeStreamEncryptor),
    OpenPgp(OpenPgpStreamEncryptor),
}

impl TargetStreamEncryptor {
    pub fn start(
        kind: EncryptorKind,
        public_key_file: &Path,
        expected_fingerprint: Option<&str>,
        part_path: &Path,
    ) -> Result<Self> {
        match kind {
            EncryptorKind::Age => {
                inspect_age_public_key(public_key_file)?;
                Ok(Self::Age(AgeStreamEncryptor::start(
                    public_key_file,
                    part_path,
                )?))
            }
            EncryptorKind::Openpgp => {
                inspect_openpgp_public_key(public_key_file, expected_fingerprint)?;
                Ok(Self::OpenPgp(OpenPgpStreamEncryptor::start(
                    public_key_file,
                    part_path,
                )?))
            }
        }
    }

    pub fn finish(self) -> Result<EncryptedOutputStats> {
        match self {
            Self::Age(enc) => enc.finish(),
            Self::OpenPgp(enc) => enc.finish(),
        }
    }
}

impl Write for TargetStreamEncryptor {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Age(enc) => enc.write(buf),
            Self::OpenPgp(enc) => enc.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Age(enc) => enc.flush(),
            Self::OpenPgp(enc) => enc.flush(),
        }
    }
}

pub struct AgeStreamEncryptor {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    pump_handle: Option<JoinHandle<Result<(String, u64)>>>,
}

impl AgeStreamEncryptor {
    pub fn start(public_key_file: &Path, part_path: &Path) -> Result<Self> {
        let bin = age_binary();
        let mut child = Command::new(&bin)
            .arg("-R")
            .arg(public_key_file)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("failed to spawn age binary '{bin}'"))?;

        let stdin = child.stdin.take().context("age stdin pipe unavailable")?;
        let mut stdout = child.stdout.take().context("age stdout pipe unavailable")?;
        let out_writer = SharedHashingFileWriter::create(part_path)?;

        let pump_handle = thread::spawn(move || -> Result<(String, u64)> {
            let mut w = out_writer.clone();
            io::copy(&mut stdout, &mut w).context("failed pumping age ciphertext to disk")?;
            out_writer.finalize_and_sync()
        });

        Ok(Self {
            child: Some(child),
            stdin: Some(stdin),
            pump_handle: Some(pump_handle),
        })
    }

    pub fn finish(mut self) -> Result<EncryptedOutputStats> {
        // Close stdin so age finalizes its stream and exits.
        drop(self.stdin.take());

        let pump_res = self
            .pump_handle
            .take()
            .context("age pump thread missing")?
            .join()
            .map_err(|_| anyhow::anyhow!("age output pump thread panicked"))?;

        let output = self
            .child
            .take()
            .context("age child process missing")?
            .wait_with_output()
            .context("failed waiting for age process")?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!(
                "age encryption exited with {}: {}",
                output.status,
                stderr.trim()
            );
        }

        let (sha256, size_bytes) = pump_res?;
        Ok(EncryptedOutputStats { sha256, size_bytes })
    }
}

impl Drop for AgeStreamEncryptor {
    fn drop(&mut self) {
        // Reap child process on early error/drop so PID 1 never accumulates zombies.
        drop(self.stdin.take());
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(handle) = self.pump_handle.take() {
            let _ = handle.join();
        }
    }
}

impl Write for AgeStreamEncryptor {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stdin
            .as_mut()
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "age stdin already closed"))?
            .write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some(stdin) = self.stdin.as_mut() {
            stdin.flush()?;
        }
        Ok(())
    }
}

pub struct OpenPgpStreamEncryptor {
    tx: Option<std::sync::mpsc::SyncSender<Vec<u8>>>,
    worker: Option<JoinHandle<Result<(String, u64)>>>,
}

impl OpenPgpStreamEncryptor {
    pub fn start(public_key_file: &Path, part_path: &Path) -> Result<Self> {
        // Validate cert eagerly before spawning the worker thread.
        let cert = Cert::from_file(public_key_file).with_context(|| {
            format!("failed to load OpenPGP cert '{}'", public_key_file.display())
        })?;
        {
            let policy = StandardPolicy::new();
            let valid_cert = cert.with_policy(&policy, None)?;
            if valid_cert
                .keys()
                .alive()
                .revoked(false)
                .for_storage_encryption()
                .next()
                .is_none()
            {
                bail!(
                    "no valid encryption subkey found in OpenPGP cert '{}'",
                    public_key_file.display()
                );
            }
        }

        let out_writer = SharedHashingFileWriter::create(part_path)?;
        let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(4);

        let worker = thread::spawn(move || -> Result<(String, u64)> {
            let policy = StandardPolicy::new();
            let valid_cert = cert.with_policy(&policy, None)?;
            let recipients: Vec<Recipient> = valid_cert
                .keys()
                .alive()
                .revoked(false)
                .for_storage_encryption()
                .map(Recipient::from)
                .collect();

            let msg = Message::new(out_writer.clone());
            let msg = Encryptor::for_recipients(msg, recipients)
                .build()
                .context("failed to initialize Sequoia OpenPGP Encryptor")?;
            let mut msg = LiteralWriter::new(msg)
                .build()
                .context("failed to initialize Sequoia OpenPGP LiteralWriter")?;

            while let Ok(chunk) = rx.recv() {
                msg.write_all(&chunk)
                    .context("failed writing chunk to Sequoia OpenPGP stream")?;
            }

            msg.finalize()
                .context("failed to finalize Sequoia OpenPGP encrypted stream")?;
            out_writer.finalize_and_sync()
        });

        Ok(Self {
            tx: Some(tx),
            worker: Some(worker),
        })
    }

    pub fn finish(mut self) -> Result<EncryptedOutputStats> {
        drop(self.tx.take());
        let (sha256, size_bytes) = self
            .worker
            .take()
            .context("OpenPGP worker thread missing")?
            .join()
            .map_err(|_| anyhow::anyhow!("OpenPGP encryption thread panicked"))??;
        Ok(EncryptedOutputStats { sha256, size_bytes })
    }
}

impl Write for OpenPgpStreamEncryptor {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        self.tx
            .as_ref()
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "OpenPGP stream closed"))?
            .send(buf.to_vec())
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "OpenPGP worker exited"))?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Safely unpack a tar stream into `output_dir`, rejecting path traversal (`..` or absolute paths).
fn safe_unpack_tar<R: Read>(reader: R, output_dir: &Path) -> Result<usize> {
    fs::create_dir_all(output_dir)
        .with_context(|| format!("failed to create output directory '{}'", output_dir.display()))?;
    let mut archive = tar::Archive::new(reader);
    let mut count = 0usize;
    for entry_res in archive.entries().context("failed reading tar entries")? {
        let mut entry = entry_res.context("corrupted tar entry")?;
        let rel_path: PathBuf = entry.path().context("invalid tar entry path")?.into_owned();
        for comp in rel_path.components() {
            match comp {
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    bail!(
                        "refusing to unpack unsafe tar entry path '{}'",
                        rel_path.display()
                    );
                }
                _ => {}
            }
        }
        let dest = output_dir.join(&rel_path);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        entry
            .unpack(&dest)
            .with_context(|| format!("failed to unpack '{}'", rel_path.display()))?;
        count += 1;
    }
    Ok(count)
}

/// Decrypt an `.age` or `.pgp` backup archive and extract its contents into `output_dir`.
pub fn decrypt_backup_archive(
    input_file: &Path,
    key_file: &Path,
    output_dir: &Path,
    force_kind: Option<EncryptorKind>,
) -> Result<usize> {
    let kind = match force_kind {
        Some(k) => k,
        None => {
            let ext = input_file
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            match ext.as_str() {
                "age" => EncryptorKind::Age,
                "pgp" | "gpg" | "asc" => EncryptorKind::Openpgp,
                _ => bail!(
                    "cannot infer encryptor from file extension of '{}'; pass --encryptor age|openpgp",
                    input_file.display()
                ),
            }
        }
    };

    match kind {
        EncryptorKind::Age => decrypt_age_archive(input_file, key_file, output_dir),
        EncryptorKind::Openpgp => decrypt_openpgp_archive(input_file, key_file, output_dir),
    }
}

fn decrypt_age_archive(input_file: &Path, key_file: &Path, output_dir: &Path) -> Result<usize> {
    let bin = age_binary();
    let mut child = Command::new(&bin)
        .arg("-d")
        .arg("-i")
        .arg(key_file)
        .arg(input_file)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("failed to spawn age binary '{bin}' for decryption"))?;

    let stdout = child
        .stdout
        .take()
        .context("age decrypt stdout pipe unavailable")?;
    let zstd_dec = zstd::stream::read::Decoder::new(stdout)
        .context("failed to initialize zstd decoder on age output")?;
    let unpack_res = safe_unpack_tar(zstd_dec, output_dir);

    let output = child
        .wait_with_output()
        .context("failed waiting for age decrypt process")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "age decryption failed ({}): {}",
            output.status,
            stderr.trim()
        );
    }

    unpack_res
}

struct SequoiaKeyHelper {
    cert: Cert,
    passphrase: Option<String>,
}

impl VerificationHelper for SequoiaKeyHelper {
    fn get_certs(&mut self, _ids: &[KeyHandle]) -> sequoia_openpgp::Result<Vec<Cert>> {
        Ok(Vec::new())
    }

    fn check(&mut self, _structure: MessageStructure) -> sequoia_openpgp::Result<()> {
        Ok(())
    }
}

impl DecryptionHelper for SequoiaKeyHelper {
    fn decrypt(
        &mut self,
        pkesks: &[packet::PKESK],
        _skesks: &[packet::SKESK],
        sym_algo: Option<SymmetricAlgorithm>,
        decrypt: &mut dyn FnMut(Option<SymmetricAlgorithm>, &SessionKey) -> bool,
    ) -> sequoia_openpgp::Result<Option<Cert>> {
        for pkesk in pkesks {
            for am in self.cert.keys().secret() {
                let mut key = am.key().clone();
                if key.secret().is_encrypted() {
                    let Some(ref pass) = self.passphrase else {
                        continue;
                    };
                    let Ok(decrypted) = key.decrypt_secret(&pass.clone().into()) else {
                        continue;
                    };
                    key = decrypted;
                }
                if let Ok(mut pair) = key.into_keypair() {
                    if pkesk
                        .decrypt(&mut pair, sym_algo)
                        .map(|(algo, sk)| decrypt(algo, &sk))
                        .unwrap_or(false)
                    {
                        return Ok(None);
                    }
                }
            }
        }

        Err(anyhow::anyhow!(
            "failed to decrypt OpenPGP message with provided secret key (if key is passphrase-protected, set VW_KEY_PASSPHRASE)"
        ))
    }
}

fn decrypt_openpgp_archive(
    input_file: &Path,
    key_file: &Path,
    output_dir: &Path,
) -> Result<usize> {
    let cert = Cert::from_file(key_file)
        .with_context(|| format!("failed to parse OpenPGP secret key '{}'", key_file.display()))?;
    let passphrase = std::env::var("VW_KEY_PASSPHRASE").ok();
    let helper = SequoiaKeyHelper { cert, passphrase };
    let policy = StandardPolicy::new();

    let file = File::open(input_file)
        .with_context(|| format!("failed to open encrypted archive '{}'", input_file.display()))?;
    let decryptor = DecryptorBuilder::from_reader(file)
        .context("failed to initialize OpenPGP decryptor")?
        .with_policy(&policy, None, helper)
        .context("failed to decrypt OpenPGP archive")?;

    let zstd_dec = zstd::stream::read::Decoder::new(decryptor)
        .context("failed to initialize zstd decoder on OpenPGP output")?;
    safe_unpack_tar(zstd_dec, output_dir)
}

/// Helper used by `--self-test` to decrypt raw bytes in memory using Sequoia.
pub fn openpgp_decrypt_bytes(ciphertext: &[u8], secret_cert: Cert) -> Result<Vec<u8>> {
    let policy = StandardPolicy::new();
    let helper = SequoiaKeyHelper {
        cert: secret_cert,
        passphrase: None,
    };
    let mut decryptor = DecryptorBuilder::from_bytes(ciphertext)?
        .with_policy(&policy, None, helper)?;
    let mut out = Vec::new();
    decryptor.read_to_end(&mut out)?;
    Ok(out)
}
