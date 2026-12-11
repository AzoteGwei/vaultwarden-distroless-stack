export type RuntimePreset = 'docker' | 'truenas' | 'synology' | 'podman';
export type EncryptorKind = 'age' | 'openpgp';
export type WebhookFormat = 'json' | 'text';

export interface HostPaths {
  vwData: string;
  staging: string;
  configs: string;
  keys: string;
  rcloneConfig: string;
  shipperState: string;
}

export interface TargetItem {
  id: string;
  encryptor: EncryptorKind;
  keyFilename: string;
  publicKeyContent: string;
  expectedFingerprint: string;
  rcloneRemote: string;
  keepLocal: number;
  allowRemotePrune: boolean;
  remoteKeepDays: number;
}

export interface WebhookSettings {
  enabled: boolean;
  url: string;
  format: WebhookFormat;
  authHeader: string;
  hmacSecretEnv: string;
  timeoutSecs: number;
}

export interface StackConfig {
  preset: RuntimePreset;
  imageNamespace: string;
  puid: string;
  pgid: string;
  tz: string;
  domain: string;
  bindAddr: string;
  signupsAllowed: boolean;
  podmanSelinuxZ: boolean;
  paths: HostPaths;
  cron: string;
  retentionFloor: number;
  targets: TargetItem[];
  webhook: WebhookSettings;
}

export const PRESET_DEFAULTS: Record<
  RuntimePreset,
  {
    label: string;
    subtitle: string;
    puid: string;
    pgid: string;
    paths: HostPaths;
    podmanSelinuxZ: boolean;
  }
> = {
  docker: {
    label: 'Docker (Standard / Relative ./)',
    subtitle: 'Zero-script setup: unzip & docker compose up -d',
    puid: '1000',
    pgid: '1000',
    paths: {
      vwData: './vw-data',
      staging: './vw-staging',
      configs: './configs',
      keys: './keys',
      rcloneConfig: './rclone',
      shipperState: './shipper-state',
    },
    podmanSelinuxZ: false,
  },
  truenas: {
    label: 'TrueNAS SCALE (ZFS Datasets)',
    subtitle: 'UID 568:568 (apps), absolute Host Bind Mount paths, Custom App YAML ready',
    puid: '568',
    pgid: '568',
    paths: {
      vwData: '/mnt/tank/apps/vaultwarden/data',
      staging: '/mnt/tank/apps/vaultwarden/staging',
      configs: '/mnt/tank/apps/vaultwarden/configs',
      keys: '/mnt/tank/apps/vaultwarden/keys',
      rcloneConfig: '/mnt/tank/apps/vaultwarden/rclone',
      shipperState: '/mnt/tank/apps/vaultwarden/state',
    },
    podmanSelinuxZ: false,
  },
  synology: {
    label: 'Synology DSM',
    subtitle: 'UID 1026:100, /volume1/docker/vaultwarden/... layout',
    puid: '1026',
    pgid: '100',
    paths: {
      vwData: '/volume1/docker/vaultwarden/data',
      staging: '/volume1/docker/vaultwarden/staging',
      configs: '/volume1/docker/vaultwarden/configs',
      keys: '/volume1/docker/vaultwarden/keys',
      rcloneConfig: '/volume1/docker/vaultwarden/rclone',
      shipperState: '/volume1/docker/vaultwarden/state',
    },
    podmanSelinuxZ: false,
  },
  podman: {
    label: 'Rootless Podman (Linux)',
    subtitle: 'Injects userns_mode: keep-id and optional SELinux :Z volume labels',
    puid: '1000',
    pgid: '1000',
    paths: {
      vwData: './vw-data',
      staging: './vw-staging',
      configs: './configs',
      keys: './keys',
      rcloneConfig: './rclone',
      shipperState: './shipper-state',
    },
    podmanSelinuxZ: true,
  },
};

export function createInitialConfig(): StackConfig {
  const d = PRESET_DEFAULTS.docker;
  return {
    preset: 'docker',
    imageNamespace: 'azotegwei',
    puid: d.puid,
    pgid: d.pgid,
    tz: 'UTC',
    domain: 'https://vault.example.com',
    bindAddr: '127.0.0.1:8080',
    signupsAllowed: false,
    podmanSelinuxZ: false,
    paths: { ...d.paths },
    cron: '0 3 * * *',
    retentionFloor: 1,
    targets: [
      {
        id: 's3-cold',
        encryptor: 'age',
        keyFilename: 's3-pq.pub',
        publicKeyContent: '',
        expectedFingerprint: '',
        rcloneRemote: 'r2:vw-backups/s3-cold',
        keepLocal: 7,
        allowRemotePrune: false,
        remoteKeepDays: 30,
      },
    ],
    webhook: {
      enabled: false,
      url: 'https://hc-ping.com/your-uuid',
      format: 'json',
      authHeader: '',
      hmacSecretEnv: 'VW_WEBHOOK_HMAC_SECRET',
      timeoutSecs: 15,
    },
  };
}
