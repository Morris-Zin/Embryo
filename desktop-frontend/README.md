# Khitmee native desktop migration workspace

`desktop-frontend/` is the isolated native Rust migration workspace. It preserves the existing web frontend and does not use Tauri, Electron, WebView, or an embedded browser.

## Layout

- `crates/khitmee-catalog/` — in-process SQLCipher catalog storage, DPAPI key protection and search indexing extracted from PR #8. The PR #8 loopback HTTP service and Tauri shell are not dependencies.
- `crates/migration-core/` — machine-readable registry, evidence and acceptance-criteria types.
- `crates/khitmee-desktop/` — Slint native pilot for sales voucher, item search and invoice-list workloads. Shared ERPNext-derived tokens live in `ui/theme.slint`; reusable primitives live in `ui/design-system.slint`. Screens must consume those shared tokens/components instead of re-declaring local styling.
- `registry/` — generated migration registry plus explicit screen overrides and ownership scopes.
- `tools/` — discovery, deterministic web capture, Slint MCP native capture, visual comparison, architectural lint, verification and performance harnesses.
- `experiments/` — persistent framework and qualification records.
- `evidence/` — generated screenshots, traces, comparisons and benchmark reports. These artifacts are intentionally gitignored; regenerate them with the harness commands instead of committing bulky machine output.

## Commands

```bash
python desktop-frontend/tools/discover.py
python desktop-frontend/tools/architecture_lint.py
python desktop-frontend/packaging/test_packaging.py
```

### Building fast

Run these commands from `desktop-frontend` on Windows. Pass `cargo` as the first argument to `cargo-msvc.cmd`. Start with `check` for quick feedback. Use `clippy` when reviewing Rust lints, then run the locked tests.

```powershell
$env:CARGO_BUILD_JOBS = '2'
.\cargo-msvc.cmd cargo check --locked
.\cargo-msvc.cmd cargo clippy --locked
.\cargo-msvc.cmd cargo test --locked
```

For live testing, download the current PR's Windows build with `.\tools\fetch_pr_build.ps1 -Pr <number>`. It prints the executable path under `E:\khitmee-builds\pr-<number>\`. To compile locally, take the `cargo-release` lease, then run `.\cargo-msvc.cmd cargo build --locked --profile verify -p khitmee-desktop` and launch `target\verify\khitmee-desktop.exe`. Release the lease after the build. The fat-LTO `release` profile is for final packaging. The Windows integration workflow builds it on `feat/desktop-polish`.

Install the shared compiler cache once with `.\cargo-msvc.cmd cargo install sccache --locked --version 0.20.1`. On later runs the wrapper picks it up automatically and keeps each worktree's `target` separate. The default cache cap is 2 GiB. The wrapper uses `D:\khitmee-sccache` when that directory exists, otherwise `%LOCALAPPDATA%\Khitmee\sccache`. Set `SCCACHE_DIR` and `SCCACHE_CACHE_SIZE` before the cache server starts to choose a different location or cap.

Use `.\tools\clean_stale_targets.ps1` to see stale targets and their sizes. Pass `-Delete` to remove eligible targets.

See [Windows desktop build measurements](docs/build-speed.md) for wall time, host commit, and target sizes.

Run the native pilot with MCP inspection enabled. On this Windows VM use the MSVC wrapper; `--no-default-features` bypasses SQLCipher only for fixture UI smoke testing and must not be reported as encrypted-catalog evidence:

```bash
cd desktop-frontend
SLINT_MCP_PORT=49272 SLINT_EMIT_DEBUG_INFO=1 KHITMEE_CATALOG_ROWS=10000 KHITMEE_INVOICE_ROWS=10000 ./cargo-msvc.cmd cargo run -p khitmee-desktop
```

Encrypted-catalog validation uses the Chocolatey OpenSSL installation with `OPENSSL_DIR=C:\Program Files\OpenSSL-Win64`, `OPENSSL_LIB_DIR=C:\Program Files\OpenSSL-Win64\lib\VC\x64\MD`, and `OPENSSL_INCLUDE_DIR=C:\Program Files\OpenSSL-Win64\include`; default-feature SQLCipher tests pass on this VM.

## Build, package, and run the portable app

Prerequisites on the Windows build machine are the stable MSVC Rust toolchain, Visual Studio/Build Tools C++ x64 tools, the Windows SDK resource compiler, PowerShell, and OpenSSL-Win64 for SQLCipher. Build the release executable once from Git Bash:

```bash
cd desktop-frontend
CARGO_BUILD_JOBS=2 ./cargo-msvc.cmd cargo build --release --locked -p khitmee-desktop
```

Package that already-built executable into the portable zip (use `-SkipBuild` to avoid a second release build):

```powershell
pwsh -NoProfile -File packaging/build-portable-zip.ps1 -SkipBuild
```

The output is `dist/Khitmee-Desktop-win64.zip` plus an extracted staging directory of the same name. `dist/` is gitignored and must never be committed. The packager inspects the executable import table with `dumpbin` and copies only required redistributable runtime DLLs; the Slint software renderer is compiled into the executable and has no renderer/GPU DLL. It stages `khitmee-desktop.exe`, those runtime DLLs, `khitmee.ico`, `README.txt`, `Launch Khitmee Desktop.cmd`, and the optional Start Menu shortcut script. Zip entries are ordinal-sorted with fixed DOS timestamps and no embedded build timestamp, so unchanged inputs produce a deterministic archive. Packaging fails if the zip exceeds the R14.2 budget of 26,437,222 bytes (20.17 MiB baseline + 25%).

