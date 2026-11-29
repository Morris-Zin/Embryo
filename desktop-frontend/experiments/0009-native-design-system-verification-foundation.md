# Native design-system and verification foundation

> Evidence artifact note: `desktop-frontend/evidence/` is intentionally gitignored. This file is the committed concise record; rerun the commands below to reproduce the raw screenshots, traces, reports and benchmark JSON.

## Scope

This is the first autoloop foundation slice requested before mass migration. It proves the verification loop, centralizes ERPNext-derived design tokens, establishes reusable native primitives, and closes the reproducible sales-voucher evidence gaps that can be closed on this VM. It is not approval to migrate additional screens.

## Component-library research decision

| Candidate | Finding | Decision |
|---|---|---|
| Official Slint widgets/material | Maintained and stable, but their visual language is Material rather than ERPNext. | Use Slint runtime/std widgets where behavior is hard (text input/combobox/list scrolling), not as the visual design authority. |
| `slintcn` | Very small/new shadcn-inspired project; useful architecture ideas (central `tokens.slint`, selective component files, copy-in ownership) but insufficiently mature as a dependency. | Follow the selective-source-reuse architecture; do not adopt wholesale. |
| Sleek UI | Active MIT Slint component library, but based on Ant Design, not ERPNext. | Do not adopt wholesale; selectively inspect implementation patterns for complex controls. |
| Vivi | Broad custom component set and useful reference for desktop controls, but a full external design system would fight ERPNext fidelity. | Reference implementation patterns only. |
| SurrealismUI | Full third-party UI library with its own design language. | Do not adopt wholesale. |

Conclusion: the migration design system must be owned in this repository and derived from the live ERPNext oracle. External libraries are references, not the visual source of truth.

## Implemented foundation

- `ui/theme.slint` centralizes ERPNext-derived color, typography, radius and sizing tokens.
- `ui/design-system.slint` contains reusable `BrowserButton`, `NavPill`, `PrintRadio` and `PanelBox` primitives with `@testable` style mirrors.
- `ui/app.slint` consumes those primitives and no longer hard-codes screen-local hex colors.
- The Oracle Inter variable font is vendored with its OFL license notice and configured as the native default font, removing the previous silent DejaVu fallback.
- Footer totals reproduce ERPNext's `font-variant-numeric: tabular-nums` layout using explicit measured tabular widths rather than proportional-font guesses.
- `tools/architecture_lint.py` rejects hard-coded color literals outside the central token file and enforces the registry/dependency boundaries.
- `tools/capture_reference.mjs` extracts computed typography, colors, borders, radii, shadows, spacing, selected option text and CSS variables from live ERPNext.
- `tools/extract_design_tokens.py` deterministically merges oracle token evidence and fails closed when no usable source exists.
- `tools/capture_native_mcp.mjs` captures native accessibility trees plus runtime `@testable` style evidence.
- `tools/capture_native_states.py` is cross-platform and captures independent sales-voucher states with keyboard probes.
- `tools/benchmark_sales_voucher.mjs` measures native startup, memory, scan latency and search latency through the Slint MCP harness.

## Verification strengthening

The verifier now compares:

1. screenshot dimensions, exact-pixel diagnostics, differing-pixel bounds and regional difference ratios;
2. mean SSIM and mean absolute color delta for explicitly declared cross-renderer comparisons;
3. control identity, role, accessibility label, disabled/expanded/value state and geometry;
4. exposed native component typography/color/border/radius/weight/family against computed browser styles;
5. extracted ERPNext design-token evidence completeness;
6. behavioral keyboard probe outcomes;
7. authoritative ERPNext business readback;
8. performance evidence, with input-latency, memory and cold-startup thresholds enforced independently by the verifier rather than trusting only the benchmark harness exit status.

Exact screenshot equality remains the default for same-renderer comparisons. Browser/native captures use the explicit `cross-renderer-perceptual` sales-voucher acceptance because Chromium and Slint cannot rasterize text byte-identically even when both use Inter. This is not a hidden relaxation: exact pixel metrics remain reported, geometry tolerance is only `0.02px` for raster rounding, typography/style comparison remains strict, and structural screenshot regression detection is covered by a synthetic failing test.

