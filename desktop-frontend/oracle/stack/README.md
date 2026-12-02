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
