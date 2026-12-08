# Isolated ERPNext verification bench

For the PR 264 worker-backed pilot, run `bash tools/verify/bench/worker_pilot.sh`
from the repository root in KhitmeeERPNext WSL with `khitmee-verify-bench-1`
available. It copies the existing template into a **new private database**;
it does not reset that bench, restore over perf, or expose ports. Exit zero
requires all scenarios, including the cashier HTTP receipt, to pass. Use
`books` or `cashier` as the only argument for a focused diagnostic, not as a
substitute for the full drill. [Results and rollout limits](../../../docs/architecture/pr264-behavioral-verification.md#release-criteria).

Run these commands in Bash on Linux or WSL from the repository root, with Docker Compose v2, Git, OpenSSL, and `flock` available. Check host capacity first. The Compose memory limits total 2,176 MiB.

```bash
free -m
df -h /
bash tools/verify/bench/setup.sh
```

Compose uses the `khitmee-verify` project, private services and volumes, and no published ports. Its ERPNext/Frappe, MariaDB, and Redis image digests match the perf stack. The live perf deployment bind-mounts an exported Khitmee Ops source snapshot. Setup reads that snapshot from `/srv/khitmee-perf/apps/khitmee_ops`, checks its pinned digest, and creates a private copy. On another host, set `VERIFY_APP_SOURCE` to a copy of that exact snapshot before running setup. To judge the app code under review instead of the perf snapshot, run setup with `VERIFY_APP_FROM_CHECKOUT=1`: it installs this checkout's `apps/khitmee_ops`, keyed by its tree digest. The SQL template records the app digest it was migrated with; when the digest changes, setup restores the clean template, migrates the new code, re-seeds and takes a new backup.

Setup prepares `verify-e1.localhost` with MariaDB database `verify_e1`, initializes Khitmee Ops database objects, drains Frappe's installation and migration housekeeping jobs with a temporary burst worker, records the empty transaction and summary counts, and takes the SQL template backup outside the site's backup rotation. Subsequent runs reuse the template and database credentials. The checkout's `tools/` is mounted read-only. Setup also stages the checkout's current Git commit locally so the launcher can read the committed fixtures. The only long-running Frappe process is the `sale-posting` worker.

Run the PR tier under the lane lock. The JSON verdict is written inside the isolated bench volume. The timeout covers the launcher worker, which restores the full SQL template for each live example. The extended limit below allows for restores that take tens of seconds on WSL.

```bash
state=${VERIFY_STATE_DIR:-"$HOME/.local/state/khitmee-verify"}
compose=(docker compose --project-name khitmee-verify --env-file "$state/compose.env" \
  -f tools/verify/bench/compose.verify.yml)
"${compose[@]}" exec -T bench flock -n sites/.verify/lane.lock \
  env GIT_DIR=/verify-judge.git KHITMEE_VERIFY_BENCH_SITE=verify-e1.localhost \
  env/bin/python tools/verify run --pack verify.packs.erpnext --tier pr \
  --timeout-s 9000 --json sites/.verify/verdict.json
```

The ERPNext PR and nightly tiers require `erpnext.complete_query_differential.live`. A diagnostic about the missing `erpnext.bench` world means the launcher needs the bench's Python interpreter and `KHITMEE_VERIFY_BENCH_SITE`. Use `--tier edit` for offline verification.

The maintained parity CLI can connect to this site from inside the isolated service. Its verification cases target the separate perf dataset, including `Shop 1` and `Dist Hub 1`.

```bash
"${compose[@]}" exec -T bench flock -n sites/.verify/lane.lock \
  bash -c 'cd sites && exec /home/frappe/frappe-bench/env/bin/python \
    ../tools/perf_parity.py --inside-backend --site verify-e1.localhost --require-db'
```
