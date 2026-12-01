#!/usr/bin/env bash
set -euo pipefail
umask 077

bench_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
state=${VERIFY_STATE_DIR:-"$HOME/.local/state/khitmee-verify"}
mkdir -p -- "$state"
state=$(cd -- "$state" && pwd)
exec 9>"$state/setup.lock"
flock 9

site=verify-e1.localhost
tree_digest() {
    (cd -- "$1" && find . -type f ! -name '*.pyc' -print0 | LC_ALL=C sort -z | xargs -0 -r sha256sum | sha256sum)
}
if [[ ${VERIFY_APP_FROM_CHECKOUT:-0} == 1 ]]; then
    # Verify the app code under review (this checkout), not the perf snapshot.
    # The digest is computed, not pinned: the checkout is the thing being judged.
    VERIFY_APP_SOURCE=$(cd -- "$bench_dir/../../../apps/khitmee_ops" && pwd)
    app_digest=$(tree_digest "$VERIFY_APP_SOURCE")
    app_digest=${app_digest%% *}
else
    app_digest=6d709bab3a2c891dc27f6ee9d2f0d93d814647313e2f37428a8693aa38a44ad2
fi
app_dir="$state/app-$app_digest/khitmee_ops"
if [[ ! -d "$app_dir" ]]; then
    source_dir=${VERIFY_APP_SOURCE:-/srv/khitmee-perf/apps/khitmee_ops}
    scratch=$(mktemp -d "$state/app.XXXXXX")
    mkdir "$scratch/khitmee_ops"
    (
        cd -- "$source_dir"
        find . -type f ! -name '*.pyc' -print0 | tar --null -T - -cf -
    ) | tar -xf - -C "$scratch/khitmee_ops"
    actual_digest=$(
        cd -- "$scratch/khitmee_ops"
        find . -type f -print0 | LC_ALL=C sort -z | xargs -0 -r sha256sum | sha256sum
    )
    if [[ ${actual_digest%% *} != "$app_digest" ]]; then
        printf 'Khitmee Ops source snapshot differs from pin %s\n' "$app_digest" >&2
        exit 1
    fi
    chmod -R a+rX "$scratch"
    mv -T "$scratch" "$state/app-$app_digest"
fi

repo_git=(git -C "$bench_dir")
if ! "${repo_git[@]}" rev-parse --git-dir >/dev/null 2>&1; then
    # A Windows Git worktree can contain a drive-letter gitdir.
    repo_git=(git.exe -C "$(wslpath -w "$bench_dir")")
fi
head=$("${repo_git[@]}" rev-parse HEAD | tr -d '\r')
judge_git="$state/judge.git"
if [[ ! -f "$judge_git/HEAD" ]]; then
    git init --bare --quiet "$judge_git"
fi
if [[ $(git --git-dir "$judge_git" rev-parse HEAD 2>/dev/null || true) != "$head" ]] ||
    ! git --git-dir "$judge_git" cat-file -e HEAD:tools/verify/fixtures 2>/dev/null; then
    # Preserve the real commit, tree paths, and committed verifier content.
    # The launcher reads this metadata for fixtures; it has no need of app blobs or history.
    {
        "${repo_git[@]}" rev-parse "$head" "$head^{tree}"
        "${repo_git[@]}" ls-tree -rt --full-tree "$head" |
            awk '$2 == "tree" || ($2 == "blob" && $4 ~ /^tools\/verify\//) {print $3}'
    } | tr -d '\r' | "${repo_git[@]}" pack-objects --stdout |
        git --git-dir "$judge_git" index-pack --stdin >/dev/null
    printf '%s\n' "$head" >"$judge_git/shallow"
    git --git-dir "$judge_git" update-ref --no-deref HEAD "$head"
    chmod -R a+rX "$judge_git"
fi

env_file="$state/compose.env"
if [[ -f "$env_file" ]]; then
    db_password=$(sed -n 's/^VERIFY_DB_PASSWORD=//p' "$env_file")
    [[ $db_password =~ ^[a-f0-9]{48}$ ]]
else
    db_password=$(openssl rand -hex 24)
fi
{
    printf "VERIFY_APP_DIR='%s'\n" "$app_dir"
    printf "VERIFY_JUDGE_GIT_DIR='%s'\n" "$judge_git"
    printf 'VERIFY_DB_PASSWORD=%s\n' "$db_password"
} >"$env_file.new"
mv -T "$env_file.new" "$env_file"
compose=(docker compose --project-name khitmee-verify --env-file "$env_file" -f "$bench_dir/compose.verify.yml")
"${compose[@]}" up -d --wait db redis-cache redis-queue

