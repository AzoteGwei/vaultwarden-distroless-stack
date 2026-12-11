# Vaultwarden Distroless Stack

[English](./README.md) | [简体中文](./README.zh-CN.md)

Debian 13 distroless images for self-hosted [Vaultwarden](https://github.com/dani-garcia/vaultwarden) paired with a split backup pipeline: `vw-packer` encrypts backups with no network access, and `vw-shipper` uploads encrypted archives with read-only access to the staging directory.

## Containers

| Service | Image | Base | Network | Role |
| :--- | :--- | :--- | :--- | :--- |
| `vaultwarden` | `azotegwei/vaultwarden-distroless` | `distroless/cc-debian13:nonroot` | `vw-net` | Vaultwarden binary (SQLite) and SHA-256 verified `web-vault` |
| `vw-packer` | `azotegwei/vw-packer` | `distroless/cc-debian13:nonroot` | `none` | Built-in cron, SQLite WAL hot backup, streaming `tar -> zstd -> age / OpenPGP` encryption, local GC |
| `vw-shipper` | `azotegwei/vw-shipper` | `distroless/cc-debian13:nonroot` | `egress-net` | Polls `/staging/ready` (`:ro`) every 60s, verifies SHA-256, uploads via `rclone copyto`, sends webhooks |
| `vw-maintenance` | `azotegwei/vw-maintenance` | `debian:trixie-slim` | `egress-net` (`maintenance` profile) | On-demand recovery shell with `sqlite3`, `age`, `age-keygen`, `rclone`, and `vw-packer decrypt` |

Both `vw-packer` and `vw-shipper` read the same read-only `backup.toml` (which holds no secrets). `vw-packer` streams compressed data directly into each target encryptor so plaintext tar archives are never written to disk. By default, `vw-shipper` only uploads (`rclone copyto`) and does not delete remote files; use bucket lifecycle rules on S3, R2, or B2, or opt into `allow_remote_prune = true` per target.

## Quick start

Generate a ready-to-run `vw-stack.zip` (covering Docker, TrueNAS SCALE, Synology DSM, and Rootless Podman) with the local-only configurator in [`pwa/`](./pwa) or GitHub Pages, or start from [`templates/`](./templates):

```sh
cp templates/.env.example .env
mkdir -p configs keys rclone vw-data vw-staging shipper-state
cp templates/backup.toml configs/backup.toml
cp templates/rclone.conf.example rclone/rclone.conf
# Put your age-pq or OpenPGP public key in ./keys/ (never a private key)
docker compose -f templates/compose.yml up -d
```

Run a one-shot backup and upload check:

```sh
docker compose -f templates/compose.yml run --rm vw-packer run --once
docker compose -f templates/compose.yml run --rm vw-shipper run --once
```

Decrypt and restore an archive (`.age` or `.pgp`) with the maintenance image (mount your private key read-only and a host output directory so the decrypted files persist after `--rm`):

```sh
mkdir -p ./restored
docker compose -f templates/compose.yml --profile maintenance run --rm \
  -v "$(pwd)/secret.key:/tmp/secret.key:ro" \
  -v "$(pwd)/restored:/tmp/restored:rw" \
  vw-maintenance \
  vw-packer decrypt \
    --input /staging/ready/s3-cold/vw-20261211T030000Z.tar.zst.age \
    --key /tmp/secret.key \
    --output /tmp/restored
```

## Boundaries and non-goals

- SQLite only. PostgreSQL and MySQL backends are not supported.
- **Do not mount `/data` over network NFS.** SQLite WAL relies on `-shm` shared memory mmap. `vw-packer` checks `statfs()` at startup and exits on `NFS_SUPER_MAGIC (0x6969)` unless `ALLOW_UNSAFE_NFS=1` is set. Local ZFS datasets (POSIX ACL or NFSv4 ACL) work without issue, and none of the containers run `chmod` or `chown`.
- OpenPGP encryption uses `sequoia-openpgp` with Debian 13's OpenSSL 3.5+ backend. Classic RFC 4880 GPG public keys and RFC 9580 post-quantum keys work; GnuPG's proprietary LibrePGP algorithms do not.
- If you prefer a single container with `/bin/sh` inside for ad-hoc debugging, use the official `vaultwarden/server` image and `ttionya/vaultwarden-backup` instead.

## Local development

```sh
# Rust workspace
cargo test --workspace
cargo run -p vw-packer -- --self-test
cargo run -p vw-shipper -- --self-test

# Configurator PWA (pnpm)
pnpm --dir pwa install
pnpm --dir pwa build         # Multi-chunk PWA -> pwa/dist/
pnpm --dir pwa build:single  # Standalone single HTML -> pwa/dist-single/index.html
```

## CI and releases

- `.github/workflows/upstream-check.yml` runs daily, checks `vaultwarden`, `bw_web_builds`, `age`, `rclone`, and Debian 13 base image digests, and opens a PR updating [`containers/versions.env`](./containers/versions.env).
- `.github/workflows/build-push.yml` builds native `linux/amd64` and `linux/arm64` images on GitHub runners, executes `--version` and `--self-test` in each distroless stage, merges manifests to `azotegwei/*` on DockerHub, signs digests with Cosign keyless signing, deploys the multi-chunk PWA to GitHub Pages, and attaches the single-file HTML to tagged GitHub Releases.
- Repository secrets required for publishing: `DOCKERHUB_TOKEN` (optional `DOCKERHUB_USERNAME`, defaults to `azotegwei`).

Full protocol and container details live in [`SPEC.md`](./SPEC.md).
