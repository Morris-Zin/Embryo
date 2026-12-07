# PR 264: what the evidence establishes

**Merge verdict: hold.** Reviewed remote head `57b0b55de62438800ce00ce15182e9bf696d6420`
and subsequent local corrections. The published head, locally built test binary,
and retained baseline are distinct subjects. Passing tests against one does not
certify the others. Measurements here were made on `khitmee-perf`, not the live site.
The [machine-readable receipts](../verification/pr264-evidence.json) include individual
case classifications, file identities and paired timings, including failed probes.

## Observations

| Subject | Result | Boundary |
| --- | --- | --- |
| Previously installed edge, 29-case rollback run | 24 native matches, 3 matching fallbacks, 2 boundary checks | The two unpaged Invoice cases and Stock Balance were served by fallback. The historical all-native claim fails. |
| Intermediate candidate `3d2bd759...` | 6 native voucher cases and 13 native item-search cases in the mixed run. Separately, all 24 cases in the native-only voucher/search suite matched, including five page-limit coercions. | One report fell back for Set B; seven for a session miss. The session misses invalidate the mixed authenticated-data verdict under the new gate, even though the rows match. It ran with its scheduler disabled. |
| Final mixed gate, release binary `b70ea92b6910aa2b573907e05a8fb186c62549cc7dc6b38daee3b044efee0428` | **FAIL**: 24 native matches (6 vouchers, 18 item searches), 1 expected Set B fallback, 2 permission-boundary checks, and 7 session-miss failures | 34 cases, no mismatched report data and no watched state deltas. These are attribution failures, not seven financial discrepancies. Rust source manifest SHA-256 `0074e5617ff878e81252c815b949a65ad0a84adf2fae55372cb6ccd685a7503a`. |
| Same release, fresh session per report (control) | 8/8 matched: **1 native** Invoice page, 4 Set B fallbacks, 3 unsupported-route fallbacks | An independent login for each probe eliminated the session misses. In the repeated-session diagnostic, the Oracle still identified the actor after a miss; the active database session no longer contained its CSRF field. Do not bypass CSRF or substitute this control for a reused-session benchmark. |
| Voucher rollback | POS 10/50/200 lines, override, credit, direct transfer matched the compared response and transaction-local fields | The Python oracle uses the public voucher API with edge dispatch disabled. The Rust arm returns its pre-rollback snapshot, not a committed public HTTP response. Watched table counts, touched Bin values and series were unchanged. This does not prove commit, concurrent retries, cancel/return, or deferred ledger renaming. |
| Permissions | Guest and bad-CSRF boundary checks ran; goldens exercise Unicode catalog tokens | These do not establish restricted-user search, revocation, purchase or export access across roles on a deployed candidate. |
| Gross Profit CSV | See the versioned comparisons below | The file oracle is a retained **Python export**, not a newly executed stock report. Testing the renderer bypasses HTTP authorization, enqueue, download, cleanup and publication. |
| Warm item-search crossover | Exact item (1 result): Python 6.85 ms, Rust 3.56 ms. Group term (15 results): Python 6.37 ms, Rust 2.79 ms. | Service-to-service HTTP medians on the final binary, not cashier ingress latency. Same session, same ordered response, native attribution on every Rust call. A stock-parity job shared the database. |
| Fleet speed/RAM | Not requalified | Old-vs-old cache equality and a 30-second load run do not certify equivalent output or a sustained workload. Resource ceilings are not measured peak usage. |
| Offline checks | Windows `fast-check`: 9/9, 42.04 s. `cargo test --workspace --locked` via the local builder passed, including 30 profit integration cases. | The full-dataset Rust test is intentionally ignored by ordinary CI. Run the independent replay; unit tests do not certify live behavior. |

### Full-year counterexamples

The retained Python baseline is `A.csv` from `/tmp/khitmee-pr163-results.4WZkHKw6/`
on the WSL host; its companion `A.json` records 391.857865 seconds and SHA-256
`d332c8fe19ba07ada175b2d6a851ca864ead6a72581957153e22ad1236dd0a70`.
The window is 2025-11-27 through 2026-11-26 for Khit Me Distribution, Invoice grouping.

- The published result (`0e03c51c...`) matched header, count and totals at precision 3. It was missing 63,556 detail rows and had 63,556 extras under exact multiset comparison.
- Correcting Sales Invoice Item order gave identical cold/warm SHA-256 `cf1e6aa8...`, zero multiset differences across 1,346,849 detail rows, and the same total at precision 3. It was still **not exact**: 41,539 component records appeared in different positions and three fields of the final Total differed before rounding. The first differing record was 28. Rust used packed display index; the Python query has no explicit packed-item ordering. Treat the observed order as a fixture property, not a universal SQL guarantee.
- **Final v4 result: exact for both cold and warm.** The renderer also orders packed children by the observed key. Day segments store the ordered pairs of child selling/buying amounts, so summation across a day boundary follows the same sequence as Python. Both files are 211,340,076 bytes with SHA-256 `d332c8fe19ba07ada175b2d6a851ca864ead6a72581957153e22ad1236dd0a70`, including the header, 1,346,849 details and the Total. Combined replay generation took 524.42 s; it is not a warm HTTP latency measurement.
- `tools/replay_perf_export.py` checks the independent baseline digest before connecting to the fixture. Its exit gate requires **exact bytes for both arms**, not just the seasonal logical comparator.

### Search timing

