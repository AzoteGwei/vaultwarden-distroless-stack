#!/bin/sh
# Pure POSIX deployment helper ("scalpel" installer) for custom absolute host/ZFS paths.
# For default `./` relative paths, you do NOT need this script — just run `docker compose up -d`.
set -eu

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
ENV_FILE="${SCRIPT_DIR}/.env"

if [ -f "${ENV_FILE}" ]; then
  # shellcheck disable=SC1090
  . "${ENV_FILE}"
fi

PUID="${PUID:-65532}"
PGID="${PGID:-65532}"
VW_DATA_PATH="${VW_DATA_PATH:-./vw-data}"
VW_STAGING_PATH="${VW_STAGING_PATH:-./vw-staging}"
VW_CONFIGS_PATH="${VW_CONFIGS_PATH:-./configs}"
VW_KEYS_PATH="${VW_KEYS_PATH:-./keys}"
VW_RCLONE_PATH="${VW_RCLONE_PATH:-./rclone}"
VW_STATE_PATH="${VW_STATE_PATH:-./shipper-state}"

check_parent_mount() {
  target_path="$1"
  case "${target_path}" in
    /*)
      parent_dir=$(dirname -- "${target_path}")
      if [ ! -d "${parent_dir}" ]; then
        echo "ERROR: parent directory '${parent_dir}' for '${target_path}' does not exist." >&2
        echo "Refusing to create directories on an unmounted ZFS dataset / root filesystem." >&2
        exit 1
      fi
      ;;
  esac
}

for p in \
  "${VW_DATA_PATH}" \
  "${VW_STAGING_PATH}" \
  "${VW_CONFIGS_PATH}" \
  "${VW_KEYS_PATH}" \
  "${VW_RCLONE_PATH}" \
  "${VW_STATE_PATH}"
do
  check_parent_mount "${p}"
  mkdir -p "${p}"
done

if [ -f "${SCRIPT_DIR}/configs/backup.toml" ]; then
  dst="${VW_CONFIGS_PATH}/backup.toml"
  [ "${SCRIPT_DIR}/configs/backup.toml" -ef "${dst}" ] || cp "${SCRIPT_DIR}/configs/backup.toml" "${dst}"
fi

if [ -d "${SCRIPT_DIR}/keys" ]; then
  for k in "${SCRIPT_DIR}/keys"/*; do
    [ -f "${k}" ] || continue
    dst="${VW_KEYS_PATH}/$(basename -- "${k}")"
    [ "${k}" -ef "${dst}" ] || cp "${k}" "${dst}"
  done
fi

echo "Verified directories and placed configs/public keys."
echo "Reminder: ensure UID:GID ${PUID}:${PGID} has appropriate permissions/ACLs (do NOT chmod on ZFS aclmode=restricted)."

if command -v docker >/dev/null 2>&1; then
  docker compose -f "${SCRIPT_DIR}/compose.yml" config --quiet
  echo "compose.yml validated successfully with docker compose."
elif command -v podman >/dev/null 2>&1; then
  podman compose -f "${SCRIPT_DIR}/compose.yml" config >/dev/null
  echo "compose.yml validated successfully with podman compose."
else
  echo "WARNING: neither docker nor podman found in PATH; skipped compose syntax validation."
fi
