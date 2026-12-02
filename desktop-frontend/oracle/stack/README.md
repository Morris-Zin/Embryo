# Desktop ERPNext oracle

The desktop parity stack uses Compose project `khitmee-oracle` at
`http://127.0.0.1:18087` in WSL distro `KhitmeeERPNext`.

## Host capacity

On 2026-12-02, the Windows host reported 15.7 GiB usable RAM and 4.27 GiB
free. There was no `%UserProfile%\.wslconfig`. WSL reported 7,787 MiB
RAM, 4,954 MiB available and 2,048 MiB swap. Docker reported 16 logical
CPUs. The `khitmeeperf.slice` cgroup limits its member containers to
2 GiB and two CPUs, while the VM has its own separate memory limit. The
oracle can run outside that slice within the current VM capacity. No WSL
configuration change or shutdown is needed.

## Bootstrap and operate

Run from the repository root in PowerShell. Bootstrap uses WSL root to
create and set permissions on `/srv/khitmee-oracle`. The running
`khitmee-perf` project supplies the source site and image versions.

```powershell
wsl -d KhitmeeERPNext -u root -- bash desktop-frontend/oracle/stack/oracle.sh bootstrap
wsl -d KhitmeeERPNext -u root -- bash desktop-frontend/oracle/stack/oracle.sh compose ps
```

The override reuses `perf-suite/docker/compose.base.yaml` for the database,
Redis, frontend and application services. It serves loopback port 18087
using the base Nginx template and three four-thread Gunicorn workers.
The oracle has no container memory ceilings, CPU quota or guest admission
rules. Its MariaDB, sites and Redis queue volumes all start with
`khitmee-oracle-`, and its queue worker and scheduler run in the oracle
network.

Bootstrap pins the running source images and copies the live `khitmee_ops`
app into private WSL state for read-only mounting. A temporary helper
uses a read-only mount of the source sites volume and runs
`bench backup --with-files` against the live source database. The
database restores into `bench-loadtest.localhost` using
`bench new-site --source-sql`. It keeps the source database username
and host scope with a fresh password so MariaDB can restore its trigger
definers. The restore extracts the public and private file archives.
ERPNext login credentials and functional site settings come from the snapshot.
Bootstrap enables the oracle scheduler, mutes email delivery, and
cleans up the staged backup on exit. It adjusts the oracle database
buffer pool, commit flushing, redo log size and I/O capacity during
the import, then restores their original settings. Allow several minutes
for the dump and import. Treat the restored data and `/srv/khitmee-oracle`
as private local state.

Use `oracle.sh compose up -d` for subsequent starts and
`oracle.sh compose down` to stop the oracle while keeping its data.
Bootstrap refuses to overwrite a completed restore.

## Live verification

Run the Windows smoke check from the repository root. It reads the packaged
desktop credentials from the local env file and uses the fixed oracle port.

```powershell
python desktop-frontend/oracle/stack/verify.py
```

On 2026-12-02 the check passed login, `/app/home` and its Desk assets,
the Sales Invoice list and form, and General Ledger with matching invoice
entries. Frappe canonicalized the `/app` routes to `/desk`. Standard
PDF download returned a 36,452-byte PDF with PlutoPrint selected in Print
Settings. All 20 concurrent authenticated Desk requests returned HTTP 200
on their first attempt. The oracle reported ERPNext 16.60.0, Frappe 16.60.2
and `khitmee_ops` 0.1.0, one queue worker online, and zero backend OOM kills.

One post-verification `docker stats --no-stream` sample measured 1,033 MiB
and 59.24% aggregate CPU across the eight running services. In that sample,
the backend used 473 MiB and 23.12% CPU, and MariaDB used 379 MiB and
23.33% CPU. Docker reports 100% CPU per logical core. WSL had 3,735 MiB
RAM available.

## Benchmark limit restored

After the live oracle checks passed on 2026-12-02, the running benchmark
backend was restored from 384 MiB to 224 MiB for both Docker memory and
memory-plus-swap.

```powershell
wsl -d KhitmeeERPNext -- docker update --memory 224m --memory-swap 224m khitmee-perf-backend-1
```

Docker reported 234,881,024 bytes for both limits. The backend cgroup
reported `memory.max=234881024` and `memory.swap.max=0`. Container
`a746a3be5de0` kept its original start time
`2026-12-02T00:42:24.978932577Z`, stayed running, and its OOM-kill
counter remained at 67.

## Switch desktop tooling

In each local `khitmee.env` used for parity runs, set
`KHITMEE_ERP_URL=http://127.0.0.1:18087`. This includes the packaged
desktop and the crawler's copy at
`E:/Khitmee-ERPNext/desktop-frontend/dist/Khitmee-Desktop-win64/khitmee.env`.
Keep the ERPNext username and password from the source site. Start a fresh
browser context when switching ports because cookies are scoped to the
hostname.

Pass `--url http://127.0.0.1:18087` to E2E and use
`KHITMEE_VERIFY_DESK_URL=http://127.0.0.1:18087` for verifier runs that
set a separate Desk origin. Desktop probes with a `--base-url` option
can use the oracle immediately. For fixture setup, set
`ERPNEXT_BASE_URL=http://127.0.0.1:18087` after the Bench subprocess
location is switched as listed below. Codegen switches through its hard-coded
`origin`.

