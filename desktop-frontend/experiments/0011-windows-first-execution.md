# Windows first execution of a new executable

The original report measured a 799–910 ms first visible window and a 29–31 ms
repeat. The §3 budget is 400 ms from the launch request to the first frame
containing the shell. [Issue #177](https://github.com/Morris-Zin/Embryo/issues/177)

## Where the time goes

On 2026-12-03, Windows 11 build 26100 with Defender real-time protection enabled,
a 33.15 MiB release build (`cfb4f96b`) was copied to five new paths. Each copy ran
twice using the software renderer, with a fresh profile and separate state on
every run. The baseline had the following breakdown.

| Elapsed from launch request | Fresh copy, five runs | Same copy again, five runs |
| --- | ---: | ---: |
| Windows process creation call returns | 706–789 ms | 3.2–3.8 ms |
| Rust main entered | 714–796 ms | 14–17 ms |
| First visible titled window | 740–829 ms | 43–54 ms |
| First frame containing the shell | 760–850 ms | 63–78 ms |

Windows reported 7,728–7,743 process page faults at shell paint for the fresh
copies and 7,716–7,770 for repeats. These counts include soft faults. The
fresh-copy penalty occurs before the process creation call returns, with
roughly the same page-fault count and time from Rust main to shell paint.

A separate 2,560-byte MSVC console executable used a custom entry point that
called `QueryPerformanceCounter`, wrote the timestamp to stdout and exited.
The driver wrote five files of each size in random order with distinct
pseudorandom overlays, leaving the executable's mapped code and data untouched.
For each file it compared process creation and entry timestamps on first and
second execution. Copy/write time was excluded.

| Probe file size | First entry, five trials (ms) | Repeat entry range (ms) |
| --- | --- | ---: |
| 2.5 KiB | 24.5, 31.4, 34.3, 37.7, 41.7 | 3.2–4.1 |
| 1 MiB | 33.3, 52.2, 74.6, 75.0, 93.4 | 3.5–3.7 |
| 8 MiB | 27.5, 226.3, 272.2, 277.8, 307.6 | 3.2–3.9 |
| 12 MiB | 378.8, 419.5, 428.8, 438.9, 529.6 | 3.1–3.9 |
| 16 MiB | 37.9, 502.0, 548.3, 567.1, 704.1 | 3.4–3.8 |
| 24 MiB | 44.1, 745.2, 796.2, 797.0, 860.2 | 3.3–4.6 |
| 33.15 MiB | 36.3, 1,058.7, 1,075.9, 1,096.0, 1,248.5 | 3.4–26.9 |

The entry timestamp followed the process creation return by about 3 ms on the
slow trials. The first randomized round reused some overlay contents from the
pilot and produced several fast launches at large sizes. A separate
same-content sweep also produced fast launches after the first trial for most
padded sizes, despite writing each file to a new path. The results localize the
delay to work on the file during Windows process creation and show that size and
prior observation both matter on this host.

WPR returned `0xc5585011` when asked to start the General Profile session.
Read-only PDH samples of the machine-wide `Process(MsMpEng)\% Processor Time`
counter during a second sweep showed 6.8–8.6 CPU-seconds in the Defender
process during the three first executions of a new 33.15 MiB probe and
0.125–0.203 CPU-seconds on repeats. Those samples ran during other local
activity, including a build. The spike supports Defender involvement. The
counter covers the whole Defender process, so per-file attribution and the
remainder of the delay are undetermined. Defender stayed enabled throughout.

The baseline PE contains 22.70 MiB of `.text`, 9.83 MiB of `.rdata` and
0.62 MiB of other sections and headers. The checked-in Inter font files total
1.68 MiB, so removing the fonts by itself cannot close the observed gap.

## Size experiment

The candidate changed release optimization to `opt-level = "z"` and built
only Slint's software renderer by default, with accessibility and MCP
enabled. The baseline was the CI release at `5cf6351c`, whose desktop sources
matched `535e4e22`, the candidate's base. Both used Rust 1.100.1. The CI
baseline used OpenSSL 3 and the local candidate used OpenSSL 4.
[Windows release build](https://github.com/Morris-Zin/Embryo/actions/runs/47050960297)

Five interleaved launch pairs after the Rust builds completed:

| Metric | Baseline release | Size-optimized release |
| --- | ---: | ---: |
| EXE size | 33.63 MiB | 23.29 MiB |
| First process creation, range (median) | 618–780 ms (758 ms) | 727–768 ms (754 ms) |
| First shell paint, range (median) | 678–844 ms (810 ms) | 808–847 ms (826 ms) |
| Repeat shell paint, range (median) | 56–71 ms (63 ms) | 74–94 ms (82 ms) |

An earlier run with Rust compilation active yielded first-paint medians of
1,224 ms for the baseline and 1,263 ms for the candidate. Cached route paint
comes from separate authenticated live runs. The idle figures come from
60 seconds of native Home sampling after a 10-second settle, because the
paired idle probe encountered Edge process membership changes on both runs.

| Metric | Baseline release | Size-optimized release |
| --- | ---: | ---: |
| Cached route paint p95 | 21.6 ms | 38.1 ms |
| Native idle CPU average, % of one core | 0.0% | 0.0% |
| Native idle private memory at end | 16.08 MiB | 15.74 MiB |

The size-optimized build reduced EXE bytes by 31%. It exceeded 400 ms on
every first execution and had a higher observed cached-route p95. The PR
keeps the existing build settings and adds the evidence check. Both release
builds passed all 95 software-renderer tape replays. The replays used a scratch
`APPDATA` and the existing Python image-comparison libraries via `PYTHONPATH`.

## Reproduction and evidence

```powershell
python desktop-frontend/tools/perf/first_launch.py --exe $desktopExe --trials 5
```

The Windows probe copies only the EXE, launches directly into the offline Home
shell with the software renderer and isolated state, and then repeats on the
same copy in a second profile. Adjacent dependencies remain available through
the source directory. It combines the launch timestamp with the Windows process
creation time and the app's `shell_frame` timing. Polling and staging time are outside
the reported interval. The command returns 1 when any first execution exceeds
400 ms and 2 when measurement fails. OS and security-product caches remain in
effect.
[Windows process creation timestamps](https://learn.microsoft.com/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocesstimes)

The live perf probe publishes this measurement under `native.first_execution`
alongside the authenticated Home timing. Enforcing it in
`desktop.perf_budget` requires a separate verification-law change.
