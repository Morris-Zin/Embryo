# Production Go-Live & Operations Runbook

This runbook covers deploying, verifying, backing up, and rolling back Khitmee-ERPNext (`khitmee-edge`, `khitmee-scheduler`, `khitmee_ops`, and unmodified ERPNext v16 Oracle) in production.

## 1. Pre-Flight Requirements

1. **Secrets & Environment (`.env` in `runtime-config/`)**
   - `DB_PASSWORD`: strong random password (never default `123`).
   - `KHITMEE_SCHEDULER_TOKEN`: 32-byte hex secret (`openssl rand -hex 32`), never `khitmee-local-parity`.
   - `FRAPPE_SITE_NAME_HEADER`: production FQDN (for example `erp.khitmee.com`).
   - `KHITMEE_EDGE_IMAGE`: immutable release tag/digest built from `backend-rust/Dockerfile`.
   - `KHITMEE_PARITY_INTERNAL_ENABLED=0` and `KHITMEE_EDGE_FASTPATH_BIN_FIRST=0` (enforced by `runtime-config/prod.yaml`).
2. **TLS Termination**
   - Terminate HTTPS at the edge proxy (Caddy/Traefik/Nginx) before enabling HSTS (`Strict-Transport-Security`).
   - Set `TRUST_UPSTREAM_FORWARDED_PROTO=on` and pin `UPSTREAM_REAL_IP_ADDRESS` to the trusted reverse proxy IP.
3. **VPS Sizing Matrix**

| Host Profile | `MARIADB_BUFFER_POOL_SIZE` | `MARIADB_MAX_CONNECTIONS` | `KHITMEE_DB_POOL_MAX` | `KHITMEE_DB_COUNTER_RESERVE` (bool) | `REDIS_QUEUE_MAXMEMORY` |
|---|---|---|---|---|---|
| 2 GiB / 2 vCPU | `320M` | `40` | `4` | `1` | `64mb` |
| 4 GiB / 2–4 vCPU | `1024M` | `100` | `6` | `1` | `128mb` |
| 8 GiB / 4 vCPU | `2048M` | `150` | `8` | `1` | `256mb` |

## 2. Build & Deploy

```bash
docker build -t khitmee-erpnext-app:v0.1.0 apps/khitmee_ops/
docker build -t khitmee-edge:v0.1.0 backend-rust/
```

Set `CUSTOM_IMAGE=khitmee-erpnext-app`, `CUSTOM_TAG=v0.1.0`, and `KHITMEE_EDGE_IMAGE=khitmee-edge:v0.1.0` in `runtime-config/.env`.

### Fresh Site Bootstrap (First-Time Provisioning)

Because `runtime-config/prod.yaml` enforces strict HTTP 200 healthchecks against `Host: $FRAPPE_SITE_NAME_HEADER` before starting `khitmee-edge`, `khitmee-scheduler`, and `frontend`, provision the site before bringing up the full stack. Load `runtime-config/.env` into your shell first and export an initial `ADMIN_PASSWORD` for the `Administrator` user:

```bash
set -a
source runtime-config/.env
set +a
: "${FRAPPE_SITE_NAME_HEADER:?FRAPPE_SITE_NAME_HEADER must be set in runtime-config/.env}"
: "${DB_PASSWORD:?DB_PASSWORD must be set in runtime-config/.env}"
: "${ADMIN_PASSWORD:?Export ADMIN_PASSWORD for the initial Administrator account}"

docker compose --env-file runtime-config/.env \
  -f runtime-config/compose.yaml \
  -f runtime-config/mariadb.yaml \
  -f runtime-config/redis.yaml \
  -f runtime-config/prod.yaml \
  up -d db redis-cache redis-queue

docker compose --env-file runtime-config/.env \
  -f runtime-config/compose.yaml \
  -f runtime-config/mariadb.yaml \
  -f runtime-config/redis.yaml \
  -f runtime-config/prod.yaml \
  run --rm configurator

docker compose --env-file runtime-config/.env \
  -f runtime-config/compose.yaml \
  -f runtime-config/mariadb.yaml \
  -f runtime-config/redis.yaml \
  -f runtime-config/prod.yaml \
  run --rm -T --no-deps backend \
  bench new-site "$FRAPPE_SITE_NAME_HEADER" \
    --mariadb-root-password "$DB_PASSWORD" \
    --admin-password "$ADMIN_PASSWORD" \
    --mariadb-user-host-login-scope='%' \
    --install-app erpnext \
    --install-app khitmee_ops
```

### Start / Upgrade Production Stack

```bash
docker compose --env-file runtime-config/.env \
  -f runtime-config/compose.yaml \
  -f runtime-config/mariadb.yaml \
  -f runtime-config/redis.yaml \
  -f runtime-config/prod.yaml \
  up -d
```

Keep the standard Frappe `scheduler` service enabled in production so core ERPNext housekeeping (`clear_expired_sessions`, `delete_temp_files`, `email_queue.flush`, `Error Log` pruning) continues alongside `khitmee-scheduler`.

