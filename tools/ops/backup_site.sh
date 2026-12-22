#!/usr/bin/env bash
set -euo pipefail
umask 077

COMPOSE_DIR="${COMPOSE_DIR:-runtime-config}"
COMPOSE_FILES="${COMPOSE_FILES:-compose.yaml:mariadb.yaml:redis.yaml:prod.yaml}"
SITE_NAME="${SITE_NAME:?SITE_NAME is required}"
BACKUP_ROOT="${BACKUP_ROOT:-/var/backups/khitmee}"
BACKUP_KEEP_DAYS="${BACKUP_KEEP_DAYS:-14}"
DB_PASSWORD="${DB_PASSWORD:?DB_PASSWORD is required}"

TIMESTAMP="$(date -u +%Y%m%dT%H%M%SZ)"
DEST_DIR="${BACKUP_ROOT}/${SITE_NAME}/${TIMESTAMP}"
mkdir -p -m 0700 "${BACKUP_ROOT}/${SITE_NAME}" "${DEST_DIR}"
chmod 0700 "${BACKUP_ROOT}/${SITE_NAME}" "${DEST_DIR}"

IFS=':' read -r -a FILE_LIST <<< "${COMPOSE_FILES}"
COMPOSE_ARGS=()
COMPOSE_ENV_FILE="${COMPOSE_ENV_FILE:-${COMPOSE_DIR}/.env}"
if [[ -f "${COMPOSE_ENV_FILE}" ]]; then
	COMPOSE_ARGS+=(--env-file "${COMPOSE_ENV_FILE}")
fi
for f in "${FILE_LIST[@]}"; do
	COMPOSE_ARGS+=(-f "${COMPOSE_DIR}/${f}")
done

DB_NAME="$(
	docker compose "${COMPOSE_ARGS[@]}" exec -T backend \
		python3 -c "import json, sys; print(json.load(open('/home/frappe/frappe-bench/sites/' + sys.argv[1] + '/site_config.json'))['db_name'])" \
		"${SITE_NAME}"
)"

if [[ -z "${DB_NAME}" ]]; then
	echo "Failed to resolve db_name for site ${SITE_NAME}" >&2
	exit 1
fi

SQL_ARCHIVE="${DEST_DIR}/database.sql.gz"
SITES_ARCHIVE="${DEST_DIR}/site-files.tar.gz"

docker compose "${COMPOSE_ARGS[@]}" exec -T -e MYSQL_PWD="${DB_PASSWORD}" db \
	mariadb-dump \
	--user=root \
	--single-transaction \
	--quick \
	--routines \
	--triggers \
	--events \
	--master-data=2 \
	"${DB_NAME}" | gzip -c > "${SQL_ARCHIVE}"

docker compose "${COMPOSE_ARGS[@]}" exec -T backend \
	tar -C /home/frappe/frappe-bench/sites -czf - \
	"${SITE_NAME}/site_config.json" \
	"${SITE_NAME}/public/files" \
	"${SITE_NAME}/private/files" > "${SITES_ARCHIVE}"

(
	cd "${DEST_DIR}"
	sha256sum database.sql.gz site-files.tar.gz > SHA256SUMS
)

find "${BACKUP_ROOT}/${SITE_NAME}" -mindepth 1 -maxdepth 1 -type d -mtime +"${BACKUP_KEEP_DAYS}" -exec rm -rf {} +

echo "Backup completed: ${DEST_DIR}"