### Follow-up changes

Inventory command from the repository root in WSL.

```bash
grep -rn --exclude-dir=stack --exclude-dir=__pycache__ 18086 \
  desktop-frontend/e2e desktop-frontend/oracle tools/verify/packs/desktop desktop-frontend/tools
```

At the locations below, change `http://127.0.0.1:18086` to `http://127.0.0.1:18087`.
The file and line numbers refer to the branch point `73cd8542`.

| File | Lines |
| --- | --- |
| `desktop-frontend/e2e/README.md` | 7 |
| `desktop-frontend/e2e/run.py` | 212 |
| `desktop-frontend/oracle/codegen/bench.mjs` | 6 |
| `desktop-frontend/tools/benchmark_invoice_detail.mjs` | 11 |
| `desktop-frontend/tools/business_check.py` | 65 |
| `desktop-frontend/tools/cache_correctness_check.py` | 39 |
| `desktop-frontend/tools/capture_invoice_detail_visual.mjs` | 6 |
| `desktop-frontend/tools/capture_reference.mjs` | 19 |
| `desktop-frontend/tools/capture_web_devtools.sh` | 7 |
| `desktop-frontend/tools/cf.mjs` | 6, 12 |
| `desktop-frontend/tools/cm.mjs` | 7, 12 |
| `desktop-frontend/tools/cm2.mjs` | 6, 11 |
| `desktop-frontend/tools/colmeas.mjs` | 6, 11 |
| `desktop-frontend/tools/differential_journey.mjs` | 11 |
| `desktop-frontend/tools/dsm.mjs` | 6, 11 |
| `desktop-frontend/tools/dsmf.mjs` | 6, 11 |
| `desktop-frontend/tools/dsmf2.mjs` | 6, 11 |
| `desktop-frontend/tools/dsmf3.mjs` | 6, 11 |
| `desktop-frontend/tools/dsmf4.mjs` | 6, 11 |
| `desktop-frontend/tools/dsmf5.mjs` | 6, 11 |
| `desktop-frontend/tools/fvmeas.mjs` | 6, 11 |
| `desktop-frontend/tools/idempotency_check.py` | 8 |
| `desktop-frontend/tools/lsmeas.mjs` | 6, 11 |
| `desktop-frontend/tools/lvs.mjs` | 7, 11 |
| `desktop-frontend/tools/mdmeas.mjs` | 6, 11 |
| `desktop-frontend/tools/oracle/capture_pair.py` | 329 |
| `desktop-frontend/tools/oracle/capture_web_batch.mjs` | 57 |
| `desktop-frontend/tools/oracle/desk_session.mjs` | 43 |
| `desktop-frontend/tools/oracle/web_capture.mjs` | 11 |
| `desktop-frontend/tools/perf/measure.py` | 503 |
| `desktop-frontend/tools/pillmeas.mjs` | 6, 11 |
| `desktop-frontend/tools/pillmeas2.mjs` | 6, 11 |
| `desktop-frontend/tools/prove_frappe_generalization.py` | 1021 |
| `desktop-frontend/tools/r2o.mjs` | 6, 11, 14 |
| `desktop-frontend/tools/r2o2.mjs` | 6, 11 |
| `desktop-frontend/tools/railmeas.mjs` | 6, 11 |
| `desktop-frontend/tools/rndoracle.mjs` | 6, 11, 14 |
| `desktop-frontend/tools/sep.mjs` | 6, 11 |
| `desktop-frontend/tools/setup_invoice_detail_fixtures.py` | 10 |
| `desktop-frontend/tools/setup_item_search_edge_fixtures.py` | 9 |
| `desktop-frontend/tools/sjloracle.mjs` | 6, 11 |
| `desktop-frontend/tools/subjmeas.mjs` | 6, 11 |
| `desktop-frontend/tools/sweep_all_forms.py` | 84 |
| `desktop-frontend/tools/sweep_all_screens.py` | 123 |
| `desktop-frontend/tools/wf.mjs` | 6, 12 |
| `desktop-frontend/tools/wf2.mjs` | 6, 12 |
| `desktop-frontend/tools/wf3.mjs` | 6, 11 |
| `desktop-frontend/tools/wt.mjs` | 6, 12 |
| `desktop-frontend/tools/wttab.mjs` | 6, 11 |
| `tools/verify/packs/desktop/worlds.py` | 263 |

Update the `khitmee-perf` lease name to `khitmee-oracle` in
`desktop-frontend/e2e/README.md:7`,
`desktop-frontend/oracle/crawler/README.md:14,20` and
`desktop-frontend/oracle/codegen/README.md:14,20`. Update the perf bench heading
and lease error in `desktop-frontend/oracle/codegen/README.md:7,15` to say oracle.
At `desktop-frontend/tools/setup_invoice_detail_fixtures.py:148`, change the
Bench subprocess prefix from `["docker", "exec", "khitmee-perf-backend-1"]`
to `["wsl", "-d", "KhitmeeERPNext", "--", "docker", "exec", "khitmee-oracle-backend-1"]`
for Windows so fixture writes follow the HTTP endpoint.
