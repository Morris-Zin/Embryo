# Cashier browser benchmark evidence

Benchmark environment: isolated `khitmee-perf` stack at `http://127.0.0.1:18086`, ERPNext v16.60.0/Frappe v16 Docker `2gb` profile, `bench-loadtest.localhost`, smoke dataset (512 items, 512 barcodes, 60 customers, 5,000 invoices, 11,000 invoice lines). Browser: headless Chrome with Playwright; network/API bytes are CDP encoded bytes. Throttling is 4x CPU plus 400 ms/50 KiB network emulation.

Commands:

```bash
perf-suite/scripts/up.sh --profile 2gb --with-khitmee-ops
perf-suite/scripts/seed.sh --scale smoke
cd perf-suite/browser
pnpm install --frozen-lockfile --ignore-scripts
pnpm exec playwright test
node run_benchmarks.mjs --label <label> --profiles normal,throttled --scenarios page-load,search,scan,repeat-scan,inflight-scan,keyboard,lines,memory --line-counts 10,50,200 --repeat 1
python3 analyze_trace.py <trace.json.gz>
bash tools/khitmee-dev.sh browser-perf-check   # reusable regression gate; run from repo root
```

Baseline label: `baseline-before-frontend-opt-v4` (2026-11-27T05:32:36Z). First optimized label: `after-final-frontend-opt-v2` (2026-11-27T05:43:50Z). Scan-path iteration labels: `before-inflight-dedupe-v1` (2026-11-27T06:16:44Z) and `after-scan-dedupe-final-v1` (2026-11-27T06:19:05Z). Raw traces, heap snapshots, and `benchmark.json` files are generated under ignored `perf-suite/results/browser/` directories.

## Measured results

| Scenario/profile | Before | First optimization | Change |
|---|---:|---:|---:|
| Search render, normal | 231.9 ms | 160.8 ms | -30.7% |
| Search render, 4x CPU + slow network | 664.6 ms | 572.4 ms | -13.9% |
| First barcode scan, normal | 60.6 ms | 52.3 ms | -13.7% |
| First barcode scan, throttled | 453.3 ms | 470.8 ms | +3.9% (network-bound noise) |
| Repeat barcode scan, normal | not cached | 37.0 ms, 1 API request for 4 scans | new cache path |
| Repeat barcode scan, throttled | not cached | 28.4 ms, 1 API request for 4 scans | avoids three 400+ ms round trips |
| 200-line DOM mutation records | 23,307 | 1,408 | -94.0% |
| 200-line layout duration | 2,040 ms | 532 ms | -73.9% |
| 200-line quantity increment | 103.8 ms | 71.8 ms | -30.8% |
| 50-line DOM mutation records | 2,082 | 358 | -82.8% |
| 10-line DOM mutation records | 218 | 78 | -64.2% |
| Memory scan/clear DOM mutation records | 1,258 | 454 | -63.9% |
| Memory heap growth after forced GC | 76,940 B | 80,928 B | +5.2% (flat; no invoice-row retention) |
| Heap snapshot class diff, scan/clear | +194 KiB | +91.2 KiB | -53.0% |

Trace evidence before optimization showed 1,129,064 `Document::UpdateStyleAndLayout` events and 2,002 layout passes during the 200-line scan trace. After incremental rendering, mutation count fell by 94%.

## Second iteration: scan-path rendering and duplicate requests

Profiling the first optimized implementation showed that Enter scans still rendered autocomplete rows and immediately discarded them, and that pressing Enter while the debounced autocomplete request was in flight duplicated that same request under slow-network conditions. The second iteration makes scan Enter resolution silent (no transient autocomplete render) and joins identical in-flight searches instead of issuing another request.

| Scenario/profile | First optimization | Current | Additional change |
|---|---:|---:|---:|
| Barcode scan mutation records, normal | 26 | 14 | -46.2% |
| Barcode scan layout duration, normal | 19.9 ms | 8.0 ms | -60.1% |
| Repeat-scan mutation records, normal | 29 | 13 | -55.2% |
| 10-line DOM mutation records | 78 | 34 | -56.4% |
| 200-line DOM mutation records | 1,408 | 608 | -56.8% (-97.4% vs original baseline) |
| 200-line layout duration | 532 ms | 425 ms | -20.1% (-79.2% vs original baseline) |
| 200-line script duration | 151.9 ms | 124.6 ms | -18.0% |
| Enter during in-flight search, throttled | 2 API requests / 1,524 encoded B | 1 API request / 762 encoded B | -50.0% requests and bytes |
| Enter during in-flight search duration, throttled | ~1.95 s | ~1.35 s | about -31% |