Verifier self-proof currently includes seven tests: identical evidence passes, a one-pixel exact-mode regression fails, perceptual mode detects a structural regression, missing keyboard evidence fails, exposed-style regression fails, independent performance-threshold regression detection fails, and token extraction both passes on valid oracle evidence and fails closed on missing evidence.

## Sales-voucher evidence reproduced in this slice

Commands use the isolated `khitmee-perf` stack only (`http://127.0.0.1:18086`), never the live `khitmee-erpnext` stack.

```bash
python desktop-frontend/tools/test_verify.py
python desktop-frontend/tools/architecture_lint.py
cd desktop-frontend && cargo test --locked
node desktop-frontend/tools/capture_reference.mjs --base-url http://127.0.0.1:18086 --routes /khitmee_sales --out desktop-frontend/evidence/web-reference
python desktop-frontend/tools/extract_design_tokens.py --web-reference desktop-frontend/evidence/web-reference --output desktop-frontend/evidence/design-tokens/erpnext-oracle-tokens.json
python desktop-frontend/tools/capture_native_states.py --screen=sales-voucher --exe desktop-frontend/target/release/khitmee-desktop
python desktop-frontend/tools/verify.py --screen sales-voucher --business-report desktop-frontend/evidence/journeys/sales-voucher-submission.json --performance-report desktop-frontend/evidence/benchmarks/sales-voucher-performance.json
```

Behavioral and authoritative business evidence:

```bash
node desktop-frontend/tools/differential_journey.mjs --exe desktop-frontend/target/release/khitmee-desktop --out desktop-frontend/evidence/journeys/sales-voucher-interactions.json
node desktop-frontend/tools/differential_journey.mjs --exe desktop-frontend/target/release/khitmee-desktop --out desktop-frontend/evidence/journeys/sales-voucher-submission.json --sequence '[{"op":"scan","value":"8850000000010"},{"op":"customer","value":"Khit Customer 0001"},{"op":"f9"}]'
```

Performance evidence:

```bash
cd desktop-frontend && cargo build --release -p khitmee-desktop
cd ..
node desktop-frontend/tools/benchmark_sales_voucher.mjs --exe desktop-frontend/target/release/khitmee-desktop --out desktop-frontend/evidence/benchmarks/sales-voucher-performance.json
```

## Results

_Update these values only from a fresh reproduction run._

| Gate | Result |
|---|---|
| Verifier self-tests | passed — 7/7 synthetic positive/negative tests |
| Architecture lint | passed |
| Rust tests | passed — `cargo test --locked` |
| Oracle token extraction | passed — 3 state sources; Inter, 16px/13.76px/17.28px/19.2px frequency evidence, `#17202a` dominant text, 40px controls, 12px radius |
| Sales-voucher visual/structure/keyboard states | passed — initial/draft/search states; mean SSIM 0.8298/0.8304/0.8230, mean RGB delta 6.338/6.324/6.600, strict geometry/style/keyboard checks passed |
| Fixed differential interaction corpus | passed — 0 behavioral mismatches |
| Authoritative ERP submission readback | passed — 0 behavioral mismatches; web `ACC-SINV-2026-04936` and native `ACC-SINV-2026-04937` both submitted docstatus 1, qty 1, grand total/outstanding 18.46, item `KM-00001`, warehouse `Dist Hub 1 - KMD`; both reported dry-run print companion success |
| Contract-scope performance evidence | passed — release native startup 75.8ms at 10k rows and 446.7ms at 100k rows; idle RSS 34.4MB/146.3MB; scan p95 4.58ms; search p95 9.72ms |

## Honesty boundary

The performance report is contract-scoped evidence, not production hardware qualification. It explicitly keeps cross-process browser memory comparison, frame latency under large-list scrolling, allocation counts, network byte totals, barcode hardware latency, printer hardware latency and low-end Windows validation unqualified. Print evidence is dry-run companion evidence only. ERPNext remains the correctness oracle.
