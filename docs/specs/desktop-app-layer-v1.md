# Spec: Khitmee Desktop app layer v1 ("an app, not a Desk viewer")

Status: ready for implementation · Owner: Claude (orchestrator) · Workers: Devin SWE-2.1
Builds on: `docs/specs/desktop-polish-v1.md` (Wave 1–2: shell, router, runtime, design system,
screen polish). Integration branch: `feat/desktop-polish`. Same Definition of Done (§6 there),
plus the verification and performance gates in §5–§6 below.

## 1. Problem (owner feedback 2026-12-02)

> "It does not feel like an app but rather a UI framework — it just shows screens, not the app."
> "This port should be extremely fast, low memory and low CPU compared to the already-done web
> frontend." "It should behave like ERPNext web — navigation etc." "Use the verification kernel
> and autoloop; verification should use SSIM and such."

So the target is **ERPNext Desk behaviour, natively, at a fraction of the browser's cost**, proven by
the verification kernel against the live web Desk as oracle — not a re-imagined product.

| Symptom today | Cause |
| --- | --- |
| Screens appear as isolated views; flows that work in the browser (row → form → back keeps list scroll/filters, link field → linked doc, breadcrumb → list, Ctrl+S, reload keeps route) are partial or missing. | Router exists, but Desk's navigation semantics (route grammar, history, per-view user settings, keyboard map) are not replicated. |
| Two products: cashier counter (own header/colours) and Desk (shell), joined by a "Desk" button. | Counter predates the shell; in the web it is just another page (`/app/khitmee-sales` style route) inside Desk. |
| Started from a `.cmd` + `khitmee.env` with a plaintext password and `KHITMEE_INITIAL_SCREEN`; forgets route and window. | No session persistence; the browser keeps `sid` and the URL, we keep nothing. |
| No toasts, no "Not Saved", no progress bar, no realtime, no notifications. | Desk's global services (`frappe.show_alert`, progress, notifications, freeze) not mirrored. |
| 243 MB private memory at idle on Home; whole-window redraws. | No budgets, no measurement against the web. |

## 2. Requirements

### A1 Navigation parity with ERPNext web Desk (the oracle is the browser)
1. **Route grammar = Desk URLs.** `Route` round-trips to/from Frappe paths:
   `/app` (default workspace), `/app/<workspace-slug>`, `/app/<doctype-slug>` (list),
   `/app/<doctype-slug>/view/report|kanban|calendar|dashboard|tree`, `/app/<doctype-slug>/<name>`,
   `/app/<doctype-slug>/new`, `/app/query-report/<name>`, `/app/print/<doctype>/<name>`,
   `/app/<page>` (custom pages such as the Khitmee sales counter). Slug rules = `frappe.router.slug`.
   Unit + property tests: `parse(format(r)) == r` for all routes.
2. **Landing like web:** `/app` → the user's default workspace exactly as the web resolves it
   (`frappe.boot` default workspace / last workspace), not a custom page.
3. **History like a browser tab:** back/forward (Alt+←/→, mouse X1/X2) restores the previous view
   *with its state* — list filters, sort, page length, scroll position, selected tab in a form.
4. **Per-user view settings like web:** list filters/sort/columns/page length are read from and
   written to `__UserSettings` (`frappe.model.user_settings`) so web and desktop share them.
