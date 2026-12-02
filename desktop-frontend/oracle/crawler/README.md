# Desk behaviour crawler

Run the crawler from the repository root with Python, Playwright, and Microsoft Edge installed. It uses the credentials in `E:/Khitmee-ERPNext/desktop-frontend/dist/Khitmee-Desktop-win64/khitmee.env`. A successful login supplies in-memory storage state for the entire Edge session.

Run the offline gate before using the bench.

```powershell
python -m unittest discover -s desktop-frontend/oracle/crawler -p "test_*.py"
```

Hold the shared bench lease for the crawl.

```powershell
$lease = python tools/autoloop/cli.py lease acquire --resource khitmee-perf --owner shard_crawler --holder-pid $PID --ttl 1500 | ConvertFrom-Json
if (-not $lease.token) { throw "Bench lease unavailable" }
try {
    python desktop-frontend/oracle/crawler/crawl.py
    if ($LASTEXITCODE -ne 0) { throw "Desk crawl failed" }
} finally {
    python tools/autoloop/cli.py lease release --resource khitmee-perf --owner shard_crawler --token $lease.token | Out-Null
}
```

The default sample is the top 30 non-single, non-child DocTypes ranked using live record counts on the site. The crawler walks the list-family views, existing and unsaved forms, print previews, related standard reports, every readable workspace, query reports linked from those workspaces, print-format routes, and Desk pages. Use `--sample-size`, `--related-per-doctype` and `--actions-per-route` to control the request budget. `--diagnostics` prints route and RPC diagnostics.

Use `--retry-unavailable form print` to fill coverage gaps for selected archetypes on the same bench. The crawler preserves the existing observations and skips routes already marked observed.

The default crawl is read-only. A UI deny-list and same-origin request allowlist constrain clicks and their RPCs. Desk assets load normally, while app and API requests are paced and explicit HTTP 429 responses trigger bounded retries. `--exercise-write` adds a Save probe on one disabled UOM with a unique `e2e-crawler-` name. `--exercise-fixtures` adds disposable Kanban-board and child-grid probes: it creates only prefixed ToDo/Kanban Board fixtures, records card selection/opening, the unconfirmed bulk-delete dialog, row expand/edit/add/delete, scoped Saves, keyboard-help and Escape behaviour, verifies each write by REST readback, and deletes every fixture. `--fixtures-only` runs just those probes for a checkpointed first pass. Unknown RPCs remain blocked.

Automatic query-report runs require a date span of at most 31 days. The crawler can still inspect the report controls when a default report query is blocked.

- `corpus/` has one file per archetype, control type, and action. Each entry keeps aggregate counts and up to three distinct examples. Request bodies and query parameters retain argument types. Document identifiers, arbitrary UI text, and input values are omitted or replaced with placeholders.
- `coverage.json` records attempted routes as well as counts for observed actions. A route marked unavailable did not render its expected view during the probe. It may require permissions, configuration, or a read RPC outside the allowlist.
- `scenarios/` contains schema-1 tests for stable public routes and replayable sidebar transitions. The existing runner schema validates these files. Its CLI loads its own scenario directory, so replay from this directory requires a runner option for an input directory. Actions that require real record names or unmapped controls stay in the corpus.
