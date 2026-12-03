# Web frontend performance research

The 3× target across the existing cashier benchmark contract remains unmet. The frozen comparator checked 72 latency targets and four retained JavaScript heap-growth guards across 52 workflow and profile combinations. Three complete experiments used the same immutable app baseline, gate, browser runner and fixture. The exact merged release reached zero latency targets and passed all four heap guards. The one crossing in the no-grid experiment came from a 50-line quantity edit whose handler was unchanged. The first matched pair for that measurement slowed down.

| Tested app | App revision | 3× latency targets | Heap guards |
| --- | --- | ---: | ---: |
| Research stack with grid renderer | `04ee21849788` | 0 of 72 | 4 of 4 |
| Invoice removal and search scope without grid | `de31d00c754f` | 1 of 72 | 4 of 4 |
| Merged app after the report and invoice changes | `5a57299ef0a9` | 0 of 72 | 4 of 4 |

The fixture uses synthetic Sales Counter data. It exercises startup, item and customer searches, scans, keyboard navigation, 10-, 50-, and 200-line invoices, and sustained use. Desk, live authorization, financial posting, and the Stock Transfer UI have separate evidence. The four profiles are normal, 4× CDP CPU slowdown, 400 ms and 50 KiB/s link impairment, and combined. These profiles do not reproduce a particular terminal's display, GPU, memory bandwidth or thermal behavior. [Browser benchmark contract](../../../perf-suite/browser/BENCHMARKS.md)

## Verified changes on main