The current first-scan network path is already thin: exact-scan responses are compressed, permission-filtered, and only contain public counter fields. Remaining first-time distinct-scan latency is dominated by the network round trip itself (about 410-470 ms in the 400 ms latency profile) rather than response size or autocomplete rendering. A further step would require a coordinated freshness design for local price/stock snapshots; that should not be improvised in the browser because financial correctness and permission filtering matter more than latency.

Regression evidence: `bash tools/khitmee-dev.sh browser-perf-check` passed 10/10 Playwright assertions, and `bash tools/khitmee-dev.sh fast-check` passed Python, JavaScript, Bash, Compose, and knip gates.

## Browser research workflow

The browser lab runs the Sales Counter and Stock Transfer templates and assets from a checkout. The loopback fixture serves deterministic item and customer data and rejects voucher writes. Use it to isolate browser work and run the same client against large catalogues even when the live ERPNext bench is unavailable. Use an isolated seeded ERPNext site to measure real API, permission, stock, pricing, and database behavior.

```bash
cd perf-suite/browser
pnpm install --frozen-lockfile --ignore-scripts

# Set CHROME_PATH to the executable when Chrome is installed outside PATH.
node run_benchmarks.mjs --fixture --fixture-items 10000 --fixture-customers 2000 \
  --label catalog-baseline --profiles normal,cpu,network,throttled \
  --scenarios page-load,search,scan,repeat-scan,inflight-scan,keyboard,customers \
  --search-terms KM-09999,Mekong,Beverage --repeat 3 --trace off

node run_benchmarks.mjs --fixture --label long-invoice --profiles normal,cpu \
  --scenarios lines,sustained --line-counts 50,200 --sustained-cycles 20 --trace off

BENCH_FIXTURE=1 pnpm exec playwright test
```

The first navigation in a fresh browser context measures cold startup. The next navigation measures warm startup from that context. Readiness is the timestamp when the counter displays Ready after loading its context. Search, scan, and edit timing starts from the dispatched input event and ends at a second animation frame after the expected DOM update. This includes frame scheduling and gives a consistent approximation of visible response. The 4× CPU and 400 ms/50 KiB/s link profiles also run independently so a slow response can be attributed to the browser or the connection. CDP CPU throttling approximates a slower CPU on the measured host. It cannot reproduce the memory bandwidth, GPU, or thermal behavior of a specific device.

The sustained scenario reports scan latencies and the before-clear and after-clear JS heap samples per cycle. There is no forced collection between cycles. The final forced collection measures retained heap relative to the start. The largest sampled heap is a lower bound on peak JS heap. Run `--trace standard` separately to inspect JavaScript, layout, renderer tasks, and V8 collection events with `analyze_trace.py`. Use untraced runs for acceptance comparisons. Browser runs should be serialized on the same quiet host. Use sufficient repetitions to make changes distinguishable from run-to-run variation.

For a separate Linux resource diagnostic, pass `--process-resources` with the sustained scenario. The same flag can follow the separator in `run_experiment.mjs`. It uses Python 3 and the existing process accounting helper to measure CPU across Chromium's process tree. Proportional set size apportions shared mappings among the processes that use them. Samples include the start, each full and cleared invoice, and the post-GC state. The largest sample is a lower bound on peak proportional memory. The CPU window ends before the final forced collection. These captures add work between actions, so measure latency acceptance in separate runs without process captures.

For live runs, use the same workload without `--fixture`, with `BENCH_URL`, the isolated bench credentials, and `--dataset-id` identifying the exact seeded data. Set `--catalog-items` when using a live catalogue larger than the 512-item smoke seed. Use the same browser version, profiles, seed, workload, and trace mode on both sides.

### Search and scan response phases

Run the diagnostic on the same serial host with the same Chromium executable, dataset, and app inputs for each arm. The fixture keeps server data fixed. The live mode reads from an isolated loopback ERPNext site and verifies the SHA-256 of the core script served to each context.

```bash
node run_response_phases.mjs --fixture-app-root "$BASE_APP" \
  --samples 16 --output /path/to/baseline-phases.json

BENCH_ENV_FILE=/path/to/private/bench.env node run_response_phases.mjs --live \
  --dataset-id "$SEED_ID" --live-core-sha256 "$CORE_SHA256" \
  --samples 16 --output /path/to/live-phases.json
```

