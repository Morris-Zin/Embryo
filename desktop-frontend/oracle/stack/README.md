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
