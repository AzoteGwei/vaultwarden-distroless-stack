import React, { useMemo, useState } from 'react';
import {
  Alert,
  AppBar,
  Box,
  Button,
  Card,
  CardContent,
  Chip,
  Container,
  Divider,
  FormControl,
  FormControlLabel,
  Grid,
  IconButton,
  InputLabel,
  MenuItem,
  Paper,
  Radio,
  RadioGroup,
  Select,
  Snackbar,
  Stack,
  Step,
  StepButton,
  Stepper,
  Switch,
  Tab,
  Tabs,
  TextField,
  Toolbar,
  Typography,
} from '@mui/material';
import AddIcon from '@mui/icons-material/Add';
import ContentCopyIcon from '@mui/icons-material/ContentCopy';
import DeleteOutlineIcon from '@mui/icons-material/DeleteOutline';
import DownloadIcon from '@mui/icons-material/Download';
import SecurityIcon from '@mui/icons-material/Security';

import {
  buildZipBundle,
  generateApplySh,
  generateBackupToml,
  generateComposeYml,
  generateEnvFile,
  isValidTargetId,
  usesAbsolutePaths,
  validatePublicKey,
} from './generators';
import {
  PRESET_DEFAULTS,
  type RuntimePreset,
  type StackConfig,
  type TargetItem,
  createInitialConfig,
} from './types';

const STEPS = [
  'Host & paths',
  'Targets & keys',
  'Schedule & webhook',
  'Export bundle',
];

const CRON_PRESETS = [
  { label: 'Daily 03:00', expr: '0 3 * * *' },
  { label: 'Every 6h', expr: '0 */6 * * *' },
  { label: 'Every 12h', expr: '0 */12 * * *' },
  { label: 'Weekly Sun 03:00', expr: '0 3 * * 0' },
];

const PATH_FIELDS = [
  {
    field: 'vwData' as const,
    label: 'Vaultwarden data (/data)',
    help: 'SQLite DB and attachments (vaultwarden rw, packer rw)',
  },
  {
    field: 'staging' as const,
    label: 'Staging handoff (/staging)',
    help: 'Encrypted archives and manifests (packer rw, shipper ro)',
  },
  {
    field: 'configs' as const,
    label: 'Config directory (/config)',
    help: 'Holds backup.toml (mounted ro to packer and shipper)',
  },
  {
    field: 'keys' as const,
    label: 'Public keys (/keys)',
    help: 'Public keys only, never private keys (packer ro)',
  },
  {
    field: 'rcloneConfig' as const,
    label: 'rclone config (/rclone)',
    help: 'Holds rclone.conf (shipper rw for OAuth token refresh)',
  },
  {
    field: 'shipperState' as const,
    label: 'Shipper state (/state)',
    help: 'Stores shipped.json upload log (shipper rw)',
  },
];