`tools/pr264_read_pair.py` alternates Python/Rust then Rust/Python. For each term,
it drops two warm-up pairs and retains 32 pairs (16 per order). It stops on a
fallback, empty result, non-public field, wrong numeric type or unequal ordered
response. The baseline backend's Python search bridge was disabled. The exact-item
median paired speedup was 1.84x with Python first and 2.07x with Rust first;
for the group term it was 2.25x and 2.22x, respectively. This establishes a
local read benefit under both orders, not the PR's 3.4x-87x fleet-wide range.

## Reproduce

Commands use the repository root; the file replay requires the reviewed WSL
`khitmee-rust-builder:local` image, isolated perf database, retained baseline and
a **new**, private output path. The Rust session is read-only and segment files
are written only to that output directory.

```bash
python tools/khitmee_dev.py fast-check
bash tools/dev_fast_sync.sh rust-test --locked
python tools/rust_oracle_diff.py --sections voucher search gp sb permissions --mode rollback --json-out mixed.json
python tools/rust_oracle_diff.py --sections voucher search --mode rollback --require-rust-handled --json-out native.json
python tools/rust_oracle_diff.py --sections gp sb --report-session-mode fresh-per-case --json-out fresh-reports.json
python3 -B tools/replay_perf_export.py --baseline /tmp/khitmee-pr163-results.4WZkHKw6/A.csv --out "/tmp/pr264-exact-$(date +%s)"
python tools/perf_parity.py --require-db
```

Record the served binary's digest and use `--edge-url` for a non-default
candidate. Do not point the verifier at an arbitrary site. Historical receipts
are local under `perf-suite/tmp/pr264-20261207T054730Z/`: `strict-native.json`,
`observed-bindings.json`, `checkout-mixed.json`, `checkout-native.json`, `csv-full-year-vs-baseline.json`,
`csv-repaired-{cold,warm}.json` and `csv-repaired-order.json`. The first two replay
receipts are multiset comparisons; neither is proof of byte identity.
The final receipts are `exact-{cold,warm}.json`, `exact-replay.exit`,
`final-mixed.json`, `final-fresh-reports.json`, `final-binary.sha256`, and
`session-diagnostic.log`. HTTP origin and candidate are different processes.
The Oracle sidecar uses the installed perf app with the voucher bridge disabled;
its voucher/bridge files are not the patched checkout's files. No in-place
deployment or committed financial posting was used to make them match.

The search timing driver runs from a disposable client on the isolated perf
network, with `KHITMEE_DIFF_ADMIN_PWD` supplied privately and the same release
binary serving the candidate. Confirm the direct Python backend does not dispatch
searches to Rust, then run:

```bash
python tools/pr264_read_pair.py --edge-url http://pr264-CANDIDATE:8088 --output /evidence/search-crossover.json
```

## Standards

- ADR-0001 requires the ERPNext Oracle for request-dependent Set B valuation. The local grouped-report path no longer converts a nonempty replay set into a native match. Qualify both a genuine clean, native case and an expected fallback.
- An unresolved site timezone is not a certificate for a past day. Do not substitute database time for the site's date. Include midnight and DST boundaries before generalizing beyond the fixture.
- The six-service profile has no demonstrated consumer for queued sale posting. Its Python dispatch hook enqueues work; a successful enqueue is not a posted voucher. Seed due work on a disposable deployment and observe the durable outcome.
- Do not "fix" future-dated returns by folding every return linked to an in-range invoice. Both installed ERPNext `GrossProfitGenerator.get_returned_invoice_items` and the Python export filter on the **return's** posting date. Where the return falls inside a later export's window, both return day and original day must bypass cache. Restricted-adjustment export must remain with Python; native enqueue and download accept unrestricted authorization only.

## Spec

- Installed ERPNext gives GL/SLE rows temporary names and schedules final renaming hourly. The checked six-service profile disables the scheduler and the Rust tick has no equivalent rename job. Restore a real scheduler/worker path and demonstrate final names and hooks after commit; do not assign series names early.
- Installed ERPNext takes the receivable GL cost center from the invoice header. Rollback fixtures compare the persisted field; they do not cover arbitrary custom defaults.
- The checked path covers **direct** transfer; dispatch/transit and receive must remain fallback claims until each is independently exercised.

## Release criteria

Require fresh passing stock parity, a PR-tier disposable BenchWorld run, candidate-bound
build and migration receipts, and independent actors through the real ingress. For
speedups compare the same route, fixture, returned data, actor and cache state;
record failures and fallback counts as well as latency, cgroup peak, swap and restarts.
The radical profile is diagnostic under the existing frozen guest qualification rules.
Do not report a smoke workload as a qualified 2 GiB fleet. Cold seasonal restore
clears the existing perf volumes, and BenchWorld resets its verify database; neither
is a read-only validation step.

**Operational decision:** retain the Python scheduler and the general and dedicated
sale-posting workers for any deployment that must drain ERPNext jobs. The existing
`2gb-guest` configuration with `--with-khitmee-ops --with-sale-posting` supplies
those roles; it is not the six-service candidate. Do not deploy the six-service
replacement on the strength of these receipts.

**Required database gate:** the uncached `perf_parity.py --require-db --gp-1y
warehouse` run reached 24 passing GP cases through the two-month window, but had
not emitted a final verdict at handoff. `full-python-oracle.log` is the live log.
Do not count it as a pass, use the retained CSV as a substitute, or launch a
second copy over the same fixture while it runs.
