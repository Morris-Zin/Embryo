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
Skia is the default. The executable must expose Slint MCP. Each launch seeds the recorded
viewport in an isolated state directory. The runner starts and stops its own processes.
Each worker has a separate localhost replay endpoint and native MCP session.
No browser, live server, credentials file, or stack lease is used in replay.

`report.json` includes ordered per-step application writes, read counts, the
shared E2E assertions, SSIM for visual scenarios, and the native HTTP log.
Route, breadcrumb, title and feedback snapshots provide diagnostics alongside
the explicit scenario assertions. Independent reads can occur in any order.
Web Desk's user-settings and route-history housekeeping are excluded from the
application write comparison.

Use `--repeat N` to replay the same selection N times with fresh child processes
and state for each run. `--workers` caps parallel scenarios within each replay.
For N greater than one, each `run-NN/report.json` retains its original verdicts,
and `repeat-summary.json` lists every scenario below 100% pass. Any FAIL or
BLOCKED result makes repeat mode exit nonzero. The scheduled
**Desktop Oracle Tapes** workflow runs the entire committed corpus five times
nightly on the default branch. It can also be run manually on a chosen branch.

Use a disposable copy of the corpus to record native-only reads from a live
oracle. Supply an absolute credentials file path.

```powershell
python desktop-frontend/oracle/tapes/replay.py --corpus C:/scratch/oracle-corpus --out C:/scratch/oracle-fill --native-exe $env:TAPE_NATIVE_EXE --renderer software --record-on-miss $env:TAPE_CREDENTIALS --oracle-url http://127.0.0.1:18087
```

The recorder forwards allowlisted reads using its own oracle session and
persists their redacted responses in each tape's `native_extra` section. Each
missing key is recorded once. Web responses and matched web writes remain the
parity reference. Replay projects saved Item documents and added or deleted
comments into the native read shapes after the corresponding web write matches.
Live differential E2E still checks database persistence. Offline misses return
HTTP 404. Native-only read counts and misses are diagnostic metrics.

For a single-step HTTP probe, use `replay_server.py --corpus DIR --scenario NAME
--step N`. It prints the local URL and logs requests on shutdown.

## CI and freshness

PRs use the exact base revision's selector and replay harness. The harness reads
candidate scenario JSON and drives the candidate executable. The workflow freezes
the selection and baseline before the candidate build or replay. A separate job
checks the candidate report with the same base revision's ratchet. Candidate
tooling changes run their tests on a separate runner and take effect for replay
after landing on the base branch.

The selector freezes impacted IDs from the base inventory and includes new
candidate IDs. Every selected ID needs one result. A rename counts as a removal
and an addition. Desktop changes with no selected IDs fail the gate. A no-impact
plan still validates the base revision, oracle, and corpus digest. To retire a scenario, first land an
owner-reviewed `desktop-frontend/oracle/tapes/tape-removals.json` entry keyed
by scenario ID with a `reason` and `scenario_hash` (the canonical scenario
SHA-256 in its tape). A later PR can remove that definition and the ratchet
prints the approved reason. The deletion PR cannot approve its own removal.

Pushes to the desktop integration branch and main select the whole matrix and
publish a revision-keyed baseline artifact.
The PR gate fails when a base PASS becomes FAIL or BLOCKED, or when a scenario
adds an unmatched write occurrence. It prints improvements.

To quarantine a confirmed flake, first land a CODEOWNER-reviewed entry in
`desktop-frontend/oracle/tapes/tape-quarantine.json` keyed by scenario ID.
Each entry has an `owner` accountable for the fix, a `reason` with the failure
evidence, and an `expires` date in YYYY-MM-DD format. The rule expires at the
start of that date in UTC. The ratchet reads the record from the exact base
revision, so a PR cannot approve its own quarantine. It still replays the
scenario and prints both statuses, the owner, the reason, and the expiry.
Active records waive the status change between PASS and FAIL. Missing evidence,
PASS to BLOCKED regressions, and new unmatched writes are still gated.
The nightly job counts quarantined results in its stability report.

If the exact base artifact is unavailable, the job replays the base executable using its own
scenario definitions with the base harness and corpus. The offline gate
exports `desktop-frontend/oracle/tapes/corpus/` from the exact PR base SHA
or pushed SHA. The owner reviews the synthetic site provenance and commits
the corpus and `manifest.sha256` to main before the first desktop integration
PR. The bootstrap PR verifies the complete scenario inventory and hashes all
referenced content. Baseline reuse requires the base SHA, oracle tuple, corpus
digest, and result format to agree.
Repository variables `KHITMEE_ORACLE_ERPNEXT_VERSION`,
`KHITMEE_ORACLE_FRAPPE_VERSION`, and `KHITMEE_ORACLE_SITE_SHA256` are optional
overrides. A mismatch, corrupt manifest, or invalid manifest digest fails with a
"re-record tapes" diagnostic rather than silently replaying stale evidence;
missing variables do not fail the offline gate. Shared desktop code and unknown
desktop paths select everything. The replay workflow reuses the Windows build
for a matching revision when available and builds Cargo's dev profile on a cache miss.

On the default branch, a scheduled or manually dispatched freshness job uses
the self-hosted Windows runner labeled `khitmee-desktop-oracle`. Set
`KHITMEE_SYNTHETIC_TAPES=true` only after provisioning a site entirely from
synthetic data. Configure repository variables `KHITMEE_ORACLE_ERPNEXT_VERSION`,
`KHITMEE_ORACLE_FRAPPE_VERSION`, and `KHITMEE_ORACLE_SITE_SHA256`. Update the
snapshot digest when the site is refreshed. Set `KHITMEE_ORACLE_URL`,
`KHITMEE_ORACLE_CREDENTIALS`, and `KHITMEE_ORACLE_EXE` in the runner's
environment. Reserve that oracle for the freshness job.

The job records when versions, the seeded snapshot, or scenario definitions
change or a tape lacks the native read section. Account Tree recording waits for
a visible tree node and tracks unfinished account balances and session wizard
requests as background traffic. The job reports changed tape sections,
publishes the synthetic corpus for owner review, and runs the live web/native
differential nightly. To adopt a refreshed recording for PR replay, review
its synthetic data and commit the corpus with the SHA-256 of its canonical
manifest JSON in `manifest.sha256`. A missing base corpus fails with a setup
error.

```powershell
python -m unittest discover -s desktop-frontend/oracle/tapes -p "test_*.py"
```
