# Desktop Oracle Tapes

A tape is one web Desk scenario with its requests, responses, observations, and
screenshots. A corpus identifies the ERPNext and Frappe versions and the SHA-256
of the seeded site snapshot. Tape JSON, response bodies, and PNG crops are
addressed by their SHA-256 and verified when read. Repeated content is stored once.

## Record

Record against a disposable oracle on a seeded site. The recorder imports the
existing E2E inventory and driver, uses the crawler's DOM inspection, signs in once
through Bench, and reuses that session in a fresh Edge context per scenario.
Fixture setup and readback use the existing disposable Item implementation.

From the repository root in PowerShell:

```powershell
python -m pip install playwright Pillow scikit-image
python desktop-frontend/oracle/tapes/record.py --out C:/scratch/oracle-corpus --url http://127.0.0.1:18087 --credentials $env:TAPE_CREDENTIALS --erpnext-version $env:ERP_VERSION --frappe-version $env:FRAPPE_VERSION --site-data-hash $env:SITE_SNAPSHOT_SHA256
```

Use `--scenario NAME` more than once to record a subset. A recording failure is
listed in `manifest.json`. Replay counts a missing or stale selected tape as
blocked. Use a fresh output directory for each recording.

The recorder retains HTTP bodies and allowlisted response headers.
It omits authentication headers and redacts session values in bodies and
arguments. Long-lived Socket.IO requests may have no response before the
scenario ends. Third-party traffic is recorded for evidence and excluded from
the localhost matcher. Redirects replay on localhost. Treat a
corpus as site data: screenshots and application payloads still contain visible
records. Use an explicitly synthetic dataset for anything uploaded to GitHub.

## Replay

```powershell
python desktop-frontend/oracle/tapes/replay.py --corpus C:/scratch/oracle-corpus --out C:/scratch/oracle-results --native-exe $env:TAPE_NATIVE_EXE --workers 4
python desktop-frontend/oracle/tapes/replay.py --corpus C:/scratch/oracle-corpus --out C:/scratch/oracle-pr-results --native-exe $env:TAPE_NATIVE_EXE --workers 4 --base origin/feat/desktop-polish
```

Use `--renderer software` for a build that ships only Slint's software renderer.
Skia is the default. The native executable must expose Slint MCP and accept Desk
route launch arguments. The runner starts and stops only its own processes.
Each worker has a separate localhost replay endpoint and native MCP session.
No browser, live server, credentials file, or stack lease is used in replay.

`report.json` includes ordered per-step Frappe API request differences,
route/breadcrumb/title/feedback differences, SSIM where called for by a scenario,
and the full native HTTP log. The local login and session bootstrap use actual
recorded responses in a separately marked lane. Unmatched calls return HTTP 404
and appear in the report. The HTTP matcher never forwards writes. The existing
live differential still provides actual persistence readback. Replay checks the
write request and the UI response to the captured result.

For a single-step HTTP probe, use `replay_server.py --corpus DIR --scenario NAME
--step N`. It prints the local URL and logs requests on shutdown.

## CI and freshness

PRs run the impact-selected replay. Pushes to the desktop integration branch and
main select the whole matrix. The offline gate first uses the committed corpus in
`desktop-frontend/oracle/tapes/corpus/`; the scheduled freshness artifact is only a
fallback. Before replay, CI compares the corpus oracle tuple with repository variables
`KHITMEE_ORACLE_ERPNEXT_VERSION`, `KHITMEE_ORACLE_FRAPPE_VERSION`, and
`KHITMEE_ORACLE_SITE_SHA256`. A mismatch or missing variable fails with a
"re-record tapes" diagnostic rather than silently replaying stale evidence. Shared desktop code and unknown desktop paths
select everything. The replay workflow reuses the Windows build for a matching
revision when available and builds Cargo's dev profile on a cache miss.

On the default branch, a scheduled or manually dispatched freshness job uses
the self-hosted Windows runner labeled `khitmee-desktop-oracle`. Set
`KHITMEE_SYNTHETIC_TAPES=true` only after provisioning a site entirely from
synthetic data. Configure repository variables `KHITMEE_ORACLE_ERPNEXT_VERSION`,
`KHITMEE_ORACLE_FRAPPE_VERSION`, and `KHITMEE_ORACLE_SITE_SHA256`. Update the
snapshot digest when the site is refreshed. Set `KHITMEE_ORACLE_URL`,
`KHITMEE_ORACLE_CREDENTIALS`, and `KHITMEE_ORACLE_EXE` in the runner's
environment. Reserve that oracle for the freshness job.

The job records when versions, the seeded snapshot, or scenario definitions
change. It reports changed tape sections, republishes the complete synthetic
baseline for offline CI, and runs the existing live web/native differential
nightly. A missing baseline fails the offline job with a setup error.

```powershell
python -m unittest discover -s desktop-frontend/oracle/tapes -p "test_*.py"
```
