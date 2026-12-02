#!/usr/bin/env bash
set -euo pipefail
umask 077

stack_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo_dir=$(cd -- "$stack_dir/../../.." && pwd)
state_dir=/srv/khitmee-oracle
site=bench-loadtest.localhost
bench_dir=/home/frappe/frappe-bench
source_backend=khitmee-perf-backend-1

compose() {
    # Shell environment takes precedence over Compose's env file.
    env -u DB_PASSWORD -u SITE_NAME -u ORACLE_STATE_DIR -u ORACLE_ERP_IMAGE \
        -u ORACLE_DB_IMAGE -u ORACLE_CACHE_IMAGE -u ORACLE_QUEUE_IMAGE \
        -u RESTART_POLICY -u TRUST_UPSTREAM_FORWARDED_PROTO -u UPSTREAM_REAL_IP_ADDRESS \
        -u UPSTREAM_REAL_IP_HEADER -u UPSTREAM_REAL_IP_RECURSIVE -u FORWARDED_ALLOW_IPS \
        -u PROXY_READ_TIMEOUT -u CLIENT_MAX_BODY_SIZE PULL_POLICY=never \
        docker compose --project-name khitmee-oracle --env-file "$state_dir/compose.env" \
        -f "$repo_dir/perf-suite/docker/compose.base.yaml" \
        -f "$stack_dir/compose.oracle.yaml" "$@"
}

source_image() {
    local image_ref
    image_ref=$(docker inspect --format '{{.Image}}' "khitmee-perf-$1-1")
    docker image inspect --format '{{if .RepoDigests}}{{index .RepoDigests 0}}{{else}}{{.Id}}{{end}}' "$image_ref"
}

db_sql() {
    compose exec -T db bash -c 'MYSQL_PWD="$MYSQL_ROOT_PASSWORD" exec mariadb --user=root --batch --skip-column-names'
}

cleanup_snapshot() {
    rm -rf -- "$backup_dir"
    if [[ -n "${restore_db_settings:-}" ]]; then
        db_sql <<<"$restore_db_settings"
    fi
}