| Workflow | Measured result |
| --- | --- |
| Fast Gross Profit warm reload, 4× CPU and a fixed 10 ms link | Median **7.82 → 4.80 s** and p95 **10.84 → 7.07 s**. From response body completion to correct visible rows, median **5.97 → 3.68 s**. [PR #134](https://github.com/Morris-Zin/Embryo/pull/134) |
| Invoice row removal at 4× CPU | At 200 lines, handler p95 **27.6 → 7.9 ms**. In a separate visible trial of repeated first-row deletions starting at 200 lines, median **168.5 → 158.3 ms** and p95 **211.5 → 220.8 ms**, within the predeclared 16.7 ms guard. [PR #102](https://github.com/Morris-Zin/Embryo/pull/102) |

Across 36 live reads, the report used identical ordered ERPNext results and matched accessible state, screenshots and guest authorization controls. A separate browser replay verified keyboard behavior. Both application changes passed 42 fresh live parity cases with zero skipped cases or persisted writes, including both annual Warehouse comparisons and 365 days of ledger reconciliation. The report's rejected cache replay serialized dates as strings. Its release passed an uncached full run. [Report timing breakdown](receipts/gross-profit-live-timing-summary.json) · [Invoice financial gate](receipts/invoice-removal-full-gate-exit.json) · [Report financial gate](receipts/gross-profit-full-gate-exit.json)

The tooling on main provides repeatable, alternating comparisons, response phase timing and whole-Chromium CPU and proportional memory sampling. JavaScript heap retention and whole-process proportional memory are distinct measurements. The acceptance matrix ran without trace or process sampling. [PR #101](https://github.com/Morris-Zin/Embryo/pull/101) · [PR #105](https://github.com/Morris-Zin/Embryo/pull/105) · [PR #130](https://github.com/Morris-Zin/Embryo/pull/130) · [PR #140](https://github.com/Morris-Zin/Embryo/pull/140)

## Regressions and experiments held from release

- The exact merged matrix reported slower startup and invoice edits in some cells. Shorter matched runs at 4× CPU measured 50-line quantity editing at **52.45 → 52.30 ms** and row removal at **75.60 → 74.75 ms**. Across 384 separate trusted edits, every timed action made zero requests. Amounts, quantities, order and focus matched, and all four pooled median and p95 guards passed. Those scoped controls did not reproduce the large elapsed slowdowns and leave the full matrix observations in the record.
- Search cancellation reduced a constrained HTTP/1 queue case from **2,236 to 548 ms**. A separate live canary matched current stock and price after a scope change. The draft stays held because a 50-line quantity edit rose from **255 to 335 ms** at p95 in a separate checkout comparison. The allocation variant reduced lookup key construction from 17 to one for a 13-character scan. Cached scans slowed in all six native pairs. [PR #104](https://github.com/Morris-Zin/Embryo/pull/104)
- The grid renderer improved a 1,000-line invoice scan median from **411 to 225 ms**. In a separate sustained run it used **42% less browser CPU** and increased sampled peak proportional memory from **481 to 522 MiB**. Subsequent variants missed resource or tail guards. A separate native table-group experiment corrected deterministic seam drift and matched geometry, focus and accessibility. A focused screenshot still differed at 56 pixels while unchanged controls were identical, so the visual gate stopped the experiment before timing. [PR #142](https://github.com/Morris-Zin/Embryo/pull/142)
- Source mapping of 11 Desk profiles located most measured report and form work in DOM geometry, markup, virtual rows and framework controls. Removing all identified report data-processing time at zero cost would yield at most **1.02×** in Gross Profit and **1.07×** in Stock Balance on those samples. An isolated boot parse took **2.95 ms** on the main thread, **14.0 ms** through a warm worker and **73.25 ms** through a new worker. Large interactive sorts and editable multi-line recalculation need separate measurements before choosing a worker or WASM.
- A preloaded catalog rendered stale prices after a committed change and could return a result the current permission-aware ranking withheld. The isolated 400 ms to 10 ms simulated-link experiment on one live ERPNext site reduced distinct-code scan median from **527.7 to 124.9 ms** and p95 from **651.1 to 330.8 ms**. The physical path has yet to be measured.

## Limits under the existing measurement

The merged matrix's slow-link scan measured **467.95 → 473.90 ms** and needs **155.98 ms** for 3×. The simulated link adds **400 ms** to a decisive fresh request. In a separate live diagnostic with the same link impairment, the time from request start to fresh response body completion was at least **406 ms**. A fully local search index can compute results quickly, but it needs a correctness proof for prices, stock, rankings and permissions after committed changes. [Authoritative response phases](receipts/erpnext-response-phases.json)

The normal keyboard target in the merged matrix is **9.46 ms**. The same two-frame observation helper took at least **21.0 ms** in 32 immediate synchronous DOM controls. A separate Chromium compositor diagnostic measured **12.24 ms** at the median for actual keyboard actions, with **0.30 ms** median from renderer receipt to scheduling. The observer and compositor diagnostics use different endpoints. [Frame observation controls](receipts/keyboard-observer-control.json)

A physical pilot needs a representative low-end terminal and the complete isolated ERPNext authority nearby, including its ingress, Frappe workers, Redis and primary database. Compare a physical WAN control and a local path to the same logical writer. Verify fresh post-commit stock, price and policy changes with a restricted actor, and report tail latency and resource use. Direct presentation timing can run alongside the historical observer. These are separate qualification conditions and leave the frozen comparison intact.

## Reproduction

Replay the three recorded matrices from the repository root with Python 3 and Node.js. The replay verifies the gate, comparator and input checksums, then compares every stock comparator row and check against the recorded outputs. The projected inputs preserve all 104 observations per revision and the alternating run lineage while omitting machine-local paths and trace files.

```sh
python3 docs/benchmarks/web-frontend/replay.py
python3 docs/benchmarks/web-frontend/replay.py --matrix merged-release --details
```

[Frozen acceptance criteria](gate.json) · [Revisions, checksums and evidence manifest](matrix-manifest.json) · [Independent receipt checksums](receipts/SHA256SUMS)

Use immutable baseline `26f6ae36069607d047dd6b6e465dd6983a19d3a7`, released app `5a57299ef0a9b43728cbc5bbe04c205676038a9c`, and browser runner `233ae697b4f0c538d8b1e8c01cab52437a27708a`. The original runs used Chromium 156.0.8078.79 and Playwright 1.65.1, main process affinity to one logical core, and the same 1360 × 850 viewport and 10,000-item and 2,000-customer fixture. Alternate the two app arms and run without other benchmarks on the host.

Set `BASELINE_APP` and `RELEASE_APP` to `apps/khitmee_ops/khitmee_ops` in the two app worktrees, `FROZEN_CRITERIA` to the absolute path of the packaged `gate.json`, and `BENCH_CPU` to a reserved logical core. Run the following from the pinned browser runner checkout with its locked dependencies installed.

```sh
CHROME_PATH=/path/to/chromium taskset -c "$BENCH_CPU" nice -n 5 node perf-suite/browser/run_experiment.mjs \
  --baseline-app-root "$BASELINE_APP" --candidate-app-root "$RELEASE_APP" \
  --label web-release-reproduction --pairs 2 --gate "$FROZEN_CRITERIA" -- \
  --profiles normal,cpu,network,throttled \
  --scenarios page-load,search,scan,repeat-scan,inflight-scan,keyboard,customers,lines,memory,sustained \
  --search-terms KM-00001,Mekong,Beverage --line-counts 10,50,200 \
  --sustained-cycles 12 --fixture-items 10000 --fixture-customers 2000
```

The separately delivered full research archive `embryo-web-execution.zip` has SHA-256 `49d8ea1edbca5794116d99f05182fe5d706307a197e2065835e1d4c8d47c040a`. It includes raw timings, trace attribution, visual controls, independent gate receipts and the Autoloop experiment ledger.
