# Desktop oracle glue

The desktop pack uses the installed Microsoft Edge Playwright channel and the
Windows Slint executable built in the reviewed checkout. Install the dependencies in
`perf-suite/browser` and Python's Pillow, NumPy and SciPy before a live run.

`calibrate_visual_ssim.py` renders three samples per route shape, viewport and
theme using the same box geometry, generated Desk palette and Inter font in
Slint 1.19.1 (software backend) and Edge. The fixture uses generated
`DeskPaint` for its native surfaces. It needs no Desk session. The calibration
uses the first positive blur sigma in the sweep that keeps equivalent scenes
above the reference quality floor and rejects every mutation in every cell.
Each threshold is the lowest equivalent score in its cell minus 0.005.

The score uses the lowest result over overlapping 32px tiles at 16px intervals.
Each tile takes the lower of its mean blurred 7x7 SSIM and the colour similarity
derived from the tile's largest mean signed RGB channel difference. The report
keeps the old whole-image SSIM, exact changed-pixel grid, diff image and worst
scoring tile boxes in content coordinates. A single missing or misplaced
control can therefore fail even on a mostly empty viewport.

To reproduce the committed calibration and canaries on Windows, pass the Slint
1.19.1 viewer executable and a scratch directory for the full captures:

```powershell
python desktop-frontend/tools/oracle/calibrate_visual_ssim.py --viewer $viewer --keep-work $scratch --reference-crops tools/verify/packs/desktop/calibration/reference_crops
```

`capture_pair.py` captures the matching native client area and Edge viewport
for live comparisons. For General Ledger it supplies the same one-day filters
to both renderers at startup and verifies a populated synchronous response.
Native launches use isolated profiles and only stop the process they launched.

`live_probe.py` provides navigation, performance and idle evidence. Navigation
replays each ordered sequence in one native session and one Edge context.
Performance samples two 20-transition list/form journeys in each process,
types into each application's search box, and visits five distinct uncached
invoices. The local forwarder measures upstream time to response headers and
requires one successful native fetch per uncached invoice. A fresh native
process and a fresh authenticated Edge context measure Home startup separately.
Paint measurements include automation and screenshot overhead. Idle samples private bytes and process CPU over 60
seconds, reads Slint's lazy-rendering frame reports and observes native ERP
traffic through a local forwarder. Slint reports counts over trailing one-second windows. A positive count
inside the observation is actionable. Gaps in the rolling windows leave zero
repaints unproven and fail the check. The idle CPU sample includes the overhead of reporting render metrics.

The pack reads `KHITMEE_VERIFY_ENV_FILE` or the usual packaged `khitmee.env`
path. The worker signs Edge in once, retries HTTP 429 with backoff, and
passes verified browser storage to each fresh Edge context in memory. Native
cold profiles are paced before launch at the bench's configured login rate. Two
visual captures can overlap their native launches and readiness checks. Edge
capture contexts take turns on the shared browser. General Ledger visual
captures keep their route variants serial. Capture and probe
contexts share one dedicated Edge profile and Windows job for the worker's
lifetime. The E2E matrix runs its own browser and disposable fixtures through
its existing runner. Session cookies stay in memory and the probe's process
environment. Probe reports contain measurements and observed state.
Set `KHITMEE_VERIFY_NATIVE_EXE` to an absolute path to verify a package outside
the current checkout.

Set `KHITMEE_VERIFY_EVIDENCE_DIR` to retain the probe outputs and
`timings.jsonl` records under a known directory. The PR tier includes a
60-second idle observation and the full live E2E matrix. Give the launcher a
worker timeout that covers the suite, for example:

```powershell
python tools/verify run --pack verify.packs.desktop --tier pr --timeout-s 5400 --budget-s 5100 --json $env:TEMP/desktop-pr-verdict.json
```

Idle and performance probes acquire the `khitmee-perf` lease for timing and
release it after collection.

The native cold probe launches directly into Home with Slint MCP disabled.
On Windows its trace uses the OS process creation time, then a monotonic clock
for main entry, first frame, Desk shell readiness and presentation, and Home
data application and presentation. The trace also times navigation from route
entry to its first frame and first frame containing the data. The software
backend reports completion from the event queued after its synchronous redraw
handler. This can include a local event-loop delay. The GPU backend uses Slint's
after-render callback.

The native input probe sends key messages to the owned probe window. The app
times key dispatch through the first frame after the matching Awesomebar edit.
The harness only drives input and reads timestamps. MCP startup, screenshots,
accessibility polling, and transport are outside the measured intervals. The
16 ms input budget, startup and route budgets, and required coverage are
unchanged.

The repeat-journey probe locates the invoice row and Back to list button in
the automated window, then runs both measured journeys in one fresh native
process with Slint MCP disabled. It uses the same viewport and posts Windows
pointer events to the corresponding client positions. The native renderer
trace must confirm the document and data frame after every transition. This
keeps the MCP element arena and tree inspection out of the sampled process.

Home starts loading once the authenticated boot data identifies the workspace.
Sidebar initialization and workspace loading run concurrently. The workspace
response supplies the layout and identifies the widgets to fetch. On fresh
Home, the app paints that layout immediately, then fills the widgets as each
finishes. Number-card actions become available once their filters are loaded.
The cold probe records this first layout frame as `home_layout_visible_ms`
and the completed Home frame as `data_visible_ms`. The native app can reuse a
disk snapshot after authentication, keyed by site and user, while the server
refreshes it. The cold law always creates a new profile.


## Data and Home coverage

Data parity pins the first Sales Invoice page to 20 rows ordered by unique
invoice name descending with no saved filters. The request fixtures leave
ERPNext responses and each application's row rendering untouched. The form uses
the calibrated invoice identity and the report uses the calibrated company and
one-day interval. The invoice list comparison reads each ordered row and
retains repeated cell values. Captures wait for data and reuse the observation
when Hypothesis replays the same example. Relative-age text can still change
images, and live edits can change the captured values. The data fixture
exercises rendering and row order. Saved settings need their own probe.

The bench currently displays **Invalid expression set in filter account** on
ERPNext Home. All four Home visual cells remain uncalibrated and fail closed.
Cold Home data timing requires a healthy render. Direct Home captures acknowledge
that exact dialog to observe the remaining Home shell. The idle probe lets Home
requests settle, dismisses that same dialog through the stock Desk close control,
and records how many times it did so. It checks the surface at both ends of the
60-second sample. Other dialogs still fail the probe.

The idle probe launches directly into native Home and waits for its data frame
before sampling. It counts renderer completions in the app trace over the
60-second interval. This avoids using the arrival times of Slint's one-second
console summaries to infer whether the renderer ran.
The network observer recognizes both requests in the permitted notification
poll, including the unread count with a Notification Log filter for one user.
Other report count requests still fail the idle law.
Cold Home data timing requires a healthy render. When ERPNext Home displays
**Invalid expression set in filter account**, direct Home captures and the
idle probe acknowledge that exact dialog to observe the remaining Home shell.
The Edge evidence records the acknowledgment.
