# Desktop performance budgets for issue #218

This experiment continues the measurement-first work from draft #171 on the
current `main` base. Its target is the three remaining §3 budgets:
fresh Home data visible in at most 1.5 s and half of Edge, Awesomebar input p95
at most 16 ms, and repeat 20-route journey private-memory growth at most 5 MiB,
without regressing `desktop.idle_quiet`.

## Changes under test

- Paint fresh Home workspace structure as soon as `workspace_desktop_page`
  returns, before slow number-card, shortcut-count, and chart hydration. This
  matches Desk's progressive presentation. Cached disk snapshots still render
  while refresh runs, but they no longer complete the fresh-data timing marker.
- Keep number-card navigation disabled until hydration has installed the card
  metadata and filters needed to construct the target list. This preserves the
  correctness gate from #171 while making the structure visible early.
- Trace `home_widgets_applied` and the first presented frame after it. The idle
  probe uses that frame only as its setup boundary; any renderer completions in
  the measured 60 seconds still count as repaints.
- Find the shell search button and Awesomebar input through targeted Slint
  accessibility queries instead of a 1,000-element snapshot scan. The measured
  interval remains key dispatch to the matching glyph frame.
- Reuse fuzzy-match row storage while scanning the Awesomebar catalog so each
  keypress does not allocate three vectors per candidate.
- Keep form enrichment (timeline, icons, link titles, currencies) alive when
  the user navigates away and back to the same document instead of cancelling
  and restarting the same requests on every repeated journey. Completion only
  repaints when that document is still the visible form.
- Bound browser-style session history at 50 entries so repeated navigation
  cannot retain view snapshots without limit.

## Measurement status

Live measurements are **UNAVAILABLE** in the Linux authoring environment used
for this change. That host has no Windows desktop stack, Docker, MariaDB,
ERPNext bench, or working `desktop-frontend/tools/perf/measure.py` target.
No §3 number in this document is official.

The required measurement is an official live Windows verify/release run on the
same bench, site, user, and flow used by `desktop.perf_budget` and
`desktop.idle_quiet` (historically the `khitmee-perf` lease and ERPNext port
18086/18087). Run the repository's desktop verification kernel/probe rather
than a hand-written approximation, for example after confirming the current
pack invocation from CI:

```powershell
python -B tools/verify run --pack verify.packs.desktop --tier pr
```

The live probe artifacts must report `cold_native.data_visible_ms`,
`input_latency_p95_ms`, `journey_memory_bytes`, `repeat_memory_bytes`, CPU,
network classifications, and renderer repaint counts. Historical numbers from
#171 are context only and are not evidence for this candidate.

## Risks to check on the Windows bench

- Progressive Home intentionally produces a structural frame and a later
  hydrated-widget frame during startup. Both must finish before idle setup;
  neither may recur during the measured idle interval.
- If `home_widgets_frame` does not appear, the probe fails closed during setup
  rather than weakening `desktop.idle_quiet`.
- The 5 MiB repeat-journey bound is sensitive to allocator commitment as well
  as live allocations. The history bound and enrichment coalescing remove two
  definite repeated-work sources, but only the live probe can establish the law
  result.
