# Experiment 0010 — desktop performance baseline and measurement harness

Date: 2026-12-02
Branch: `perf/desktop`

## Question

Can we measure the native desktop app's private memory, working set, idle CPU, thread count, and
time to first visible window repeatably enough to enforce the desktop performance budget in
`docs/specs/desktop-app-layer-v1.md` §3?

## Harness

`desktop-frontend/tools/perf/measure.py` is a stdlib-only Windows measurement harness for the
native executable. It:

- launches `target/release/khitmee-desktop.exe` with the untracked `khitmee.env` values loaded into
  the child process environment (values are never written to output);
- overrides `KHITMEE_INITIAL_SCREEN` and optionally `SLINT_BACKEND`;
- sums private bytes, working set, CPU time, and thread count over the launched process tree using
  Win32 `ctypes` (`GetProcessMemoryInfo`, `GetProcessTimes`, Toolhelp process/thread snapshots);
- detects the first visible titled window for the launched process tree;
- records a JSON time series plus a post-startup idle summary. By default it excludes a 10 second
  settle period after first paint from the idle CPU and memory-growth summary;
- optionally includes a `--web` mode for Chromium/Edge through Playwright when `playwright` and
  `psutil` are installed; neither is required for native measurements.

Example:

```bash
python desktop-frontend/tools/perf/measure.py \
  --screen home --idle-seconds 60 --settle-seconds 10 \
  --sample-interval 1 --include-samples \
  --output C:/path/to/khitmee-perf-home.json
```

## Baseline result (this harness, before optimization)

