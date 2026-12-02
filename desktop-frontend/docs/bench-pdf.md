# PDF generation on the perf bench

The Windows oracle at `http://127.0.0.1:18086` runs the
`frappe/erpnext:v16.60.0` image in `khitmee-perf` in the `KhitmeeERPNext` WSL
distribution. The Standard Sales Invoice PDF request returned HTTP 502 while
Gunicorn logged a worker SIGKILL and the backend's cgroup recorded OOM kills.
The backend had a 224 MiB
limit. Later requests returned Frappe's HTTP 503 after its 10-second wait
for the PDF semaphore. The killed worker had taken the only token, and
the semaphore's capacity marker lasts one hour.

Print Settings originally selected PlutoPrint. The image also had patched
wkhtmltopdf 0.12.6.1 and neither Chromium nor Google Chrome. A diagnostic
switch to wkhtmltopdf produced an asset connection refusal. Print Settings
was restored to PlutoPrint. Gunicorn and Nginx kept their 120-second
timeouts. The enclosing guest slice kept its 2 GiB memory ceiling.

## Apply on the running bench

Run from PowerShell. If the backend was recreated, reapply the container
limit. For a persistent override, set the backend service's `mem_limit`
and `memswap_limit` to `384m` in a local Compose override loaded after the
perf profile. The published perf profile retains its original benchmark limits.

```powershell
wsl -d KhitmeeERPNext -- docker update --memory 384m --memory-swap 384m khitmee-perf-backend-1
wsl -d KhitmeeERPNext -- docker exec khitmee-perf-backend-1 cat /sys/fs/cgroup/memory.events
```

In Desk, check that **Print Settings → PDF Generator** is **PlutoPrint**.
After a confirmed worker OOM, let the PDF semaphore expire, or reset its
capacity marker once PDF requests have drained. Check that the token list
is empty first. Frappe recreates the pool on the next request.

```powershell
wsl -d KhitmeeERPNext -- docker exec khitmee-perf-redis-cache-1 redis-cli LLEN concurrency:frappe.utils.print_format.download_pdf
wsl -d KhitmeeERPNext -- docker exec khitmee-perf-redis-cache-1 redis-cli DEL concurrency:frappe.utils.print_format.download_pdf:capacity
```

While signed in, download Standard PDF from any existing submitted Sales
Invoice. Verify HTTP 200, `Content-Type: application/pdf` and a `%PDF-`
signature. Check that `oom_kill` stays stable. The guest profile admits one
general request at a time, so concurrent Desk activity can still return a
transient HTTP 429.

The recovery probe returned a 36,261-byte Standard PDF in 0.49 seconds.
The backend's `oom_kill` counter stayed at 64 across the request.
