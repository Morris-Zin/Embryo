# Committed ERPNext differential runs

Use a disposable Linux Docker host with cgroup v2, Compose v2 with `!override`, Python 3.12, Node, pnpm and the standard Embryo perf prerequisites. Start with an empty perf project. These programs create employees and commit transactions. The fault runner kills containers and the timing diagnostic recreates the guest database container. Keep the Docker volumes, local employee key and dumps private.

## One-time fixture

From the repository root on a clean host with access to the perf paths under /srv, build the release binaries and prepare stock ERPNext first.

```bash
bash tools/dev_fast_sync.sh rust --profile release --no-restart
bash perf-suite/scripts/up.sh --profile 4gb
bash perf-suite/scripts/seed.sh --scale month
bash perf-suite/reliability/fork.sh
bash perf-suite/scripts/up.sh --profile 4gb --with-khitmee-ops
bash perf-suite/reliability/prepare.sh
cd perf-suite/reliability
pnpm install --frozen-lockfile
python lanes.py --freeze 1 2 3 4
```

The fork checks for stock apps, provisions 50 synthetic users and copies the stopped site and database. Keep the key in ~/.local/state/embryo-reliability with the private backups. Freeze stops the candidate stack and creates a separate template. For more pairs, run `python lanes.py 5 6` with unused numbers and enough Docker networks, disk and RAM. Existing volumes cause a refusal. Use a clean host to repeat from scratch.

Each numbered pair uses two distinct databases. Wait for both loopback frontends to answer /api/method/ping and check the installed apps on bench-loadtest.localhost. Candidate port is 18100 + 3 × lane, control port is one higher. Both use six Gunicorn workers with two threads. The candidate increases its SQL pool to ten and runs outside the guest slice. The stock database keeps its 4gb profile settings.

## Histories and evidence

Run from this directory. Use a new output directory and new business keys on every run. A nonzero exit can indicate a recorded discrepancy. Inspect summaries and tracebacks and continue independent checks even after a failed comparison. Preserve each pair before replaying failures or starting maintenance.

```bash
export RELIABILITY_LANE=2
out="$HOME/verification"
python paired.py "$out/paired2" 249 6000 --batch 500
python review.py "$out/review2" "$out/paired2"
python intents.py "$out/proof2" "$out/paired2"
python fifo.py "$out/valued2" "$out/paired2"
python preserve.py baseline
python summarize.py "$out/report.json" --review "$out/review2" "$out/paired2"
RELIABILITY_LANE=3 python paired.py "$out/wide3" 1610 1000 --wide --batch 100
```

The Tear generator regenerates each token and checks its draw. In wide mode a seeded Python sample supplies the final baskets. Replay with the same template, lane, seed, width, count and checkpoint size. The offset through each branch catalog resets per batch. Each branch serializes its own submissions while other branches run concurrently. The trace records worker, timestamps, action, outcome, routing and native payload. Random row keys and thread scheduling vary on replay.

The paired runner compares submitted documents and postings at every checkpoint. The review reads back committed state, marks subsequent uses of a warehouse/item after a missing response and checks invoice series ordering. Treat only unaffected histories as equal-input field comparisons. The intent verifier checks candidate USD cash and credit sales before later settlements. FIFO replays each side in posting and creation order from the last opening layer queue and book value. Provide all related event directories in a dedicated sales-only lane. Use `--candidate-only` for standalone load. This model consumes positive layers at their stored prices and rounds the remaining book value on each sale.

Use fresh pairs for unrelated scenarios. Within one pair, run writers sequentially unless a scenario coordinates them internally. `python reset_lane.py LANE` performs that reset in place: it verifies the disposable project names, removes only lane-scoped volumes, recopies the frozen oracle/candidate templates and restarts both sides. Never point it at `khitmee-erpnext` or `khitmee-perf`.

Additional campaign programs:

