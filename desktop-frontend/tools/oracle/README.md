# Desktop oracle glue

The desktop pack uses the installed Microsoft Edge Playwright channel and the
packaged Windows Slint executable. Install the dependencies in
`perf-suite/browser` and Python's Pillow, NumPy and SciPy before a live run.

`calibrate_visual_ssim.py` captures two authenticated Edge screenshots per
route, viewport and theme. It verifies the General Ledger's applied filters
and records the measured SSIM and fixed margin. `capture_pair.py` captures the
matching native client area and Edge viewport. Native launches use isolated
profiles and only stop the process they launched.

`live_probe.py` provides navigation, performance and idle evidence. Navigation
replays each ordered sequence in one native session and one Edge context.
Performance samples two 20-transition list/form journeys in each process and
types into each application's search box. Paint measurements include automation
and screenshot overhead. Idle samples private bytes and process CPU over 60
seconds, reads Slint's lazy-rendering frame reports and observes native ERP
traffic through a local forwarder. Missing render samples fail the repaint
check. The idle CPU sample includes the overhead of reporting render metrics.

The pack reads `KHITMEE_VERIFY_ENV_FILE` or the usual packaged `khitmee.env`
path. Credential values stay in the probe's process environment and HTTP
session. Probe reports contain measurements and observed state.
Set `KHITMEE_VERIFY_NATIVE_EXE` to an absolute path to verify a package outside
the current checkout.
