# Vaultwarden Distroless Stack

[English](./README.md) | [简体中文](./README.zh-CN.md)

基于 Debian 13 Distroless 的 [Vaultwarden](https://github.com/dani-garcia/vaultwarden) 部署方案，将备份拆分为两个隔离容器：`vw-packer` 在断网状态下热备并加密数据，`vw-shipper` 只读挂载中转目录并负责上传与通知。项目附带纯前端配置生成器，可按宿主机环境导出部署包。

## 容器组成

| 服务 | 镜像 | 基础镜像 | 网络 | 职责 |
| :--- | :--- | :--- | :--- | :--- |
| `vaultwarden` | `azotegwei/vaultwarden-distroless` | `distroless/cc-debian13:nonroot` | `vw-net` | Vaultwarden 主程序（SQLite）与 SHA-256 校验后的 `web-vault` |
| `vw-packer` | `azotegwei/vw-packer` | `distroless/cc-debian13:nonroot` | `none` | 内置 Cron、SQLite WAL 在线热备、流式 `tar -> zstd -> age / OpenPGP` 加密、本地清理 |
| `vw-shipper` | `azotegwei/vw-shipper` | `distroless/cc-debian13:nonroot` | `egress-net` | 每 60 秒轮询 `/staging/ready`（`:ro`）、重算 SHA-256、`rclone copyto` 上传、Webhook 推送 |
| `vw-maintenance` | `azotegwei/vw-maintenance` | `debian:trixie-slim` | `egress-net`（`maintenance` profile） | 按需启动的排障与恢复环境，内置 `sqlite3`、`age`、`age-keygen`、`rclone` 与 `vw-packer decrypt` |

`vw-packer` 和 `vw-shipper` 只读挂载同一份不含密钥的 `backup.toml`，避免多目标路由错配。打包过程通过流式管道将压缩数据送入各目标加密流，明文归档不会落盘。`vw-shipper` 默认只执行 `rclone copyto` 上传，不删除远端历史备份；S3、R2、B2 建议配合存储桶生命周期规则淘汰旧文件，仅对不支持生命周期规则的网盘按需开启 `allow_remote_prune = true`。

## 快速开始

可以使用 [`pwa/`](./pwa)（或 GitHub Pages）中的纯浏览器配置生成器导出适配 Docker、TrueNAS SCALE、群晖 DSM 或 Rootless Podman 的 `vw-stack.zip`，也可以从 [`templates/`](./templates) 手动启动：

```sh
cp templates/.env.example .env
mkdir -p configs keys rclone vw-data vw-staging shipper-state
cp templates/backup.toml configs/backup.toml
cp templates/rclone.conf.example rclone/rclone.conf
# 将 age-pq 或 OpenPGP 公钥放入 ./keys/（不要放入私钥）
docker compose -f templates/compose.yml up -d
```

手动执行一次打包与上传校验：

```sh
docker compose -f templates/compose.yml run --rm vw-packer run --once
docker compose -f templates/compose.yml run --rm vw-shipper run --once
```

使用维护镜像解密并恢复 `.age` 或 `.pgp` 备份（临时只读挂载私钥文件，并挂载宿主机输出目录，避免 `--rm` 销毁容器时连带删除解密结果）：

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

## 边界与适用范围

- 仅支持 SQLite 后端，不支持 PostgreSQL 或 MySQL。
- **不要把 `/data` 挂载在网络 NFS 上。** SQLite WAL 模式依赖 `-shm` 共享内存映射，跨主机 NFS 可能导致数据库损坏。`vw-packer` 启动时会调用 `statfs()` 检查文件系统魔数，遇到 `NFS_SUPER_MAGIC (0x6969)` 默认退出，除非显式设置 `ALLOW_UNSAFE_NFS=1`。本地 ZFS 数据集（无论 POSIX ACL 还是 NFSv4 ACL）可以正常运行，容器内不会执行 `chmod` 或 `chown`。
- OpenPGP 加密基于 `sequoia-openpgp` 与 Debian 13 的 OpenSSL 3.5+ 后端，支持经典 RFC 4880 GPG 公钥与 RFC 9580 后量子公钥，不支持 GnuPG 私有 LibrePGP 算法。
- 如果只需要单容器部署，且习惯随时用 `docker exec sh` 进入容器调试，使用官方 `vaultwarden/server` 配合 `ttionya/vaultwarden-backup` 会更省事。

## 本地开发

```sh
# Rust 工作区
cargo test --workspace
cargo run -p vw-packer -- --self-test
cargo run -p vw-shipper -- --self-test

# 配置生成器 PWA（pnpm）
pnpm --dir pwa install
pnpm --dir pwa build         # 多 Chunk PWA -> pwa/dist/
pnpm --dir pwa build:single  # 单文件便携 HTML -> pwa/dist-single/index.html
```

## CI 与发布

- `.github/workflows/upstream-check.yml` 每日检查 `vaultwarden`、`bw_web_builds`、`age`、`rclone` 与 Debian 13 基础镜像 digest，有更新时自动修改 [`containers/versions.env`](./containers/versions.env) 并创建 PR。
- `.github/workflows/build-push.yml` 在原生 `ubuntu-24.04`（`amd64`）与 `ubuntu-24.04-arm`（`arm64`）Runner 上构建 4 个镜像，在 Distroless 阶段执行 `--version` 与 `--self-test` 校验，合并多架构 Manifest 推送至 DockerHub（`azotegwei/*`）并使用 Cosign 无密钥签名；同时将多 Chunk PWA 部署到 GitHub Pages，打 Tag 时将单文件 HTML 附到 GitHub Release。
- 推送镜像需要配置仓库 Secret `DOCKERHUB_TOKEN`（可选 `DOCKERHUB_USERNAME`，默认为 `azotegwei`）。

完整协议字段与构建约束见 [`SPEC.md`](./SPEC.md)。
