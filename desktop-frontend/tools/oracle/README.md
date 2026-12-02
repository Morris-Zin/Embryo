# Desktop oracle glue

The desktop pack uses the installed Microsoft Edge Playwright channel and the
Windows Slint executable built in the reviewed checkout. Install the dependencies in
`perf-suite/browser` and Python's Pillow, NumPy and SciPy before a live run.

`calibrate_visual_ssim.py` captures two authenticated Edge screenshots per
route, viewport and theme. It verifies the General Ledger's applied filters
and records the measured SSIM and fixed margin. `capture_pair.py` captures the
matching native client area and Edge viewport. Native launches use isolated
profiles and only stop the process they launched.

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
cold profiles are paced before launch at the bench's configured login rate. Session
cookies stay in the probe's process environment and HTTP session. Probe reports contain measurements and observed state.
Set `KHITMEE_VERIFY_NATIVE_EXE` to an absolute path to verify a package outside
the current checkout.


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
Cold Home data timing requires a healthy render. The idle probe can acknowledge
that exact dialog to time the remaining Home shell and records the disclosure
with its Edge sample.