Machine: same Windows worktree host, release build at `perf/desktop` baseline `28942e1d`.
Screen: Home (`KHITMEE_INITIAL_SCREEN=9`), backend: default (Slint winit default; Skia is compiled
in and is first in Slint 1.19.1's renderer fallback chain).

| Metric | Harness baseline | Budget |
| --- | ---: | ---: |
| Time to first visible window | 1096 ms | ≤ 400 ms cold start → shell |
| Private bytes after 60 s idle | 177.4 MiB | ≤ 90 MiB |
| Working set after 60 s idle | 200.7 MiB | — |
| Idle CPU average, post-settle 60 s | 0.181 % of one core | ≤ 0.2 % |
| Idle CPU p95 sample interval | 1.50 % of one core | — |
| Threads at end / max | 12 / 16 | — |
| Private-memory growth during post-settle idle | -0.14 MiB | no growth leak |

The owner-supplied baseline from earlier the same day was 242.9 MB private bytes, 45.6 MB working
set, and 17+ threads. The harness reproduced the same order of magnitude for private bytes but not
the exact value; renderer/GPU state and the exact point in startup matter. For optimization decisions
in this shard, same-machine same-harness before/after numbers are the comparator.

## Renderer comparison (same release build, Home, 20 s idle after 8 s settle)

| `SLINT_BACKEND` | First visible window | Private bytes end | Working set end | Idle CPU avg | Threads end |
| --- | ---: | ---: | ---: | ---: | ---: |
| `skia` | 1669.9 ms | 178.6 MiB | 201.7 MiB | 0.393 % | 16 |
| `femtovg` | 1089.2 ms | 74.3 MiB | 142.1 MiB | 0.235 % | 15 |
| `software` | 1099.0 ms | 28.1 MiB | 54.6 MiB | 0.551 % | 13 |

Decision: make `software` the default renderer when `SLINT_BACKEND` is not explicitly set, and stop
compiling the Skia renderer feature. Software rendering is within measurement noise of FemtoVG for
first paint while cutting private memory by 62 % versus FemtoVG and by 84 % versus Skia. The idle
CPU averages in this short run still include late workspace hydration and the 30 ms async poll; the
next step removes that polling source before judging renderer CPU further. Operators can still set
`SLINT_BACKEND=femtovg` explicitly for comparison or troubleshooting.


## Idle polling removal validation (software renderer, before lazy fixture loading)

A 20 second post-settle sample of the no-polling build measured:

| Metric | Result |
| --- | ---: |
| Time to first visible window | 1708 ms (first cold launch after rebuild) |
| Private bytes end | 27.7 MiB |
| Working set end | 53.5 MiB |
| Idle CPU average / p95 | 0.0 % / 0.0 % of one core |
| Threads at end | 13 |
| Private-memory growth during analysis window | 0.0 MiB |

The workspace login/sidebar/page completions are now delivered directly on Slint's event-loop
wake-up instead of waking a repeated 30 ms timer. One-second post-settle CPU intervals were flat at
zero, so idle polling is no longer a measurable CPU source.

## Lazy counter fixture loading and release-profile experiment

Before this change the process eagerly opened and duplicated the 10,000-row encrypted fixture
catalog and generated 10,000 fixture invoices even when launched directly to a Desk screen. Counter
fixtures are now materialized at startup only for counter routes; entering a counter route later
loads them once on demand. HTTP gzip support was enabled for reqwest, and the release profile was
changed to fat LTO plus `panic = "abort"` (the optimized executable fell from about 36 MiB to
25 MiB).

Same-build renderer startup probe, three warm launches each on Home:

| Backend | Median time to first visible window | Private bytes end | Idle CPU |
| --- | ---: | ---: | ---: |
| software | 58.9 ms | 8.5–11.6 MiB | 0.0 % |
| femtovg | 601.4 ms | 57.7–57.9 MiB | 0.0–0.52 % |

The first launch immediately after linking still takes roughly 1.7–2.1 seconds on this host, likely
because the newly written executable is cold to the OS/Defender/file-cache path; subsequent launches
of the identical executable are the warm numbers above. Software rendering therefore remains the
measured default: it is both the lowest-memory and fastest-starting backend in the same-build probe.


## Async first-shell validation and final screen spot checks

The initial Desk bootstrap previously called the blocking ERP login before the first Slint window
was shown. That login and the initial route's data hydration are now asynchronous; the shell can
paint first and the login completion restores the pending route. Final release-build spot checks
used the software renderer, 8 seconds idle after a 4 second settle window:

| Screen | First visible window | Private bytes end | Working set end | Idle CPU avg | Threads | Memory growth |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Home, first launch after link | 755.0 ms | 11.6 MiB | 33.7 MiB | 0.0 % | 13 | 0.0 MiB |
| Home, warm repeat | 56.2 ms | 11.4 MiB | 33.5 MiB | 0.0 % | 13 | 0.0 MiB |
| List | 59.2 ms | 21.3 MiB | 43.7 MiB | 0.0 % | 13 | 0.0 MiB |
| Report | 59.3 ms | 8.9 MiB | 30.4 MiB | 0.0 % | 13 | 0.0 MiB |
| Form | 56.8 ms | 8.7 MiB | 29.9 MiB | 0.0 % | 13 | 0.0 MiB |

Versus the harness baseline of 177.4 MiB private bytes and 0.181 % idle CPU on Home, the final Home
spot check uses 11.6 MiB private bytes (a 93.4 % reduction) and no measurable post-settle idle CPU.
The first-launch-after-link number still exceeds the 400 ms cold-shell budget because it includes
one-time OS executable/file-cache work on this host; the identical binary's repeat shell paint is
56 ms. A true cold-boot measurement on controlled hardware remains verification evidence to collect.

## Initial observations

- Memory jumps from about 14 MiB at process spawn to about 174 MiB by first paint, before any route
  journey. Renderer/backend selection is therefore a primary lever.
- The 30 ms workspace async polling timer does not produce continuous large CPU use when idle, but
  the 60 s average is already close to the 0.2 % budget and isolated sample intervals exceed it.
  Removing the polling wake-up is still required.
- The executable currently compiles Skia in addition to Slint's default FemtoVG and software
  renderers. The next experiment must compare `SLINT_BACKEND=skia`, `femtovg`, and `software` with
  this harness and then choose the runtime/build default by measurement.

## Deferred

- A full 20-route journey requires driving navigation through the Slint MCP or the future
  verification-kernel desktop world; this harness intentionally stays standalone.
- Web Desk ratios are optional here because this environment did not have Playwright/psutil
  installed when the harness was written.
