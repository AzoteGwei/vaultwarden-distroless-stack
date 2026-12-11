# Vaultwarden Distroless Stack — Engineering Specification

> 本文件为 `vaultwarden-distroless-stack` 的单一事实规格书（Single Source of Truth），涵盖系统安全边界、容器构建规范、配置与交接协议、PWA 静态配置生成器及 GitHub Actions CI/CD 流水线。

## 1. 仓库 Monorepo 目录结构

```text
vaultwarden-distroless-stack/
├── Cargo.toml                        # Rust Workspace (resolver = "2")
├── SPEC.md                           # 本工程规格书
├── README.md                         # 项目说明与快速上手指南
├── crates/
│   ├── vw-common/                    # 共享配置 Schema、Manifest 协议、Preflight、Webhook、日志
│   ├── vw-packer/                    # 断网容器主程序：Cron、SQLite 热备、流式压缩扇出、age/OpenPGP 加解密
│   └── vw-shipper/                   # 联网容器主程序：轮询、SHA256 校验、rclone 搬运、幂等状态、Webhook 推送
├── containers/
│   ├── versions.env                  # 统一锁定上游版本号与 SHA256（供 CI 自动提 PR 更新）
│   ├── Containerfile.vaultwarden     # Debian 13 编译 Vaultwarden + 校验 web-vault -> distroless/cc-debian13
│   ├── Containerfile.packer          # 编译 vw-packer + 静态 age 二进制 -> distroless/cc-debian13
│   ├── Containerfile.shipper         # 编译 vw-shipper + 静态 rclone 二进制 -> distroless/cc-debian13
│   └── Containerfile.maintenance     # debian:trixie-slim 运维恢复工具箱（含 sqlite3/age/rclone/vw-packer）
├── pwa/                              # 静态配置生成器（React 18 + TS + MUI v5 MD2 + 预水合 CSS + 单 HTML / 多 Chunk 双模式）
├── templates/                        # 默认 compose.yml / backup.toml / apply.sh 模板
└── .github/workflows/
    ├── upstream-check.yml            # 每日检查上游 Release 与 SHA256，自动提 PR
    └── build-push.yml                # 原生 amd64 + arm64 构建、冒烟测试、合并 Manifest、Cosign 签名推送 DockerHub & PWA 发布
```

## 2. 命名与分发约定

- GitHub 命名空间：`AzoteGwei`
- DockerHub 命名空间：`azotegwei`
- 镜像名：
  - `azotegwei/vaultwarden-distroless`
  - `azotegwei/vw-packer`
  - `azotegwei/vw-shipper`
  - `azotegwei/vw-maintenance`

## 3. 容器与镜像构建规格

### 3.1 底座与确定性锁定
- **Builder 底座**：`rust:1-trixie@sha256:...`（Debian 13 Trixie，自带 OpenSSL 3.5+，原生支持 Sequoia PQC 所需的 ML-KEM 算法）。
- **Runtime 底座**：`gcr.io/distroless/cc-debian13:nonroot@sha256:...`（含 `glibc`、`libssl.so.3`、`ca-certificates`、`tzdata`，无 Shell 与包管理器）。
- **二进制与源码校验（`containers/versions.env`）**：
  - `vaultwarden`：按 Git Tag/Commit 拉取源码，`cargo build --locked --release --features sqlite`。
  - `web-vault`：拉取 `dani-garcia/bw_web_builds` 官方 Release 压缩包，强校验 SHA256 后解包。
  - `age`（v1.3.0+ 支持 `age-pq`）与 `rclone`：按 `TARGETARCH`（`amd64`/`arm64`）下载官方静态 Release，强校验硬编码 SHA256。
- **Rust 依赖与体积控制**：
  - `rusqlite`：`features = ["bundled", "backup"]`（静态内嵌 SQLite，避免 Runtime 缺 `libsqlite3.so`）。
  - `sequoia-openpgp`：`default-features = false, features = ["crypto-openssl", "compression"]`（动态链接系统 OpenSSL 3.5，兼顾恒定时间实现与 PQC 支持，兼容经典 GPG RFC 4880 公钥及标准 RFC 9580 PQC 公钥；不打入 `gnupg`）。
  - `[profile.release]`：`lto = "thin"`, `strip = true`, `debug = 0`, `codegen-units = 1`。
- **构建期强制冒烟测试**：每个 Distroless 阶段末尾必须执行：
  - `vaultwarden`：`RUN ["/vaultwarden", "--version"]`
  - `vw-packer`：`RUN ["/app/vw-packer", "--self-test"]`（内存态 SQLite 备份 + age 与 sequoia-openpgp 加解密自检）
  - `vw-shipper`：`RUN ["/app/vw-shipper", "--self-test"]`（验证 `rclone --version` 与 TLS 根证书加载）

