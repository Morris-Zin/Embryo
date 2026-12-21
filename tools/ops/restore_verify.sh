#!/usr/bin/env bash
set -euo pipefail

BACKUP_DIR="${1:?Usage: restore_verify.sh <backup-dir>}"

if [[ ! -f "${BACKUP_DIR}/SHA256SUMS" ]]; then
	echo "Missing SHA256SUMS in ${BACKUP_DIR}" >&2
	exit 1
fi

(
	cd "${BACKUP_DIR}"
	sha256sum -c SHA256SUMS
)

gzip -t "${BACKUP_DIR}/database.sql.gz"
tar -tzf "${BACKUP_DIR}/site-files.tar.gz" >/dev/null

HEADER="$(gzip -dc "${BACKUP_DIR}/database.sql.gz" | awk 'NR <= 40 { print }')"
if ! grep -q "CHANGE MASTER TO\|MariaDB dump\|MySQL dump" <<< "${HEADER}"; then
	echo "SQL dump header verification failed in ${BACKUP_DIR}/database.sql.gz" >&2
	exit 1
fi

echo "Verified backup integrity: ${BACKUP_DIR}"