export const App: React.FC = () => {
  const [activeStep, setActiveStep] = useState(0);
  const [cfg, setCfg] = useState<StackConfig>(createInitialConfig);
  const [previewTab, setPreviewTab] = useState(0);
  const [snack, setSnack] = useState<string | null>(null);

  const handlePresetChange = (preset: RuntimePreset) => {
    const d = PRESET_DEFAULTS[preset];
    setCfg((prev) => ({
      ...prev,
      preset,
      puid: d.puid,
      pgid: d.pgid,
      paths: { ...d.paths },
      podmanSelinuxZ: d.podmanSelinuxZ,
    }));
  };

  const updateTarget = (index: number, patch: Partial<TargetItem>) => {
    setCfg((prev) => {
      const next = [...prev.targets];
      next[index] = { ...next[index], ...patch };
      return { ...prev, targets: next };
    });
  };

  const addTarget = () => {
    const idx = cfg.targets.length + 1;
    setCfg((prev) => ({
      ...prev,
      targets: [
        ...prev.targets,
        {
          id: `target-${idx}`,
          encryptor: 'openpgp',
          keyFilename: `target-${idx}.asc`,
          publicKeyContent: '',
          expectedFingerprint: '',
          rcloneRemote: `remote${idx}:vw-backups/target-${idx}`,
          keepLocal: 3,
          allowRemotePrune: false,
          remoteKeepDays: 30,
        },
      ],
    }));
  };

  const removeTarget = (index: number) => {
    setCfg((prev) => ({
      ...prev,
      targets: prev.targets.filter((_, i) => i !== index),
    }));
  };

  const composeText = useMemo(() => generateComposeYml(cfg), [cfg]);
  const backupTomlText = useMemo(() => generateBackupToml(cfg), [cfg]);
  const envText = useMemo(() => generateEnvFile(cfg), [cfg]);
  const applyShText = useMemo(() => generateApplySh(cfg), [cfg]);

  const hasValidationErrors = useMemo(() => {
    if (cfg.targets.length === 0) return true;
    const ids = new Set<string>();
    for (const t of cfg.targets) {
      if (!isValidTargetId(t.id) || ids.has(t.id)) return true;
      ids.add(t.id);
      if (!t.rcloneRemote.includes(':')) return true;
      if (!validatePublicKey(t.encryptor, t.publicKeyContent).valid) return true;
    }
    return false;
  }, [cfg.targets]);

  const handleCopyCompose = async () => {
    try {
      await navigator.clipboard.writeText(composeText);
      setSnack('Copied compose.yml to clipboard.');
    } catch {
      setSnack('Clipboard access denied; copy from the preview below.');
    }
  };

  const handleDownloadZip = () => {
    const bytes = buildZipBundle(cfg);
    const blob = new Blob([bytes.buffer as ArrayBuffer], { type: 'application/zip' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = 'vw-stack.zip';
    document.body.appendChild(a);
    a.click();
    a.remove();
    URL.revokeObjectURL(url);
    setSnack('Downloaded vw-stack.zip.');
  };

  const previewContent = [composeText, backupTomlText, envText, applyShText][previewTab] ?? '';

  return (
    <Box sx={{ minHeight: '100vh', bgcolor: 'background.default', pb: 8 }}>
      <AppBar position="static" elevation={1}>
        <Toolbar>
          <SecurityIcon sx={{ mr: 1.5 }} />
          <Typography variant="h6" sx={{ flexGrow: 1 }}>
            Vaultwarden Distroless Stack Configurator
          </Typography>
          <Typography variant="caption" sx={{ opacity: 0.9 }}>
            Runs locally in browser
          </Typography>
        </Toolbar>
      </AppBar>

      <Container maxWidth="md" sx={{ mt: 3 }}>
        <Paper elevation={1} sx={{ p: 2.5, mb: 3 }}>
          <Stepper nonLinear activeStep={activeStep} alternativeLabel>
            {STEPS.map((label, idx) => (
              <Step key={label} completed={idx < activeStep}>
                <StepButton onClick={() => setActiveStep(idx)}>{label}</StepButton>
              </Step>
            ))}
          </Stepper>
        </Paper>

        {activeStep === 0 && (
          <Card elevation={1}>
            <CardContent sx={{ p: 3 }}>
              <Typography variant="h6" gutterBottom>
                Host environment and bind paths
              </Typography>
              <Typography variant="body2" color="text.secondary" sx={{ mb: 2 }}>
                Pick a preset to fill default UID/GID and path conventions. Every field below can be
                edited afterward.
              </Typography>

              <RadioGroup
                value={cfg.preset}
                onChange={(e) => handlePresetChange(e.target.value as RuntimePreset)}
              >
                <Grid container spacing={1.5} sx={{ mb: 3 }} alignItems="stretch">
                  {(Object.keys(PRESET_DEFAULTS) as RuntimePreset[]).map((key) => {
                    const p = PRESET_DEFAULTS[key];
                    const selected = cfg.preset === key;
                    return (
                      <Grid item xs={12} sm={6} key={key} sx={{ display: 'flex' }}>
                        <Paper
                          variant="outlined"
                          onClick={() => handlePresetChange(key)}
                          sx={{
                            p: 1.5,
                            width: '100%',
                            display: 'flex',
                            alignItems: 'flex-start',
                            cursor: 'pointer',
                            borderStyle: 'solid',
                            borderWidth: 2,
                            borderColor: selected ? 'primary.main' : 'divider',
                            bgcolor: selected ? 'rgba(21, 101, 192, 0.04)' : 'background.paper',
                            transition: 'border-color 120ms ease, background-color 120ms ease',
                            '&:hover': {
                              borderColor: selected ? 'primary.main' : 'text.secondary',
                            },
                          }}
                        >
                          <FormControlLabel
                            value={key}
                            control={<Radio size="small" sx={{ mt: -0.5 }} />}
                            sx={{ m: 0, width: '100%', alignItems: 'flex-start' }}
                            label={
                              <Box sx={{ ml: 0.5 }}>
                                <Typography variant="subtitle2">{p.label}</Typography>
                                <Typography
                                  variant="caption"
                                  color="text.secondary"
                                  sx={{ display: 'block', mt: 0.25 }}
                                >
                                  {p.subtitle}
                                </Typography>
                              </Box>
                            }
                          />
                        </Paper>
                      </Grid>
                    );
                  })}
                </Grid>
              </RadioGroup>

              <Grid container spacing={2}>
                <Grid item xs={12} sm={4}>
                  <TextField
                    fullWidth
                    size="small"
                    label="PUID"
                    helperText="Host user ID owning the mounted dirs"
                    value={cfg.puid}
                    onChange={(e) => setCfg({ ...cfg, puid: e.target.value })}
                  />
                </Grid>
                <Grid item xs={12} sm={4}>
                  <TextField
                    fullWidth
                    size="small"
                    label="PGID"
                    helperText="Host group ID owning the mounted dirs"
                    value={cfg.pgid}
                    onChange={(e) => setCfg({ ...cfg, pgid: e.target.value })}
                  />
                </Grid>
                <Grid item xs={12} sm={4}>
                  <TextField
                    fullWidth
                    size="small"
                    label="Timezone (TZ)"
                    helperText="Used for cron schedule (e.g. UTC, Asia/Shanghai)"
                    value={cfg.tz}
                    onChange={(e) => setCfg({ ...cfg, tz: e.target.value })}
                  />
                </Grid>
                <Grid item xs={12} sm={6}>
                  <TextField
                    fullWidth
                    size="small"
                    label="Vaultwarden DOMAIN"
                    helperText="Public HTTPS URL behind your reverse proxy"
                    value={cfg.domain}
                    onChange={(e) => setCfg({ ...cfg, domain: e.target.value })}
                  />
                </Grid>
                <Grid item xs={12} sm={6}>
                  <TextField
                    fullWidth
                    size="small"
                    label="Host bind address"
                    helperText="Keep 127.0.0.1:8080 if reverse proxy runs on this host"
                    value={cfg.bindAddr}
                    onChange={(e) => setCfg({ ...cfg, bindAddr: e.target.value })}
                  />
                </Grid>
              </Grid>

              <Stack spacing={0.5} sx={{ mt: 2 }}>
                <FormControlLabel
                  control={
                    <Switch
                      checked={cfg.signupsAllowed}
                      onChange={(e) => setCfg({ ...cfg, signupsAllowed: e.target.checked })}
                    />
                  }
                  label="Allow new account signups (disable after creating your own account)"
                />
                {cfg.preset === 'podman' && (
                  <FormControlLabel
                    control={
                      <Switch
                        checked={cfg.podmanSelinuxZ}
                        onChange={(e) => setCfg({ ...cfg, podmanSelinuxZ: e.target.checked })}
                      />
                    }
                    label="Append :Z SELinux relabeling flag to bind mounts (Fedora / RHEL)"
                  />
                )}
              </Stack>

              <Divider sx={{ my: 3 }} />
              <Typography variant="subtitle2" gutterBottom>
                Bind mount paths
              </Typography>
              <Grid container spacing={2}>
                {PATH_FIELDS.map(({ field, label, help }) => (
                  <Grid item xs={12} sm={6} key={field}>
                    <TextField
                      fullWidth
                      size="small"
                      label={label}
                      helperText={help}
                      value={cfg.paths[field]}
                      onChange={(e) =>
                        setCfg({
                          ...cfg,
                          paths: { ...cfg.paths, [field]: e.target.value },
                        })
                      }
                    />
                  </Grid>
                ))}
              </Grid>
            </CardContent>
          </Card>
        )}

        {activeStep === 1 && (
          <Stack spacing={2}>
            <Alert severity="info">
              Both <code>vw-packer</code> and <code>vw-shipper</code> mount the same{' '}
              <code>backup.toml</code> read-only so target IDs and remotes stay aligned. Only paste
              public keys below.
            </Alert>

            {cfg.targets.map((t, idx) => {
              const keyStatus = validatePublicKey(t.encryptor, t.publicKeyContent);
              const idOk = isValidTargetId(t.id);
              const remoteOk = t.rcloneRemote.includes(':');
              return (
                <Card key={idx} elevation={1}>
                  <CardContent sx={{ p: 3 }}>
                    <Stack
                      direction="row"
                      alignItems="center"
                      justifyContent="space-between"
                      sx={{ mb: 2 }}
                    >
                      <Typography variant="subtitle1" fontWeight={600}>
                        Target {idx + 1}: {t.id || '(unnamed)'}
                      </Typography>
                      {cfg.targets.length > 1 && (
                        <IconButton
                          size="small"
                          color="error"
                          onClick={() => removeTarget(idx)}
                          aria-label="Remove target"
                        >
                          <DeleteOutlineIcon />
                        </IconButton>
                      )}
                    </Stack>

                    <Grid container spacing={2}>
                      <Grid item xs={12} sm={4}>
                        <TextField
                          fullWidth
                          size="small"
                          label="Target ID"
                          value={t.id}
                          error={!idOk}
                          helperText={
                            idOk
                              ? 'Subdir name under /staging/ready/ [a-z0-9_-]'
                              : 'Only lowercase letters, digits, _ and - allowed'
                          }
                          onChange={(e) => updateTarget(idx, { id: e.target.value })}
                        />
                      </Grid>
                      <Grid item xs={12} sm={4}>
                        <FormControl fullWidth size="small">
                          <InputLabel>Encryptor</InputLabel>
                          <Select
                            label="Encryptor"
                            value={t.encryptor}
                            onChange={(e) => {
                              const enc = e.target.value as 'age' | 'openpgp';
                              updateTarget(idx, {
                                encryptor: enc,
                                keyFilename:
                                  enc === 'age'
                                    ? `${t.id || 'backup'}.pub`
                                    : `${t.id || 'backup'}.asc`,
                              });
                            }}
                          >
                            <MenuItem value="age">age (default, supports age-pq)</MenuItem>
                            <MenuItem value="openpgp">OpenPGP (Sequoia PQC + classic GPG)</MenuItem>
                          </Select>
                        </FormControl>
                      </Grid>
                      <Grid item xs={12} sm={4}>
                        <TextField
                          fullWidth
                          size="small"
                          label="Key filename"
                          helperText="Mounted as /keys/<filename> in vw-packer"
                          value={t.keyFilename}
                          onChange={(e) => updateTarget(idx, { keyFilename: e.target.value })}
                        />
                      </Grid>

                      <Grid item xs={12} sm={6}>
                        <TextField
                          fullWidth
                          size="small"
                          label="rclone remote destination"
                          placeholder="r2:vw-backups/s3-cold"
                          value={t.rcloneRemote}
                          error={!remoteOk}
                          helperText={
                            remoteOk
                              ? 'Format: <remote-name>:<path> from your rclone.conf'
                              : 'Must include ":" (e.g. r2:bucket/prefix)'
                          }
                          onChange={(e) => updateTarget(idx, { rcloneRemote: e.target.value })}
                        />
                      </Grid>
                      <Grid item xs={12} sm={3}>
                        <TextField
                          fullWidth
                          size="small"
                          type="number"
                          label="Keep local copies"
                          helperText="Retained in /staging"
                          value={t.keepLocal}
                          onChange={(e) =>
                            updateTarget(idx, {
                              keepLocal: Math.max(1, Number(e.target.value) || 1),
                            })
                          }
                        />
                      </Grid>
                      <Grid item xs={12} sm={3}>
                        <TextField
                          fullWidth
                          size="small"
                          type="number"
                          label="Remote keep days"
                          helperText="Used only if prune is on"
                          disabled={!t.allowRemotePrune}
                          value={t.remoteKeepDays}
                          onChange={(e) =>
                            updateTarget(idx, {
                              remoteKeepDays: Math.max(1, Number(e.target.value) || 30),
                            })
                          }
                        />
                      </Grid>

                      {t.encryptor === 'openpgp' && (
                        <Grid item xs={12}>
                          <TextField
                            fullWidth
                            size="small"
                            label="Expected OpenPGP fingerprint (optional)"
                            placeholder="40-char (v4) or 64-char (v6) hex fingerprint"
                            helperText="When set, vw-packer aborts if the mounted key fingerprint does not match"
                            value={t.expectedFingerprint}
                            onChange={(e) =>
                              updateTarget(idx, { expectedFingerprint: e.target.value })
                            }
                          />
                        </Grid>
                      )}

                      <Grid item xs={12}>
                        <TextField
                          fullWidth
                          multiline
                          minRows={3}
                          size="small"
                          label={
                            t.encryptor === 'age'
                              ? 'Public key (age1pq1... or age1...)'
                              : 'Public key (-----BEGIN PGP PUBLIC KEY BLOCK-----)'
                          }
                          value={t.publicKeyContent}
                          onChange={(e) => updateTarget(idx, { publicKeyContent: e.target.value })}
                        />
                        <Alert
                          severity={
                            keyStatus.level === 'ok'
                              ? 'success'
                              : keyStatus.level === 'warn'
                                ? 'warning'
                                : 'error'
                          }
                          sx={{ mt: 1 }}
                        >
                          {keyStatus.message}
                        </Alert>
                      </Grid>

                      <Grid item xs={12}>
                        <FormControlLabel
                          control={
                            <Switch
                              checked={t.allowRemotePrune}
                              onChange={(e) =>
                                updateTarget(idx, { allowRemotePrune: e.target.checked })
                              }
                            />
                          }
                          label="Allow shipper to delete old remote backups (keep off for S3/R2/B2 buckets with lifecycle rules)"
                        />
                      </Grid>
                    </Grid>
                  </CardContent>
                </Card>
              );
            })}

            <Button startIcon={<AddIcon />} variant="outlined" onClick={addTarget}>
              Add target
            </Button>
          </Stack>
        )}

        {activeStep === 2 && (
          <Card elevation={1}>
            <CardContent sx={{ p: 3 }}>
              <Typography variant="h6" gutterBottom>
                Schedule and webhook
              </Typography>

              <Stack direction="row" spacing={1} flexWrap="wrap" useFlexGap sx={{ mb: 2 }}>
                {CRON_PRESETS.map((p) => (
                  <Chip
                    key={p.expr}
                    label={p.label}
                    color={cfg.cron === p.expr ? 'primary' : 'default'}
                    onClick={() => setCfg({ ...cfg, cron: p.expr })}
                  />
                ))}
              </Stack>

              <Grid container spacing={2} sx={{ mb: 3 }}>
                <Grid item xs={12} sm={6}>
                  <TextField
                    fullWidth
                    size="small"
                    label="Cron expression"
                    helperText="5-field (min hr dom mon dow) or 6-field (with sec), in TZ"
                    value={cfg.cron}
                    onChange={(e) => setCfg({ ...cfg, cron: e.target.value })}
                  />
                </Grid>
                <Grid item xs={12} sm={6}>
                  <TextField
                    fullWidth
                    size="small"
                    type="number"
                    label="Retention floor"
                    helperText="Minimum local copies kept per target even if keep_local is lower"
                    value={cfg.retentionFloor}
                    onChange={(e) =>
                      setCfg({ ...cfg, retentionFloor: Math.max(1, Number(e.target.value) || 1) })
                    }
                  />
                </Grid>
              </Grid>

              <Divider sx={{ my: 2 }} />
              <FormControlLabel
                control={
                  <Switch
                    checked={cfg.webhook.enabled}
                    onChange={(e) =>
                      setCfg({
                        ...cfg,
                        webhook: { ...cfg.webhook, enabled: e.target.checked },
                      })
                    }
                  />
                }
                label="Send HTTP POST webhook after each upload or failure"
              />

              {cfg.webhook.enabled && (
                <Grid container spacing={2} sx={{ mt: 1 }}>
                  <Grid item xs={12} sm={8}>
                    <TextField
                      fullWidth
                      size="small"
                      label="Webhook URL"
                      helperText="Works with Healthchecks.io, Uptime Kuma, ntfy, or a Cloudflare Worker"
                      value={cfg.webhook.url}
                      onChange={(e) =>
                        setCfg({
                          ...cfg,
                          webhook: { ...cfg.webhook, url: e.target.value },
                        })
                      }
                    />
                  </Grid>
                  <Grid item xs={12} sm={4}>
                    <FormControl fullWidth size="small">
                      <InputLabel>Body format</InputLabel>
                      <Select
                        label="Body format"
                        value={cfg.webhook.format}
                        onChange={(e) =>
                          setCfg({
                            ...cfg,
                            webhook: {
                              ...cfg.webhook,
                              format: e.target.value as 'json' | 'text',
                            },
                          })
                        }
                      >
                        <MenuItem value="json">JSON</MenuItem>
                        <MenuItem value="text">Plain text (ntfy)</MenuItem>
                      </Select>
                    </FormControl>
                  </Grid>
                  <Grid item xs={12} sm={6}>
                    <TextField
                      fullWidth
                      size="small"
                      label="HMAC secret env var name"
                      helperText="Set the actual secret in .env under this name to send X-Signature-256"
                      value={cfg.webhook.hmacSecretEnv}
                      onChange={(e) =>
                        setCfg({
                          ...cfg,
                          webhook: { ...cfg.webhook, hmacSecretEnv: e.target.value },
                        })
                      }
                    />
                  </Grid>
                  <Grid item xs={12} sm={6}>
                    <TextField
                      fullWidth
                      size="small"
                      type="number"
                      label="Request timeout (seconds)"
                      value={cfg.webhook.timeoutSecs}
                      onChange={(e) =>
                        setCfg({
                          ...cfg,
                          webhook: {
                            ...cfg.webhook,
                            timeoutSecs: Math.max(1, Number(e.target.value) || 15),
                          },
                        })
                      }
                    />
                  </Grid>
                </Grid>
              )}
            </CardContent>
          </Card>
        )}

        {activeStep === 3 && (
          <Card elevation={1}>
            <CardContent sx={{ p: 3 }}>
              <Typography variant="h6" gutterBottom>
                Export deployment bundle
              </Typography>

              {hasValidationErrors && (
                <Alert severity="error" sx={{ mb: 2 }}>
                  Fix the validation errors in step 2 (target ID, rclone remote, or public key)
                  before downloading.
                </Alert>
              )}

              {usesAbsolutePaths(cfg) ? (
                <Alert severity="info" sx={{ mb: 2 }}>
                  Absolute paths are set. After unzipping <code>vw-stack.zip</code>, run{' '}
                  <code>sh ./apply.sh</code> to verify parent mount points and copy{' '}
                  <code>backup.toml</code> and keys into place.
                </Alert>
              ) : (
                <Alert severity="success" sx={{ mb: 2 }}>
                  Relative paths are set. Unzip <code>vw-stack.zip</code>, add{' '}
                  <code>./rclone/rclone.conf</code>, and run{' '}
                  <code>{cfg.preset === 'podman' ? 'podman' : 'docker'} compose up -d</code>.
                </Alert>
              )}

              <Stack direction={{ xs: 'column', sm: 'row' }} spacing={2} sx={{ mb: 3 }}>
                <Button
                  variant="contained"
                  size="large"
                  startIcon={<DownloadIcon />}
                  disabled={hasValidationErrors}
                  onClick={handleDownloadZip}
                >
                  Download vw-stack.zip
                </Button>
                <Button
                  variant="outlined"
                  size="large"
                  startIcon={<ContentCopyIcon />}
                  onClick={handleCopyCompose}
                >
                  Copy compose.yml
                </Button>
              </Stack>

              <Tabs value={previewTab} onChange={(_, v) => setPreviewTab(v)} sx={{ mb: 1 }}>
                <Tab label="compose.yml" />
                <Tab label="backup.toml" />
                <Tab label=".env" />
                <Tab label="apply.sh" />
              </Tabs>

              <Box
                component="pre"
                sx={{
                  p: 2,
                  bgcolor: '#1e1e1e',
                  color: '#e0e0e0',
                  borderRadius: 1,
                  overflowX: 'auto',
                  fontSize: '0.8rem',
                  maxHeight: 420,
                  m: 0,
                }}
              >
                {previewContent}
              </Box>
            </CardContent>
          </Card>
        )}

        <Stack direction="row" justifyContent="space-between" sx={{ mt: 3 }}>
          <Button
            disabled={activeStep === 0}
            onClick={() => setActiveStep((s) => Math.max(0, s - 1))}
          >
            Back
          </Button>
          {activeStep < STEPS.length - 1 && (
            <Button
              variant="contained"
              onClick={() => setActiveStep((s) => Math.min(STEPS.length - 1, s + 1))}
            >
              Next
            </Button>
          )}
        </Stack>
      </Container>

      <Snackbar
        open={Boolean(snack)}
        autoHideDuration={3500}
        onClose={() => setSnack(null)}
        message={snack}
      />
    </Box>
  );
};