### 3.2 权限与文件系统边界
- **动态 UID/GID 兼容**：镜像内不依赖 `/home/nonroot` 或固定 UID 路径，临时目录统一使用 `/tmp`（挂载 `tmpfs`）。支持 `compose.yml` 通过 `user: "${PUID:-65532}:${PGID:-65532}"` 覆盖（适配 TrueNAS `568:568`、群晖 `1026:100`、普通 Debian `1000:1000`）。
- **严禁 `chmod`/`chown`**：代码内禁止对挂载卷执行权限修改，兼容 ZFS `aclmode=restricted`（POSIX ACL / NFSv4 ACL）。
- **网络 NFS 熔断保护**：`vw-packer` 启动时对 `/data` 调用 `statfs()`。若检测到 `f_type == 0x6969`（`NFS_SUPER_MAGIC`，真网络挂载 NFS），默认打印错误原因并退出；仅当环境变量 `ALLOW_UNSAFE_NFS=1` 时放行并打印高危警告。本地 ZFS（无论 POSIX 还是 NFSv4 ACL）直接放行。

## 4. 配置契约与分布式交接协议

### 4.1 单一真相配置（`backup.toml`）
`vw-packer`（`:ro`）与 `vw-shipper`（`:ro`）挂载同一份 `backup.toml`（不含任何敏感密码或 Token）：

```toml
version = 1

[schedule]
cron = "0 3 * * *"                # 5位或6位标准 Cron，遵循容器 TZ 环境变量
sqlite_busy_timeout_ms = 5000     # 礼让 Vaultwarden 主进程写入
sqlite_step_pages = 100           # 每次备份页数
sqlite_step_sleep_ms = 10         # 页间休眠毫秒数

[staging]
dir = "/staging"                  # packer :rw, shipper :ro
retention_floor = 1               # 无论配置如何，每个 target 至少保留最新 1 份

[webhook]
enabled = true
url = "https://example.com/hook"
format = "json"                   # "json" | "text" (text 模式兼容 ntfy 直推)
auth_header = ""                  # 可选，或通过环境变量 VW_WEBHOOK_AUTH 注入
hmac_secret_env = "VW_WEBHOOK_HMAC_SECRET" # 可选，发送 X-Signature-256 Header
timeout_secs = 15

[[targets]]
id = "s3-cold"                    # 唯一标识，仅允许 [a-z0-9_-]
encryptor = "age"                 # "age" | "openpgp"
public_key_file = "/keys/s3-pq.pub"
rclone_remote = "r2:vw-backups/s3-cold"
keep_local = 7                    # packer 本地保留份数
allow_remote_prune = false        # 默认 Append-Only 防勒索；仅对无生命周期网盘显式开启
remote_keep_days = 30             # 仅 allow_remote_prune = true 时生效
```

### 4.2 流式打包与原子提交协议（`vw-packer`）
1. **热备数据库**：使用 `rusqlite::backup::Backup` 分步将 `/data/db.sqlite3` 热备至 `/tmp/db.sqlite3`（位于 tmpfs）。
2. **流式多目标扇出（明文归档永不落盘）**：
   - 单次遍历 `/tmp/db.sqlite3` + `/data/rsa_key*` + `/data/attachments` + `/data/sends` + `/data/config.json`。
   - 流式管道：`tar -> zstd (level 3) -> TeeWriter` 扇出至所有 `targets` 对应的加密流（`age` 子进程 stdin 或 `sequoia-openpgp` 流式 Writer）。
   - 同步计算每个密文流的 SHA256，直接写入 `/staging/.tmp/<target_id>/<ts>.tar.zst.<ext>.part`。
3. **POSIX 原子提交**：
   - 对 `.part` 执行 `fsync()` -> 原子 `rename()` 至 `/staging/ready/<target_id>/<archive_name>`。
   - 写出 `/staging/.tmp/<target_id>/<ts>.manifest.json.part` -> `fsync()` -> 原子 `rename()` 至 `/staging/ready/<target_id>/<ts>.manifest.json` -> `fsync(ready_dir)`。
4. **本地 GC**：仅清理超过 `max(keep_local, retention_floor)` 的旧归档与对应 Manifest，按时间戳升序删除。

### 4.3 Manifest 与幂等搬运协议（`vw-shipper`）
- **`manifest.json` 结构**：
  ```json
  {
    "schema_version": 1,
    "backup_id": "20261209T030000Z-s3-cold",
    "target_id": "s3-cold",
    "created_at": "2026-12-09T03:00:05Z",
    "archive_file": "vw-20261209T030000Z.tar.zst.age",
    "size_bytes": 18432910,
    "sha256": "e3b0c442...",
    "encryptor": "age",
    "source_files_count": 42
  }
  ```
