# Desk visual code generation

The Microsoft Edge extractor opens Frappe Desk workspaces, the Sales Invoice list and a populated invoice, then locates fields by live DocType metadata. It samples light and dark themes at 1366 × 768, scale 1. Field state setup uses unsaved forms, reversible local DocField changes and native DOM states. Capture does not save documents or change the account theme preference.

`specs/light.json` and `specs/dark.json` contain normalized CSS pixels, parent-relative bounds, control and label offsets, CSS paints, fonts, shadows and observed icon geometry. Each measured state identifies its DocType or view and selector. Input values, screenshots, request payloads and session cookies stay in the local evidence directory. The capture uses the DOM callback from `tools/capture_reference.mjs` and Python's `tools/extract_design_tokens.py` for shared token extraction.

## Reproduce on the perf bench

From the repository root, install the pinned Playwright dependencies from `perf-suite/browser`. Microsoft Edge must be installed. Keep the evidence directory outside the checkout.

```powershell
$env:KHITMEE_CODEGEN_EVIDENCE = Join-Path $env:TEMP 'khitmee-codegen-evidence'
$env:KHITMEE_CODEGEN_ENV = 'E:/Khitmee-ERPNext/desktop-frontend/dist/Khitmee-Desktop-win64/khitmee.env'
$lease = python tools/autoloop/cli.py lease acquire --resource khitmee-perf --owner shard_codegen --holder-pid $PID --ttl 1200 | ConvertFrom-Json
if ($LASTEXITCODE -ne 0 -or !$lease.token) { throw 'Could not acquire the perf lease' }
try {
    node desktop-frontend/oracle/codegen/capture.mjs
    if ($LASTEXITCODE -ne 0) { throw 'Desk capture failed' }
} finally {
    python tools/autoloop/cli.py lease release --resource khitmee-perf --owner shard_codegen --token $lease.token | Out-Null
}
python desktop-frontend/oracle/codegen/spec.py --evidence $env:KHITMEE_CODEGEN_EVIDENCE
python desktop-frontend/oracle/codegen/generate.py
```

The extractor validates and reuses Playwright storage state. It authenticates through one successful login POST when the session is missing or expired. It serializes Desk reads and honors bounded 429 backoff. `--discover` writes metadata inventory to local evidence, and `--only=percent,attach` refreshes the observed states for a subset. Full capture rebuilds the observed sample manifests.

## Compile and score

The preview uses the desktop's Slint version and embedded Inter font instances. The Rust harness calls `Window::take_snapshot` on the headless backend at each element crop's actual size. Python scoring requires Pillow, NumPy and SciPy.

```powershell
$preview = python desktop-frontend/oracle/codegen/preview.py --scratch (Join-Path $env:TEMP 'khitmee-codegen-preview')
python desktop-frontend/oracle/codegen/score.py --preview $preview --evidence $env:KHITMEE_CODEGEN_EVIDENCE
python desktop-frontend/oracle/codegen/generate.py
python -m unittest discover -s desktop-frontend/oracle/codegen -p "test_*.py"
```

`report.md` records scores and gaps for every state. The preview renders the flat and structural candidates against the same reference crop. A dagger marks a structural win. The evidence directory contains each candidate's crop and region diff, the screenshot hashes, both scores, and separate tuning files for the flat and structural renderers. The checked-in `tuning.json` supplies the prior flat adjustments. The component diagnostic threshold is 0.98.

Slint paints the extracted box, text and basic icons. It approximates elliptical radii, non-uniform borders and complex CSS shadows. The structural preview draws the reference subtree. The generated live paint components use the sampled surface and leave the screen in control of dynamic text, layout and actions. Page-level parity is measured separately.