`build.rs` embeds the application icon, manifest, and Windows version resource. The resource uses ProductName `Khitmee Desktop`, the Cargo package version, and the invoking checkout's git commit (`KHITMEE_GIT_SHA` may override it for a reproducible build pipeline).

Extract the complete zip folder and run the Start Menu shortcut setup below once for that copy. Then open Khitmee Desktop from Start. On first launch the app opens the interactive sign-in screen. After a successful sign-in it stores the Frappe session in Windows Credential Manager. Later launches validate that session and, when it is still valid, restore the last route and window state without asking again. A second normal launch focuses the existing instance. MCP automation instances are isolated by `SLINT_MCP_PORT`.

`khitmee.env` is optional input for automation/tests only. If an automation harness creates one beside the launcher, the launcher reads its KEY=VALUE lines, but users do not need it and must not treat it as the credential store. Never commit or distribute `khitmee.env`, `dist/`, `target/`, screenshots, or zip files.

The per-user setup runs a hidden warm-up before creating the Start Menu shortcut. Run it from the extracted folder without administrator rights.

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File ".\Install Start Menu Shortcut.ps1"
```

Add `-Remove` to remove the shortcut. You can also launch from the extracted folder with `Launch Khitmee Desktop.cmd` or `khitmee-desktop.exe`. If you skip setup, Windows does its first-execution work during your first interactive launch. The app accepts one Desk route argument such as `khitmee-desktop.exe /app/sales-invoice` or `/app/khitmee-settings`.

Capture deterministic web references (requires the isolated `khitmee-perf` stack or another approved test site):

```bash
cd perf-suite/browser && pnpm install --frozen-lockfile --ignore-scripts
node desktop-frontend/tools/capture_reference.mjs \
  --base-url http://127.0.0.1:18086 \
  --routes /khitmee_sales,/khitmee_transfer
```

Capture native evidence and compare it:

```bash
node desktop-frontend/tools/capture_native_mcp.mjs --port 49272 --screen sales-voucher
python desktop-frontend/tools/verify.py --screen sales-voucher --screen item-search --screen invoice-list
```

`verify.py` exits nonzero when evidence is missing or incomparable. It must never be edited to treat missing ERPNext, visual, accessibility, keyboard, business or performance evidence as success.

### One-to-one state verification contract

Evidence is state-based. The initial capture lives directly under `evidence/web-reference/<route-or-screen>/` and `evidence/native/<screen>/`; interaction states live in lowercase child directories such as `search-results/` or `draft-line-added/`. Both sides must contain the same state directories.

Reference captures accept deterministic replay actions. Replaying from a fresh page is intentional: actions must include the full path from the initial state.

```bash
node desktop-frontend/tools/capture_reference.mjs   --base-url http://127.0.0.1:18086   --routes /khitmee_sales   --state search-results   --actions '[{"type":"fill","selector":"#item-search","value":"paracetamol"},{"type":"wait","ms":300}]'
```

Native captures use the same state name and semantic action sequence, driven through Slint MCP rather than browser automation:

```bash
node desktop-frontend/tools/capture_native_mcp.mjs   --port 49272 --screen sales-voucher --state search-results   --actions '[{"type":"reset"},{"type":"fill","elementId":"item-search","value":"paracetamol"},{"type":"wait","ms":300}]'
```

The verifier compares screenshot bytes/pixels, dimensions, differing-pixel ratio/bounds, regional differences, mean SSIM and mean absolute color delta; visible-control identity, role, label/text, accessibility state, geometry, disabled/expanded/value state, exposed component style; behavioral keyboard outcomes; ERPNext business outcomes; and performance evidence. Exact screenshot matching remains the default same-renderer visual gate. Cross-renderer browser/native states may explicitly opt into `cross-renderer-perceptual` acceptance in `registry/screens.json` because browser and native font rasterization cannot be byte-identical; that mode still fails missing dimensions, structural/layout regressions and color/typography/geometry mismatches, while exact pixel metrics remain in the report. Missing evidence, empty structured evidence, unmatched states, mismatched dimensions, or missing behavioral keyboard results are failures.

Harness self-tests use synthetic evidence and must pass after every verifier change:

```bash
python desktop-frontend/tools/test_verify.py
```

## Concurrent-agent ownership model

Screen agents own only their screen slice under `owner_scope`; shared edits belong to the narrower shared-component scopes recorded in `registry/screens.json`:

- catalog storage/search: `desktop-frontend/crates/khitmee-catalog`
- migration registry primitives: `desktop-frontend/crates/migration-core`
- verification harnesses: `desktop-frontend/tools`
- design tokens/widgets: `crates/khitmee-desktop/ui/theme.slint` and `crates/khitmee-desktop/ui/design-system.slint`

A screen may move to `verified` only after all evidence kinds exist. Shared-component changes require rerun of every `regression-locked` screen.

## Current honesty boundary

The current implementation is a qualified pilot slice, not mass migration. Live isolated-ERP evidence exists for the documented counter journeys, but fixture-only rendering does not prove parity, printing is dry-run companion evidence, and production hardware/performance qualification remains open.
