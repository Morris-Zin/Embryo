# Desk differential E2E

The JSON scenarios drive live ERPNext Desk in Microsoft Edge and the Windows desktop through Slint MCP. Both clients use the same bench, user, and disposable Item code. UI interactions go through each client. A separate session reads the persisted Description, tags, Comment and ToDo records through REST.

## Run

Use a seeded test bench at `http://127.0.0.1:18087` and acquire the `khitmee-perf` lease when sharing the bench with other shards. The default credential file and desktop executable are in `E:/Khitmee-ERPNext/desktop-frontend/dist/Khitmee-Desktop-win64`. Use the packaged app or pass `--native-exe` for a newer build with Slint MCP enabled. The runner terminates only the process it starts.

```powershell
python -m pip install --upgrade playwright pillow numpy scipy tzdata
python desktop-frontend/e2e/run.py --target both --scenario all
python desktop-frontend/e2e/run.py --target both --scenario form_header_visual
python desktop-frontend/e2e/run.py matrix
python -m unittest discover -s desktop-frontend/e2e -p "test_*.py"
```

Edge must be installed. Use `--credentials`, `--url`, `--native-exe` and `--out` to override defaults. `--headed` makes the Edge window visible. `--target web` runs the oracle independently. `--target native` runs native interactions independently and reports the visual comparison as blocked when it has no web baseline. The runner signs in once through its REST session, converts those cookies to in-memory Playwright storage state, and reuses that state for every web scenario; explicit HTTP 429 responses use bounded backoff and honor `Retry-After`.

Each live fixture uses a unique `e2e-parity-` identifier. The grid and Select scenarios use stock Items so the Inventory tab is available. The other scenarios use non-stock Items. The collaboration scenarios exercise removal in the UI and the fixture teardown removes remaining test data even when a check fails. The bench data needs an Item Group and UOM. A failed setup or cleanup appears in the report. The runner normalizes the observed `/desk/stock/item` route to the shared `/app/item` vocabulary.

`form_grid` checks persisted barcode order and deletion. `form_quick_entry` opens Quick Entry from the Customer list and the Item’s UOM Link. `form_connections` uses a disposable Customer to check navigation from Connections. `form_lifecycle` uses a disposable Sales Order for totals, submission, cancellation and amendment. The runner identifies Sales Orders by a unique purchase order reference and checks the document name prefix before cancellation.

`form_grid_totals` uses a disposable Sales Order with a 10% tax row to verify amounts and totals after inline Quantity and Rate edits, before Save. It requires a Tax account and the Khitmee Ops transaction preview endpoint on the bench.

`form_new_delivery_note` opens a new Delivery Note, selects a disposable customer and item, and saves a draft. It checks the persisted company, currency, both exchange rates, price list, and posting date against the seeded 18087 oracle defaults. Cleanup checks the customer, item, and draft status before deleting the Delivery Note.

## Evidence

Each run uses a 1366 × 768 content viewport and writes `report.json`, `report.md`, full screenshots for failed steps, and screenshots of passing scenarios under the ignored `test-results/` directory. These captures are local evidence. The visual scenario crops the rendered dirty form header on each client, resizes the crops to 900 × 56, and compares them using the existing desktop screenshot verifier with a Gaussian blur of 0.8 px. It uses two web captures from the same state to establish the threshold and subtracts a 0.03 SSIM margin. It records the crops, calibration, scores, and pixel differences.

The exit code is 0 for pass, 1 for a behavioral or visual failure, and 2 when setup, cleanup, or required oracle evidence is blocked. Scenario files are under `scenarios/`; the runner also loads the read-only crawler-generated scenarios from `../oracle/crawler/scenarios/`. Desk module-qualified routes such as `/desk/selling/account/view/dashboard` are compared in the canonical shared `/app/account/view/dashboard` vocabulary, while the web driver still opens the crawler's recorded route. A new `open_route` step begins an independent sequence so a shortcut failure can coexist with a Save button result.

The `matrix` subcommand runs every loaded scenario on both targets, then writes committed `matrix/latest.md` and `matrix/latest.json` summaries with archetype, control/action, per-target status, failure reason, and relative screenshot paths. Screenshot files themselves stay in ignored `test-results/` artifacts and are never committed.