5. **Same click targets as web:** breadcrumb segments, list row → form, link field value → linked
   form, "Open" in awesomebar, number card → filtered list (card's `filters_json`), shortcut →
   target with its `stats_filter`, report link → report with its filters, sidebar item → workspace.
6. **Keyboard map = Desk:** `Ctrl+S` save, `Ctrl+B` new doc of current doctype, `Ctrl+G` /`Ctrl+K`
   awesomebar, `Ctrl+Shift+R` reload view, `Esc` closes dialog, `Alt+←/→` history,
   `Ctrl+Up/Down` prev/next doc in form, `?` shortcut help — matching `frappe.ui.keys`.
7. **Counter is a Desk page**, not a separate product: route `/app/<khitmee page>` inside the shell,
   same top bar/sidebar (collapsible), `F11` focus mode for cashiers; the "Desk" toggle goes away.

### A2 Lifecycle like a browser session
1. Sign in once; persist the Frappe `sid` session (Windows Credential Manager via `keyring` —
   justify the dependency in the PR) with the same expiry semantics as the web cookie. Expired
   session → sign-in sheet over the current route; after login the route is restored (like web's
   `/login?redirect-to=`). `khitmee.env` stays for automation/tests only.
2. Reopen restores the last route (like a restored browser tab), window geometry, sidebar state,
   theme. Single instance: a second launch focuses the existing window (and can take a route arg,
   e.g. `khitmee-desktop.exe /app/sales-invoice/ACC-SINV-…`).
3. Splash/"Connecting to <server>…" while the session is validated; offline → retry screen.
4. Settings (route `/app/khitmee-settings` local page): server, user, sign out, theme, default
   printer/print format, About (app version, server versions from `frappe.utils.change_log`).

### A3 Desk global services
1. `frappe.show_alert` equivalent toasts for save/submit/cancel/delete/export/errors.
2. Freeze/progress: top progress bar while requests are in flight (like Desk's), "Not Saved"
   indicator, confirm dialogs identical in wording to Desk.
3. Notifications dropdown from `Notification Log` (unread badge, mark read, click → doc); polled
   in the background runtime every 60 s (no websocket required in v1).
4. Awesomebar parity: same result groups and ordering as web for the same query
   (`frappe.desk.search.search_link` / recent / doctypes / reports / workspaces).
5. Connection indicator + reconnect.

## 3. Performance — must beat the web Desk by a wide margin (P)

Measured on the same machine against the same 18086 site, same user, same flow, browser =
Chromium/Edge (all renderer + GPU + browser processes of the profile summed), native =
`khitmee-desktop.exe` process tree.

| Metric | Native budget (absolute) | Native vs web (ratio) |
| --- | --- | --- |
| Cold start → shell painted | ≤ 400 ms | — |
| Cold start → Home data visible | ≤ 1.5 s | ≤ 0.5× web `/app` load |
| Route change → first paint (list/form/report from cache) | p95 ≤ 50 ms | ≤ 0.25× web |
| Route change → data visible (network) | p95 ≤ server time + 30 ms | ≤ 0.5× web |
| Private memory, idle on Home after 1 min | ≤ 90 MB | ≤ 0.25× web |
| Private memory after the 20-route journey (§5) | ≤ 140 MB, no growth > 5 MB on a 2nd identical journey | ≤ 0.25× web |
| CPU, idle 60 s | ≤ 0.2 % of one core avg (no animation timers when idle) | ≤ 0.2× web |
| CPU time for the 20-route journey | — | ≤ 0.3× web |
| Input latency (keypress → glyph painted) | p95 ≤ 16 ms | — |

Engineering levers the shards must use: render only on change (no 30 ms polling timers when idle —
replace the async pump timer with `slint::invoke_from_event_loop`), virtualized list/report rows
(`ListView` models, never materialize > visible + overscan rows), shared `reqwest` client with
connection reuse and gzip, response caches keyed by route (stale-while-revalidate), DocType meta
cache on disk, release profile `lto = "fat"`, `codegen-units = 1`, `panic = "abort"`, software
renderer vs femtovg/skia chosen by measurement (record both).

## 4. Shards

| Shard | Requirements | Owns |
| --- | --- | --- |
| **A1 nav-parity** | A1.1–A1.6 | `src/frappe_core/router.rs` (route grammar), history state snapshots, `__UserSettings` client in `khitmee-erp`, keyboard map |
| **A1c counter-page** | A1.7 (after P10 merges) | counter screens wired as a Desk page inside `AppShell` |
| **A2 lifecycle** | A2 | new `src/app_state/**` (session store, window state, single instance, settings page), `main.rs` startup, splash |
| **A3 services** | A3 | new `src/services/**` (toasts, progress, notifications, connectivity), awesomebar parity |
| **PF perf** | §3 | perf harness + optimizations (idle CPU, virtualization, caches, release profile) |
| **V1 desktop-pack** | §5 | `tools/verify/packs/desktop/**`, `tools/verify/adapters/desktop*`, `desktop-frontend/tools/` oracle capture glue |

Order: V1 + PF harness first (they define "done"), then A1/A2/A3 in parallel, A1c after P10.

## 5. Verification — kernel pack `desktop` (ADR-0011 kernel, web Desk as oracle)

A new pack `tools/verify/packs/desktop/` registers laws run by `python tools/verify` with the
standard tiers (EDIT/PR/NIGHTLY). Worlds: `DesktopWorld` drives the native app through the
existing Slint MCP/automation harness (`desktop-frontend/tools/capture_native_mcp.mjs`,
`capture_native_states.py`); `WebDeskWorld` drives Chromium on the same site via Playwright
(`capture_reference.mjs`, `differential_journey.mjs`). Both start from the same seeded bench
(`khitmee-perf`, 18086, lease `khitmee-perf`).

Laws (each fails closed and must prove non-vacuity with a synthetic-regression fixture):

| Law id | Kind | Statement |
| --- | --- | --- |
| `desktop.route_roundtrip` | property | For generated routes, `parse(format(r)) == r` and native route ↔ web URL agree. |
| `desktop.nav_differential` | differential | For a generated click/key sequence over the Desk graph (sidebar, breadcrumb, row, link, back/forward, Ctrl+B/S), web and native reach the same route, breadcrumb, title and selected item after every step. |
| `desktop.visual_ssim` | differential | Per route × {1366×768, 1920×1080}: blurred mean **SSIM ≥ threshold** between web and native screenshots of the content region, threshold calibrated per route from the web-vs-web noise floor (two captures) minus a fixed margin; failing regions reported as heat-map boxes. Exact-pixel metrics still reported. |
| `desktop.data_parity` | differential | Visible list/report/form values (after locale formatting) equal the web's rendered values for the same route and user settings. |
| `desktop.user_settings_shared` | differential | Filters/sort set in native appear in web (and vice-versa) via `__UserSettings`. |
| `desktop.a11y_tree` | property | Every interactive element has role + label; tab order covers all actions (existing control-identity comparison in `desktop-frontend/tools/verify.py`). |
| `desktop.perf_budget` | metamorphic | §3 absolute budgets hold, and native/web ratios hold on the same journey; a second identical journey must not grow memory > 5 MB (leak check). |
| `desktop.idle_quiet` | property | 60 s idle: no repaints, CPU ≤ budget, no network except the notification poll. |

Kernel rules apply: frozen required-ID set per tier, coverage classes (every route kind, both
themes, both sizes), counterexamples persisted as fixtures, replay command, no weakening of a law
without the `allow-rule-edit` gate. Every confirmed defect → regression fixture + autoloop lesson
(`record-lesson`) + static rule when mechanically detectable (e.g. "no `Timer` with
`TimerMode::Repeated` outside `src/services/`", "no `\"$ \"` literal").

## 6. Autoloop

This work is meant to run as an enrolled `/autoloop` run (goal: "Native Desk parity with ERPNext
web at ≤ 25 % of its memory/CPU, proven by the desktop verification pack"). The skill's hard opt-in
guard requires the owner to start it with `/autoloop`; until then Claude uses only the lesson/rule
mechanisms (as for the kernel build) and the shard gates are: `cargo test --locked`,
`architecture_lint.py`, `python tools/verify run --tier edit --pack verify.packs.desktop` (check the exact pack argument form used for `erpnext` in CI), perf harness at PR tier.

## 7. Acceptance
- `python tools/verify run --tier pr --pack <desktop pack>` is green on the bench, non-vacuous, with SSIM laws
  covering every route kind in both sizes and both themes.
- §3 budgets and ratios hold and are recorded in the PR (native and web numbers side by side).
- A user who knows ERPNext web can use the desktop without instruction: same routes, same clicks,
  same shortcuts, same saved list settings, and it opens where they left off.