| Command after python | Scope |
| --- | --- |
| coverage.py --json-out OUT/coverage.json --markdown-out OUT/coverage.md | Validate and render the machine-readable supported/unsupported workflow matrix |
| extended.py OUT KEY --offset 400 | Partial payments, sales tax plus discount, partial return, stock reconciliation, purchase-order partial receipts and customer-search pagination |
| stateful_campaign.py OUT LANE SEED... | Generate Hypothesis shop-day sequences, project them onto the seeded executable fixture (whole-number Nos only), replay each deterministic artifact on a freshly reset pair and compare documents, ledgers, Bins and invariants |
| stateful_minimize.py OUT ARTIFACT LANE | Remove independent operations while preserving a live failure fingerprint; write the minimized replay artifact and rounds |
| concurrency_matrix.py OUT SEED COUNT --levels 1 5 10 20 30 --single --reports | Reset per level, exercise exact concurrent-session levels and aggregate exactly-once, invariant, report-completion, latency and resource evidence ; the 30-session level reuses six of the 24 provisioned cashier identities as simultaneous sessions |
| mutation_proof.py OUT LANE SEED | Start one lane with an isolated file-level candidate mutation, require the comparator to detect quantity/SLE/GL evidence, then restore the unmutated lane |
| campaign_runner.py OUT SEED [--parallel 3] | Run the independent lanes and write machine-readable per-step exits |
| campaign_report.py OUT | Aggregate runner status, severity-ranked findings and coverage gaps into JSON and Markdown |

| Command after python | Scope |
| --- | --- |
| journeys.py OUT KEY 10 | Credit, payment, reversal, reissue, return, transfer, receipt, cancellation, amendment, payable and backdating |
| receiving.py OUT KEY | Transit, partial receipts, repeated submit, supplier permissions and revised basket |
| races.py OUT KEY | Last unit, duplicate clicks, stale edit and legal mixed sequences |
| overlap.py OUT KEY --offset 220 | Receipt versus transfer, time offsets and Bin reconciliation |
| late_receipt.py OUT KEY KM-00185 | Transfer followed by receipt dated 30 seconds earlier |
| reports.py OUT KEY | Synchronous reports, inspection and CSV comparisons during writes |
| freshness.py OUT KEY KM-00186 | Search and export snapshots spanning 12 sales |
| scans.py OUT | Barcode matches outside the hot item range |
| large.py OUT KEY 1000 | Large invoice read-back |
| faults.py OUT KEY | Rollback canaries, interruption, restart and retry on an expendable numbered pair |
| load.py OUT 923 1000 0 0 --users 24 | Two unpaced waves on a numbered pair |
| retry.py OUT FAILED_DIR | Repeat each HTTP 500 candidate sale twice after preserving the original run |

Use the browser fixture and live Playwright gates in the sibling browser suite. For the Desk prepared-report check, open lane 1 as manager2, generate Stock Balance for all warehouses over the last 30 days including zero stock, refresh the job and export Shop 1. Check the job and completed CSV on both systems. This tests the shipped service topology. The radical profile lacks a prepared-report worker (#506), so a job that stays queued fails this check. Synchronous calls explicitly bypass prepared reports.

## Constrained guest

Start the guest from the repository root after freezing the candidate. Run the guest scripts with host permissions to configure cgroups.

```bash
bash perf-suite/scripts/up.sh --profile 2gb-radical --with-khitmee-ops --skip-asset-precompress
```

Track the startup assertion in #499. If startup reports a service count failure, inspect all seven services and the guest limits. The driver checks their cgroup membership, CPU quota, memory and swap before generating load. Confirm the effective CPU set and keep drivers and controls outside the slice.

```bash
unset RELIABILITY_LANE
cd perf-suite/reliability
out="$HOME/verification"
python load.py "$out/envelope" 1414 100 100 100 100 100 100 125 125 125 125 125 250 500 1000 2000
python load.py "$out/soak" 1451 100 100 100 100 100 100 100 100 100 100 100 100 100 100 100 100 --reports
python series.py "$out/series" 1504
python summarize.py "$out/performance.json" --loads "$out/envelope" "$out/soak" "$out/series/load"
```

Each 100-sale block contains 60 ten-line, 36 fifty-line and four 200-line baskets. The observer alternates synchronous report requests with 20 seconds of think time. Latencies use nearest ranks and separate statuses. Queue and memory samples are periodic. Inspect OOM counters as well as sampled utilization. The series diagnostic requires all 300 locking reads paired with commits and restores the normal database command on exit. Its read-start through commit-end interval includes lock wait and bounds lock residence from above.

The aggregator validates source counts and produces JSON. Retain the original runner exit codes, checkpoint errors, manager failures and independent verifier summaries for the release decision.