## 3. Database Migration, Indexes & Triggers

After every app upgrade or fresh site provisioning:

```bash
docker compose -f runtime-config/compose.yaml -f runtime-config/mariadb.yaml -f runtime-config/redis.yaml -f runtime-config/prod.yaml \
  exec -T backend bench --site "$FRAPPE_SITE_NAME_HEADER" migrate

docker compose -f runtime-config/compose.yaml -f runtime-config/mariadb.yaml -f runtime-config/redis.yaml -f runtime-config/prod.yaml \
  exec -T backend bench --site "$FRAPPE_SITE_NAME_HEADER" execute khitmee_ops.setup.indexes.verify_repost_triggers_installed
```

Confirm the trigger check returns `[true, []]` (no missing triggers) and that `tabKhitmee Catalog Tombstone` and `tabKhitmee Profit Day State` exist.

## 4. Health & Observability Probes

- **Edge Liveness (no DB pool hit):** `GET http://127.0.0.1:8088/livez` -> `200 {"status":"ok","service":"khitmee-edge"}`
- **Scheduler Liveness (no DB pool hit):** `GET http://127.0.0.1:8089/livez` -> `200 {"status":"ok","service":"khitmee-scheduler"}`
- **Readiness (verifies MariaDB):** `GET http://127.0.0.1:8088/healthz` -> `200 {"status":"ok","db_ok":true,...}`
- **Metrics & Admission Counters:** `GET http://127.0.0.1:8088/metrics`
- **External Ingress Blocking:** verify external requests to `/api/method/khitmee_ops.api.internal_scheduler.*` and `/internal/parity/*` return HTTP `403`.

## 5. Automated Backups & Restore Drills

Schedule `tools/ops/backup_site.sh` via host `cron` or `systemd.timer` (never mount `/var/run/docker.sock` inside a container):

```bash
SITE_NAME=erp.khitmee.com DB_PASSWORD="$DB_PASSWORD" BACKUP_ROOT=/var/backups/khitmee \
  bash tools/ops/backup_site.sh
```

Verify every backup archive weekly with:

```bash
bash tools/ops/restore_verify.sh /var/backups/khitmee/erp.khitmee.com/<TIMESTAMP>
```

To restore `database.sql.gz` into the target site database (quiescing all traffic and DB writers before import, then restarting after verification):

```bash
(
  set -euo pipefail
  set -a
  source runtime-config/.env
  set +a
  : "${FRAPPE_SITE_NAME_HEADER:?FRAPPE_SITE_NAME_HEADER must be set in runtime-config/.env}"
  : "${DB_PASSWORD:?DB_PASSWORD must be set in runtime-config/.env}"

  COMPOSE=(docker compose --env-file runtime-config/.env
    -f runtime-config/compose.yaml -f runtime-config/mariadb.yaml
    -f runtime-config/redis.yaml -f runtime-config/prod.yaml)

  DB_NAME="$(
    "${COMPOSE[@]}" exec -T backend python3 -c \
      "import json, sys; print(json.load(open('/home/frappe/frappe-bench/sites/' + sys.argv[1] + '/site_config.json'))['db_name'])" \
      "$FRAPPE_SITE_NAME_HEADER"
  )"
  : "${DB_NAME:?Failed to resolve db_name from site_config.json}"

  "${COMPOSE[@]}" stop frontend khitmee-edge khitmee-scheduler backend \
    queue-short queue-long queue-sale-posting scheduler websocket

  gzip -dc /var/backups/khitmee/erp.khitmee.com/<TIMESTAMP>/database.sql.gz | \
    "${COMPOSE[@]}" exec -T -e MYSQL_PWD="$DB_PASSWORD" db mariadb --user=root "$DB_NAME"

  "${COMPOSE[@]}" up -d
  "${COMPOSE[@]}" exec -T backend \
    bench --site "$FRAPPE_SITE_NAME_HEADER" execute khitmee_ops.setup.indexes.verify_repost_triggers_installed
)
```

Because `runtime-config/prod.yaml` enables MariaDB `ROW` binlogs (`--log-bin=mariadb-bin --binlog-row-image=FULL --gtid-strict-mode=1 --expire-logs-days=7`), point-in-time recovery (PITR) replays binary logs from the `--master-data=2` coordinate recorded in `database.sql.gz`.

## 6. Emergency Rollback

`khitmee-edge` is strictly additive over unmodified ERPNext v16. To immediately route all traffic back to the ERPNext Oracle without schema changes:

1. Switch the Nginx upstream template from `khitmee-edge` back to `backend:8000` and reload `frontend`.
2. Stop `khitmee-edge` and `khitmee-scheduler`; leave `backend`, `queue-short`, `queue-long`, `queue-sale-posting`, and `scheduler` running.
3. All Sales Invoices, Stock Entries, SLE/GL/PLE rows, and `tabKhitmee Profit Day State` rows remain standard ERPNext database state.