- **搬运状态机**：
  1. 以 60 秒低频轮询扫描 `/staging/ready/*/*.manifest.json`。
  2. 读取私有状态卷 `/state/shipped.json`（按 `sha256` 索引），跳过已成功上传项。
  3. 上传前重新计算本地归档 SHA256 与 Manifest 比对，防止磁盘静默损坏。
  4. 调用 `rclone copyto <local_file> <rclone_remote>/<archive_file> --config /rclone/rclone.conf`（目录默认挂载 `:rw`，兼容 OAuth Token 自动刷新）。
  5. 若 `allow_remote_prune = true`，仅在上传成功后执行 `rclone delete --min-age <N>d`。
  6. 失败采用指数退避重试（`1m -> 5m -> 15m -> 1h`），成功后原子更新 `/state/shipped.json` 并发送 Webhook。

### 4.4 CLI 子命令与 Preflight 自检
- `vw-packer`：`daemon`（默认）、`run --once`、`preflight`、`decrypt --input <file> --key <key_file> --output <dir>`、`--self-test`
- `vw-shipper`：`daemon`（默认）、`run --once`、`preflight`、`--self-test`
- 启动自检日志打印当前 `uid:gid`、`/data` 文件系统魔数、每个 target 的公钥类型与指纹、下次 Cron 触发时间、rclone 远端连通性检查结果，失败时输出明确的人类可读修复提示。

## 5. `compose.yml` 拓扑与多环境预设

| 服务 | 网络 | 关键挂载 | 安全参数 |
| :--- | :--- | :--- | :--- |
| `vaultwarden` | `vw-net`（内部反代网） | `vw-data:/data:rw` | `read_only: true`, `tmpfs: [/tmp]`, `cap_drop: [ALL]`, `no-new-privileges` |
| `vw-packer` | `network_mode: none` | `vw-data:/data:rw`, `vw-staging:/staging:rw`, `backup.toml:/config/backup.toml:ro`, `keys:/keys:ro` | 同上 |
| `vw-shipper` | `egress-net`（仅外网） | `vw-staging:/staging:ro`, `backup.toml:/config/backup.toml:ro`, `rclone-cfg:/rclone:rw`, `shipper-state:/state:rw` | 同上 |
| `vw-maintenance` | 按需 | 挂载以上所有卷，`profiles: ["maintenance"]` | `compose --profile maintenance run --rm vw-maintenance` |

- 环境预设：Docker / TrueNAS SCALE（`568:568` 或 `1000:1000` + 绝对路径 Host Bind Mount）、群晖 DSM（`1026:100` + `/volume1/docker/vaultwarden/...`）、Rootless Podman（`userns_mode: keep-id` + 可选 `:Z`）。

## 6. PWA 静态配置生成器（`pwa/`）

- 技术栈：`React 18 + TypeScript + MUI v5 (@mui/material@^5) + Vite + pnpm + fflate`（纯浏览器本地运行，零外部请求）。
- 预水合与 Critical CSS：`scripts/prerender.mjs` 使用 `ReactDOMServer.renderToString` + `@emotion/server` 注入首屏 HTML 与 MD2 关键 CSS，客户端 `hydrateRoot()`。
- 双构建模式：
  - 默认多 Chunk PWA：`pnpm build`（分包 + `vite-plugin-pwa`）
  - 单 HTML 便携版：`BUILD_SINGLEFILE=1 pnpm build`（`vite-plugin-singlefile` 内联为单一 `dist/index.html`）
- 4 步表单：运行环境与路径映射 -> 加密与多目标路由（客户端公钥校验）-> 调度与 Webhook -> 一键复制 `compose.yml` + 下载扁平 `vw-stack.zip`（含纯 POSIX `apply.sh`）。

## 7. GitHub Actions CI/CD（`.github/workflows/`）

- `upstream-check.yml`：每日轮询 `vaultwarden`、`bw_web_builds`、`age`、`rclone` 最新 Release，校验 SHA256，更新 `containers/versions.env` 并自动提 PR。
- `build-push.yml`：原生 `ubuntu-24.04` + `ubuntu-24.04-arm` 并行构建 4 个镜像 -> `docker buildx imagetools create` 合并 multi-arch Manifest 推至 DockerHub（`azotegwei/*`）-> Cosign 无密钥签名与 Provenance -> 构建并发布 PWA（GitHub Pages + 单 HTML 附到 GitHub Release Assets）。