Each run measures Sales and Transfer search and first-time scans at 4× CPU throttling with and without the 400 ms / 50 KiB/s link profile. The existing interaction metric remains in `productMs`. The probe separately records the time from the trusted input to fetch initiation, the fetch queue, the server and transfer up to the response headers, receipt of the body, and the time from response completion to the expected DOM update. The two frame callbacks bracket a rendering opportunity. A frame callback does not establish when pixels reached the display.

A lookup can start while a scanner's text is present but before Enter, especially when the runner stalls. The probe marks that case with `requestAlreadyStarted` and retains the signed input-to-fetch duration. Keep those samples distinct when attributing first-scan latency. The output also counts other browser resource timing entries for item lookups, such as prefix searches during typing. These entries can include canceled requests. Run both profile orders, using `--slow-first` on alternate repetitions, to expose order effects.

Each action must produce one matching same-origin lookup, use the selected warehouse, customer, and price list scope, and display the corresponding order and values when the DOM is observed. The output includes request, response, and display fingerprints to check before comparing the same workflow across runs. The standard timing and the phase probe use different frame callbacks, so their endpoints can differ.

Use these phases to locate work, then measure candidate acceptance with the uninstrumented benchmark, repeat enough pairs to characterize variation, and run behavioral and visual parity separately.

### Candidate checks

Freeze the workload and acceptance tolerances before implementing a candidate. Give the runner the `apps/khitmee_ops/khitmee_ops` package in each worktree. It alternates baseline-first and candidate-first pairs, checks that the assets stay fixed during the runs, and retains each raw artifact under `perf-suite/results/browser/`.

```bash
node run_experiment.mjs --baseline-app-root "$BASE_APP" --candidate-app-root "$CANDIDATE_APP" \
  --pairs 4 --label invoice-edit --gate /path/to/criteria.json -- \
  --profiles normal,cpu --scenarios lines --line-counts 200
```

The example criteria below require a median improvement in early-row removal and allow a small scan-latency budget. Set tolerances from baseline variation and the expected user impact. A percentile across runs uses one value per run. `interactionP95Ms` is the run's within-workload scan or search p95.

```json
{
  "minimumSamples": 4,
  "checks": [
    {"scenario": "cpu4x:lines-200", "metric": "removeFirstMs", "maxRelativeChangePct": -10},
    {"scenario": "cpu4x:lines-200", "metric": "interactionP95Ms", "maxAbsoluteChange": 5}
  ]
}
```

The comparator returns 0 for a passing comparison, 1 for a failed performance criterion, and 2 for missing, incomplete, or incompatible evidence. Browser assertions and ERPNext oracle parity are separate gates. Run the Playwright suite against the candidate and run `python tools/perf_parity.py --require-db` against the seeded live environment before merging a financial-path improvement. The browser invoice replay intercepts posting and checks exact quantities, row order, amounts, and displayed terms against a reference computed in integer cents.

### Verification kernel and Autoloop evidence

Run the same fixture test on both sides with `BENCH_FIXTURE=1`, `BENCH_FIXTURE_APP_ROOT` set to the tested app package and `WEB_INVOICE_EVIDENCE` set to a fresh output path. Use `pnpm exec playwright test -g 'large invoice edits'`. The test writes a receipt only after its independent assertions pass.

From the repository root, bind the receipts to the tested candidate tree and current base judge. The browser candidate pack adds a differential invoice law to the existing PR-tier checks.

```bash
receipt_sha=$(cat "$BASE_RECEIPT" "$CANDIDATE_RECEIPT" | sha256sum | cut -d' ' -f1)
PYTHONPATH="$PWD/perf-suite/browser" \
WEB_BASE_EVIDENCE="$BASE_RECEIPT" WEB_CANDIDATE_EVIDENCE="$CANDIDATE_RECEIPT" \
  python -B tools/verify run --tier pr \
  --pack verify.packs.toyledger --pack verify.packs.kernelself \
  --candidate-pack browser_parity --candidate-label web-invoice \
  --manifest-digest "$(python -B tools/verify manifest --rev "$BASE_REV")" \
  --integration-tree "$(git rev-parse "$CANDIDATE_REV^{tree}")" \
  --obligation "invoice-browser-replay:$receipt_sha" --json "$VERDICT"
```

Keep the comparison, receipts, and kernel verdict together. An existing Autoloop shard can invoke the same comparator with frozen criteria. For local experiments, use Autoloop's `record-attempt` command with an external log and an evidence digest to record the accepted or rejected disposition.