# Template dumps carry trigger DEFINERs bound to the container that created them.
# Restores run as the site user from other containers (setup's run container, a
# recreated bench), so the site user needs SET USER on this private server.
grant_set_user() {
    # Frappe creates one site-user account per client host it has seen, and a
    # connection uses the most specific matching account, so grant every one.
    local hosts host
    hosts=$("${compose[@]}" exec -T db mariadb -uroot -p"$db_password" -N \
        -e "SELECT host FROM mysql.user WHERE user = 'verify_e1'") || return 1
    [[ -n $hosts ]] || return 1
    for host in $hosts; do
        [[ $host =~ ^[0-9A-Za-z.%_:-]+$ ]] || return 1
        "${compose[@]}" exec -T db mariadb -uroot -p"$db_password" \
            -e "GRANT SET USER ON *.* TO 'verify_e1'@'$host'" || return 1
    done
}
grant_set_user || true  # absent on the very first setup; granted again below

"${compose[@]}" run --rm --no-deps -T bench bash -se -- "$site" "$app_digest" <<'BENCH'
site=$1
app_digest=$2
mkdir -p sites/.verify
# Shared with the live run so that setup and SQL restores cannot overlap.
exec 9>sites/.verify/lane.lock
flock 9

if [[ -f sites/.verify/template.sql.gz && -f sites/.verify/template-ready ]]; then
    # The template is tied to the app code it was migrated with. Same app: reuse.
    if [[ $(cat sites/.verify/template-ready) == "$app_digest" ]]; then
        exit 0
    fi
    # Different app code: start from the clean template, then migrate and re-seal.
    bench --site "$site" restore sites/.verify/template.sql.gz
fi
if [[ ! -f sites/.verify/deps-ready ]]; then
    env/bin/python -m pip install --disable-pip-version-check --target sites/.verify/deps \
        hypothesis==6.160.0 sortedcontainers==2.4.0
    touch sites/.verify/deps-ready
fi

env/bin/python - <<'PY'
import json
import os
from pathlib import Path

config = Path("sites/common_site_config.json")
settings = json.loads(config.read_text()) if config.exists() else {}
settings.update(
    db_host="db",
    db_port=3306,
    redis_cache="redis://redis-cache:6379",
    redis_queue="redis://redis-queue:6379",
    redis_socketio="redis://redis-queue:6379",
    bench_id="verify-e1",
    workers={"sale-posting": {"timeout": 120}},
    mariadb_root_login="root",
    mariadb_root_password=os.environ["VERIFY_DB_PASSWORD"],
)
temporary = config.with_suffix(".tmp")
temporary.write_text(json.dumps(settings, indent=2) + "\n")
temporary.chmod(0o600)
temporary.replace(config)

apps_file = Path("sites/apps.txt")
apps = apps_file.read_text().splitlines()
if "khitmee_ops" not in apps:
    apps_file.write_text("\n".join([*apps, "khitmee_ops"]) + "\n")
PY

if [[ ! -f "sites/$site/site_config.json" ]]; then
    bench new-site "$site" --db-name verify_e1 --db-root-username root \
        --db-root-password "$VERIFY_DB_PASSWORD" --mariadb-user-host-login-scope '%' \
        --admin-password "$(openssl rand -hex 24)"
fi
for app in erpnext khitmee_ops; do
    if ! bench --site "$site" list-apps --format text | grep -Eq "^$app[[:space:]]"; then
        bench --site "$site" install-app "$app"
    fi
done
bench --site "$site" migrate --skip-search-index
bench --site "$site" execute khitmee_ops.setup.indexes.setup_database_objects
bench_root=$PWD
(cd sites && "$bench_root/env/bin/python" "$bench_root/tools/verify/bench/seed.py" "$site" seed)
# Complete install and migration housekeeping before sealing a queue-free template.
bench worker --burst --queue default,long
bench --site "$site" backup --backup-path-db "$PWD/sites/.verify/template.sql.gz"
(cd sites && "$bench_root/env/bin/python" "$bench_root/tools/verify/bench/seed.py" "$site" fingerprint)
printf '%s' "$app_digest" > sites/.verify/template-ready
BENCH

grant_set_user  # the site user exists now; live resets restore from the bench container

"${compose[@]}" up -d --wait sale-posting