bootstrap() {
    install -d -m 700 "$state_dir"
    exec 9>"$state_dir/bootstrap.lock"
    flock -n 9
    if [[ -f "$state_dir/restored" ]]; then
        echo "Oracle already restored. Run '$0 compose up -d' to start it." >&2
        exit 1
    fi

    local source_network source_sites erp_image
    backup_dir=$(mktemp -d "$state_dir/snapshot.XXXXXXXX")
    trap cleanup_snapshot EXIT
    chown 1000:0 "$backup_dir"
    test "$(docker inspect --format '{{index .Config.Labels "com.docker.compose.project"}}' "$source_backend")" = khitmee-perf
    source_sites=$(docker inspect --format "{{range .Mounts}}{{if eq .Destination \"$bench_dir/sites\"}}{{.Name}}{{end}}{{end}}" "$source_backend")
    test "$source_sites" = perf-sites
    source_network=$(docker inspect --format '{{range .NetworkSettings.Networks}}{{.NetworkID}}{{end}}' "$source_backend")
    erp_image=$(source_image backend)

    if [[ ! -d "$state_dir/khitmee_ops" ]]; then
        docker cp "$source_backend:$bench_dir/apps/khitmee_ops" "$backup_dir/app"
        mv -- "$backup_dir/app" "$state_dir/khitmee_ops"
    fi
    if [[ ! -f "$state_dir/compose.env" ]]; then
        cat >"$backup_dir/compose.env" <<EOF
ORACLE_STATE_DIR=$state_dir
SITE_NAME=$site
DB_PASSWORD=$(openssl rand -hex 32)
ORACLE_ERP_IMAGE=$erp_image
ORACLE_DB_IMAGE=$(source_image db)
ORACLE_CACHE_IMAGE=$(source_image redis-cache)
ORACLE_QUEUE_IMAGE=$(source_image redis-queue)
EOF
        mv -- "$backup_dir/compose.env" "$state_dir/compose.env"
    fi

    # Bench needs writable site metadata for locks, logs and backup rotation.
    # Copy only the input files and keep the source sites volume read-only.
    install -d -m 700 -o 1000 "$backup_dir/sites"
    docker run --rm -i --pull never --network "$source_network" \
        --workdir "$bench_dir" --user 1000:0 \
        --mount "type=volume,src=$source_sites,dst=/source,readonly" \
        --mount "type=bind,src=$state_dir/khitmee_ops,dst=$bench_dir/apps/khitmee_ops,readonly" \
        --mount "type=bind,src=$backup_dir,dst=/snapshot" \
        --mount "type=bind,src=$backup_dir/sites,dst=$bench_dir/sites" \
        -e "ORACLE_SITE=$site" -e "PYTHONPATH=$bench_dir/apps/khitmee_ops" \
        --entrypoint bash "$erp_image" -se <<'BACKUP'
umask 077
mkdir -p "sites/$ORACLE_SITE/private" "sites/$ORACLE_SITE/logs"
cp /source/apps.txt /source/common_site_config.json sites/
cp "/source/$ORACLE_SITE/site_config.json" "sites/$ORACLE_SITE/"
cp -r "/source/$ORACLE_SITE/public" "sites/$ORACLE_SITE/"
cp -r "/source/$ORACLE_SITE/private/files" "sites/$ORACLE_SITE/private/"
if ! bench --site "$ORACLE_SITE" backup --with-files --ignore-backup-conf --verbose \
    --backup-path-db /snapshot/db.sql.gz --backup-path-conf /snapshot/site.json \
    --backup-path-files /snapshot/public.tar --backup-path-private-files /snapshot/private.tar \
    >/snapshot/backup.log 2>&1; then
    grep -E '^Backup failed|^[[:space:]]*File "|^[A-Za-z.]+Error:' /snapshot/backup.log | cut -d: -f1 >&2
    exit 1
fi
echo "Created database and file snapshot for $ORACLE_SITE."
BACKUP

    compose up -d configurator
    local configurator_id
    configurator_id=$(compose ps --all --quiet configurator)
    test "$(docker wait "$configurator_id")" = 0

    local buffer_size flush_mode log_size io_capacity
    read -r buffer_size flush_mode log_size io_capacity < <(db_sql <<<'SELECT
        @@GLOBAL.innodb_buffer_pool_size, @@GLOBAL.innodb_flush_log_at_trx_commit,
        @@GLOBAL.innodb_log_file_size, @@GLOBAL.innodb_io_capacity;')
    restore_db_settings="SET GLOBAL innodb_buffer_pool_size = $buffer_size,
        innodb_flush_log_at_trx_commit = $flush_mode,
        innodb_log_file_size = $log_size, innodb_io_capacity = $io_capacity;"
    db_sql <<<'SET GLOBAL innodb_buffer_pool_size = 805306368,
        innodb_flush_log_at_trx_commit = 2,
        innodb_log_file_size = 536870912, innodb_io_capacity = 1000;'

    install -m 600 -o 1000 "$state_dir/compose.env" "$backup_dir/restore.env"
    compose run --rm --no-deps -T \
        -e "ORACLE_SITE=$site" -v "$backup_dir:/snapshot" backend bash -se <<'RESTORE'
umask 077
db_name=$(env/bin/python - <<'PYTHON'
import json
import os
from pathlib import Path
from secrets import token_hex

config = json.loads(Path("/snapshot/site.json").read_text())
for key in ("db_host", "db_port", "db_socket", "redis_cache", "redis_queue", "redis_socketio"):
    config.pop(key, None)
site_config = Path("sites") / os.environ["ORACLE_SITE"] / "site_config.json"
db_password = json.loads(site_config.read_text())["db_password"] if site_config.exists() else token_hex(32)
config.update(
    db_password=db_password,
    host_name="http://127.0.0.1:18087",
    mute_emails=1,
    pause_scheduler=0,
)
site_config.parent.mkdir(exist_ok=True)
site_config.write_text(json.dumps(config, indent=2) + "\n")
print(config["db_name"])
PYTHON
)

# The trigger definers use 'db_user'@'%'. The default restore command
# scopes its new account to the transient restore container's hostname.
root_password=$(sed -n 's/^DB_PASSWORD=//p' /snapshot/restore.env)
if ! bench new-site "$ORACLE_SITE" --force --db-type mariadb --db-name "$db_name" \
    --mariadb-user-host-login-scope '%' --source-sql /snapshot/db.sql.gz \
    < <(printf '%s\n' "$root_password") >/snapshot/restore.log 2>&1; then
    echo "Restore failed for $ORACLE_SITE." >&2
    grep -Eo 'ERROR [0-9]+ \([[:alnum:]]+\) at line [0-9]+' /snapshot/restore.log >&2 || true
    exit 1
fi
for archive in /snapshot/public.tar /snapshot/private.tar; do
    tar -xf "$archive" --strip-components=2 -C "sites/$ORACLE_SITE"
done
echo "Restored $ORACLE_SITE with public and private files."
bench --site "$ORACLE_SITE" enable-scheduler
RESTORE
    db_sql <<<"$restore_db_settings"
    restore_db_settings=
    touch "$state_dir/restored"
    compose up -d
}

case "${1:-}" in
    bootstrap) bootstrap ;;
    compose)
        shift
        test -f "$state_dir/restored" || { echo "Run '$0 bootstrap' first." >&2; exit 1; }
        compose "$@"
        ;;
    *) echo "Usage: $0 bootstrap | compose <command> [args...]" >&2; exit 2 ;;
esac
