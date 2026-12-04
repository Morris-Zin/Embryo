# Spec: Khitmee Desktop polish v1

Status: ready for implementation · Owner: Claude (orchestrator) · Workers: Devin SWE-2.1
Base: `feat/frappe-full-desktop` at `7725b239` (Frappe 16 workspace + login fix)
Backend oracle: `khitmee-perf` stack, `http://127.0.0.1:18086`, Frappe 16.60 / ERPNext 16.60.
Credentials: `desktop-frontend/dist/Khitmee-Desktop-win64/khitmee.env` (untracked, **never commit it or print the password**).

## 1. Goal

Make the native Rust + Slint desktop (`desktop-frontend/crates/khitmee-desktop`) feel like a finished
product an ERPNext cashier/accountant can use all day. Every screen must show real ERPNext data or a
clear empty/error state, look consistent, respond instantly to input, and be reachable from every
other screen.

Out of scope: WebView/Electron/Tauri (forbidden), changing the ERPNext server, new ERP features that
Frappe Desk does not have.

## 2. Current state (audited 2026-12-01 on 1920×1080, screenshots via `desktop-frontend/tools/capture_screens.ps1`)

| Screen (`KHITMEE_INITIAL_SCREEN`) | What you see now | Root cause |
| --- | --- | --- |
| `home` (9) | Works since `7725b239`: 23 workspaces, shortcuts, number cards, charts. Numbers unformatted/inconsistent (`35567862.52` vs `14,828`), charts are 6 normalised fake bars with no axis/labels, no icons in sidebar, no collapse. | `normalize_six_bars`, `parse_number_card_value` |
| `login` (8) | Fine but plain. No "connecting…" state, UI freezes during login, errors are raw Frappe JSON. | blocking `reqwest` on UI thread |
| `sales`/`item-search` (0/4) | Warehouse, Customer, Payment selects empty. Scan box renders a dark grey bar over the input; `F2` badge floats above it. "Load more customers" button appears with no list. | no `KHITMEE_ERP_WAREHOUSE` ⇒ no boot data; z-order bug in `CounterScreen` search field |
| `transfer` (1) | Same empty selects. | same |
| `invoice-list` (2) | Real rows, but layout is broken: sidebar labels truncated (`All a…`, `Se…`, `Not…`, `Acc…`, `Buyi…`), `Apps` overlaps `Man…`, header buttons truncated (`Me…`, `Mo…`), filter row overlaps column headers, currency shows `$` instead of MMK. | absolute `x/y` pixel layout copied from a 1180 px web capture; hard-coded `"$ "` in `boot.rs:729`, `counter.rs:489/971/1027/1028` |
| `invoice-detail` (3) | Not checked in audit; must be verified. | — |
| `frappe-list` (5) | Blank: empty sidebar column, no doctype title, no columns, no rows. | `frappe_active_doctype` is `""` when launched directly or before a doctype is picked |
| `frappe-form` (6) | Title `/`, empty body, sidebar panel floating in the middle at a fixed x. | same; fixed-x layout |
| `frappe-tree` (7) | Empty tree, unlabeled buttons. | same |
| `report` (10) | General Ledger filter bar renders, but required filters (Company, From/To date) start empty so nothing runs; Report Builder run failed on Frappe 16 (`add_totals_row`, fixed in `7725b239`). | no defaults from `frappe.defaults` / fiscal year |
| `dashboard` (11) | "No dashboard cards or charts configured for ." | empty doctype |
| `kanban` (12) | "No Kanban boards configured for ." | empty doctype |
| `calendar` (13) | Month grid renders, no events. | empty doctype |
| `print` (14) | "Print preview failed: DocType  not found"; format chips list *report* print formats; chips overflow off-screen. | empty doctype/doc; format query not filtered by `doc_type` |
| all Frappe screens | Each screen draws its own 57 px dock + 224 px empty grey sidebar; there is no shared top bar, no breadcrumb, no back button, no way to get from list/form/report back to Home except via callbacks that exist only on some screens. Window title is "Khitmee Native Counter". | no app shell; `FrappeShell` draws per-screen chrome |
| global | Every ERP call is synchronous on the Slint UI thread (`reqwest::blocking`, 0 uses of `spawn`/`invoke_from_event_loop`). Start-up takes ~6–9 s with a frozen window; every click that fetches data freezes the UI. | no background runtime |
| global | Two token systems (`Design` in `theme.slint`, `FrappeTokens` in `frappe.slint`) with different greens/blues, font sizes like `13.76px`, radii 6–16 px mixed. | historical pixel-parity work |
| global | `min-width: 1180px; min-height: 760px`; everything below that clips, everything above wastes space. | absolute positioning |

## 3. Product requirements

### R1 App shell and navigation (one chrome for every screen)
1. A single `AppShell` component wraps every Frappe screen (5–14) and the Home workspace (9):
   - **Left sidebar** (collapsible, 240 px ⇄ 56 px icon rail, `Ctrl+B`): workspace list from
     `workspace_sidebar_items` with Lucide-style icons mapped from the Workspace `icon` field
     (fallback: first letter in a tinted circle), active highlight, nested `parent_page` indentation,
     user block at the bottom (avatar initial, full name, server, Logout).
   - **Top bar** (48 px): back/forward buttons, breadcrumb (`Workspace / DocType / Document`),
     awesomebar (`Ctrl+K`) centred/right, Reload, a sync spinner while any request is in flight.
   - **Content area** fills the rest and scrolls.
2. The counter screens (0–4) keep their full-screen cashier layout but get a top-bar "Desk" button
   (and `Ctrl+Shift+D`) to jump to Home; Home gets a "Sales Counter" entry.
3. Router: `frappe_core/router.rs` owns a typed `Route` enum
   (`Home{workspace}`, `List{doctype}`, `Form{doctype,name}`, `NewForm{doctype}`, `Tree{doctype}`,
   `Report{name}`, `Dashboard{doctype}`, `Kanban{doctype,board}`, `Calendar{doctype}`,
   `Print{doctype,name,format}`, `Counter(screen)`, `Login`) with a history stack.
   `Alt+Left`/`Alt+Right` and mouse back/forward buttons navigate history.
   Every place that calls `app.set_current_screen(n)` goes through `navigate(Route)`.
4. Workspace shortcuts, link cards, number cards, awesomebar results, list rows, link fields,
   report drill-downs all navigate via the router (no dead clicks). Shortcut types:
   DocType→List (or NewForm when label starts "New "), Report→Report, Page→Page placeholder with
   "Not available in desktop yet" empty state, URL→open in system browser.
5. A route never renders with an empty doctype. Launching a doctype screen without context uses a
   default (`Sales Invoice` for list/form/dashboard/calendar/print, `Account` for tree, `Task` or
   first board for kanban) and Print without a document picks the latest submitted doc of that
   doctype. Env overrides `KHITMEE_FRAPPE_DOCTYPE` / `KHITMEE_FRAPPE_DOCUMENT` still win.
6. Window title: `Khitmee ERPNext — <page title>`; minimum size 1024×680; layout must work from
   1024×680 to 2560×1440 with no clipping or overlapping text (use Slint layouts — `HorizontalLayout`,
   `VerticalLayout`, `GridLayout` — not absolute `x/y` except inside leaf widgets).

### R2 Responsiveness: background ERP runtime
1. New module `src/runtime/` with a single worker thread pool (2 threads is enough) that runs
   `ErpClient` calls and posts results back with `slint::invoke_from_event_loop` /
   `Weak<AppWindow>::upgrade_in_event_loop`. No ERP HTTP call may run on the UI thread after this.
2. Every load has three visible states: **loading** (skeleton rows/cards, not a blank screen),
   **loaded**, **error** (inline banner with a human message + Retry). Stale responses for a route the
   user already left are dropped (request generation counter per route).
3. Start-up: window appears in < 500 ms showing the shell with skeletons; login and first workspace
   load happen in the background.
4. Errors: map Frappe `_server_messages` / `exc_type` to one-line messages
   (`AuthenticationError` → "Wrong username or password", `PermissionError` → "You don't have
   permission to …", connection refused → "Can't reach <server>. Is ERPNext running?").
   Never show raw JSON.
5. Session expiry (403/`Guest`) anywhere → toast + route to Login, then return to the original route
   after re-login.

### R3 Design system (one token set, consistent components)
1. Merge `Design` (`theme.slint`) and `FrappeTokens` into one `Theme` global in `ui/theme.slint`
   with semantic tokens: `bg`, `surface`, `surface-muted`, `surface-hover`, `border`,
   `border-strong`, `text`, `text-muted`, `text-subtle`, `primary` (ERPNext blue `#2490ef`-family),
   `primary-soft`, `success`, `warning`, `danger`, `info` (+ `-soft` variants), `focus-ring`.
   Light and dark palettes; `Theme.dark` toggled from the user menu and persisted in the existing
   remembered-server config file.
2. Type scale (Inter): 11 / 12 / 13 / 14 / 16 / 20 / 24 px, weights 400/500/600. Spacing scale
   4 / 8 / 12 / 16 / 24 / 32. Radii 4 / 6 / 8 / 12 / full. No fractional px sizes.
3. `ui/design-system.slint` exports the only primitives screens may use: `Button` (primary,
   secondary, ghost, danger; sm/md; loading state), `IconButton`, `TextInput`, `SearchInput`,
   `Select`, `Checkbox`, `DateInput` (with calendar popover), `LinkInput` (autocomplete), `Badge`
   (status colours matching Frappe indicators: green/orange/red/blue/grey), `Card`, `Table`
   (sticky header, column resize, row hover, row selection, zebra off), `Tabs`, `EmptyState`
   (icon + title + description + action), `Skeleton`, `Spinner`, `Toast` host, `Tooltip`,
   `Modal`. Hover, pressed, focus-visible and disabled states on every interactive primitive.
4. `desktop-frontend/tools/architecture_lint.py` gains a rule: screen files may not declare
   `color:`/`background:` hex literals or `font-size:` literals — tokens only. (Leaf exception list
   allowed but must be explicit.)
5. Icons: bundle a small SVG icon set (Lucide, MIT) under `ui/icons/` for sidebar/workspace icons,
   actions (plus, refresh, filter, sort, search, chevrons, print, download, more, x, check, alert).

### R4 Formatting and locale
1. One formatting module (`src/format.rs`) used by every screen: currency uses the document's
   `currency` field or company default currency (MMK on this site) with its symbol/format from
   `frappe.boot.sysdefaults` / Currency doctype (`number_format`, `smallest_currency_fraction_value`);
   no hard-coded `"$ "` anywhere (`grep -rn '"\$ ' src` must be empty).
2. Number cards: compact display (`35.6M MMK`) with full value in a tooltip; integers with grouping.
3. Dates: system date format from `sysdefaults.date_format`; relative times ("3 h ago") in
   activity/timeline.

### R5 Workspace Home
1. Number cards: label, formatted value, optional % change vs previous period when the card has
   `show_percentage_stats`; click → filtered list.
2. Charts: real Dashboard Chart data via `frappe.desk.doctype.dashboard_chart.dashboard_chart.get`
   rendered as bar/line with x-axis labels, y-axis ticks, hover tooltip value; time-series
   respected; empty state when no data.
3. Shortcuts show count badges (already fetched) and icon; link cards show grouped links with
   hover. Sections follow the Workspace `content` JSON order (header/paragraph/spacer blocks too).
4. Sidebar: icons, collapse, keyboard ↑/↓ + Enter.

### R6 List view
1. Columns from `in_list_view` fields + name + status indicator + modified (relative);
   right-aligned currency/number columns; sticky header; column sort click; page sizes 20/100/500;
   "Load more"; count `20 of 4,921`.
2. Filter bar: standard filters (`in_standard_filter`) as inline inputs, plus "Filter" popover
   (field / operator / value rows) and sort selector; filters encoded in the route so Back restores
   them.
3. Row click → Form; checkbox selection → bulk actions menu (Print, Delete, Export) with confirm.
4. Sidebar in list: "Assigned To", "Created By", "Tags" group-by counts like Frappe
   (`frappe.desk.listview.get_group_by_count`).

### R7 Form view
1. Layout from DocType meta: Tab Break → `Tabs`, Section Break → titled collapsible section,
   Column Break → columns; `depends_on`/`read_only`/`hidden`/`reqd` honoured
   (simple `eval:doc.x` expressions and field-name truthiness).
2. Field widgets per fieldtype: Data, Int, Float, Currency, Percent, Date, Datetime, Time, Select,
   Link (autocomplete via `frappe.desk.search.search_link`), Dynamic Link, Check, Small/Long Text,
   Text Editor (plain text fallback), Table (child grid with add/remove/edit-row modal),
   Read Only, Attach (show filename + open), HTML (strip tags), Button (disabled).
3. Header: title, status badge (Draft/Submitted/Cancelled/Paid/Unpaid…), prev/next doc, actions
   menu (Duplicate, Print, Delete, Cancel/Amend), primary button state machine
   Save → Submit → (Cancel). Dirty indicator "Not Saved"; `Ctrl+S` saves.
4. Right side panel (assign, attachments, tags, share, created/modified by) collapses below 1280 px.
5. Timeline/comments under the form with real `Comment`/`Version` data.
6. Validation errors from the server shown inline on the field when the message names one.

### R8 Tree view
Account/Cost Center/Item Group/Warehouse trees via `frappe.desk.treeview.get_children`, lazy
expand with chevrons, indent guides, "Show all", node click → form, root picker for Company.

### R9 Reports
1. Required filters prefilled from defaults: Company (`frappe.defaults.get_user_default("Company")`
   or the single company), From/To date = current fiscal year (`erpnext.accounts.utils.get_fiscal_year`)
   or report `filters` defaults from `frappe.desk.query_report.get_script` JS (parse `default:`
   literals where possible). Report auto-runs when required filters are satisfied.
2. Filter controls: `DateInput` with picker, `LinkInput` autocomplete, Select, Check.
3. Results `Table`: column widths from report column `width`, numeric alignment, currency formatting,
   indent levels (`indent` field for GL/P&L/Balance Sheet trees), totals row computed client-side
   when report says `add_total_row`, frozen first column, horizontal scroll.
4. Export CSV/XLSX through the existing exporter, with a "Saved to …" toast + "Open folder".
5. Report Builder (doctype reports) uses the same table; group-by and column picker popovers.

### R10 Dashboard / Kanban / Calendar
1. Dashboard: doctype dashboard charts + number cards via the same chart component as Home.
2. Kanban: board picker, columns from board `columns`, cards with title/status/assignee, drag
   between columns updates the field (existing write path) with optimistic UI + rollback on error.
3. Calendar: events from `frappe.desk.calendar.get_events` (or doctype `calendar` mapping
   `start/end/title` fields), month + week views, event chips colored by status, click → form.

### R11 Print
1. Print formats filtered by `doc_type == doctype` (plus "Standard"); chips become a `Select`.
2. Preview renders the PDF from `frappe.utils.print_format.download_pdf` as page images (existing
   path) with zoom (fit width / 100%) and page navigation; letterhead toggle; Print and Save PDF.

### R12 Sales counter, transfer, invoice list, invoice detail (screens 0–4)
1. Boot data (warehouses, customers, payment modes, print formats) loads in the background from
   ERP after login using the same session as Desk — `KHITMEE_ERP_WAREHOUSE` becomes optional
   (default = POS Profile warehouse or the first warehouse the user can access).
2. Fix the scan/search field: no grey overlay; `F2` hint as a right-side keycap inside the input;
   results dropdown anchored under the input with keyboard navigation and item image/price/stock.
3. Customer select is a searchable `LinkInput` (remove "Load more customers" button).
4. Lines table: editable qty/rate inline, remove-line button, totals right-aligned and formatted.
5. Invoice list adopts R6 list behaviour and the shell; fix all truncated labels and overlaps.
6. Invoice detail: verify it renders and saves; same formatting rules.
7. Keyboard-first: every action reachable without a mouse; shortcuts shown in tooltips.

### R13 Feedback, accessibility, polish details
1. Global toast host (success/error/info, auto-dismiss 4 s, stacked bottom-right).
2. Focus ring visible on all interactive elements; logical Tab order; `accessible-role`/
   `accessible-label` on every interactive element (existing lint can check this).
3. Hover cursor `pointer` on clickable things; text selection allowed in read-only fields.
4. Smooth but short animations (≤ 150 ms) for sidebar collapse, popovers, toasts.
5. App icon in title bar/taskbar (already packaged) and an "About" dialog with version + server.

### R14 Packaging and launch
1. `Launch Khitmee Desktop.cmd` keeps working; `khitmee.env` stays optional and gitignored.
2. Release build still single exe + OpenSSL DLLs; zip size not larger than +25% of today
   (20.17 MB) after adding icons/fonts.
3. Remove the leftover `nul` file and keep `desktop-frontend/dist/` gitignored.

## 4. Non-functional requirements
- Cold start to interactive shell < 500 ms; route change paint < 100 ms (data may stream in later).
- Memory < 200 MB working set after browsing 10 screens.
- No panic on any HTTP error, non-JSON body or missing field (fuzz parsers with odd payloads in
  unit tests).
- `cargo test --locked` and `python desktop-frontend/tools/architecture_lint.py` stay green;
  `python desktop-frontend/tools/test_verify.py` and `packaging/test_packaging.py` stay green.
- No new dependency without a one-line justification in the PR body. No WebView.

## 5. Delivery plan (shards)

Each shard = one branch off the integration branch `feat/desktop-polish` (created from
`feat/frappe-full-desktop`), one PR into `feat/desktop-polish`. Workers own only the files listed;
touching other files requires a note in the PR body explaining why (minimal edits only).

### Wave 1 (foundation — run in parallel)
| Shard | Requirements | Owns |
| --- | --- | --- |
| **P1 design-system** | R3, R13.1, icons | `ui/theme.slint`, `ui/design-system.slint`, `ui/icons/**`, `tools/architecture_lint.py` (new rule in warn mode until Wave 3) |
| **P2 runtime** | R2 (+ error mapping in `khitmee-erp`) | `src/runtime/**` (new), `khitmee-erp/src/lib.rs` error mapping, `src/main.rs` wiring, `frappe_workspace/controller.rs` login/sidebar/page converted to async |
| **P3 shell-router** | R1, R14.3 | `src/frappe_core/router.rs`, new `ui/shell.slint`, `ui/app.slint` (`AppWindow` root only, not `CounterScreen`/`InvoiceScreen`), `frappe_core/integration.rs` navigation callbacks, default doctype contexts |
| **P4 format** | R4 | new `src/format.rs`, replace `"$ "` call sites in `boot.rs`/`counter.rs`, number-card formatting in `khitmee-erp/src/workspace.rs` |

### Wave 2 (screens — after Wave 1 merges; adopt shell + design system + runtime)
| Shard | Requirements | Owns |
| --- | --- | --- |
| **P5 home-workspace** | R5, login visuals | `ui/frappe_workspace.slint`, `src/frappe_workspace/**` |
| **P6 list-tree** | R6, R8 | `ui/frappe.slint` list/tree components, `src/frappe_core/list.rs`, `tree.rs` |
| **P7 form** | R7 | `ui/frappe.slint` form component (+ new `ui/frappe_form.slint` if split), `src/frappe_core/form.rs`, `src/frappe_write/**`, `ui/frappe_dialogs.slint` |
| **P8 reports** | R9 | `ui/frappe_report.slint`, `src/frappe_report/**`, `khitmee-erp/src/report.rs` |
| **P9 views-print** | R10, R11 | `ui/frappe_views.slint`, `src/frappe_views/**`, `khitmee-erp/src/views.rs` |
| **P10 counter** | R12 | `CounterScreen`/`InvoiceScreen`/`InvoiceDetailScreen` in `ui/app.slint` (may split into `ui/counter.slint`, `ui/invoice.slint`), `src/frappe_core/counter.rs`, `boot.rs` |

### Wave 3 (hardening)
| Shard | Work |
| --- | --- |
| **P11 qa-sweep** | Run `capture_screens.ps1` at 1024×680, 1366×768, 1920×1080, light + dark; fix clipping/overlap; flip lint rule to error; perf numbers from §4 recorded in PR. |
| **P12 packaging** | R14, rebuild portable zip, update `dist` README, smoke-launch from zip. |

## 6. Definition of done for every shard
1. `cd desktop-frontend && ./cargo-msvc.cmd cargo build --release -p khitmee-desktop` succeeds
   (Git Bash) with no new warnings in owned files.
2. `./cargo-msvc.cmd cargo test --locked` passes; new logic has unit tests (parsers, formatting,
   router, state machines). Network-dependent tests are `#[ignore]` unless they target 18086.
3. `python desktop-frontend/tools/architecture_lint.py` passes.
4. Screenshots of every touched screen captured with
   `pwsh desktop-frontend/tools/capture_screens.ps1 -OutDir <scratch> -Screens <...>` against
   `http://127.0.0.1:18086`, and the PR body lists what each screen shows (no blank areas, no
   truncated labels, real data or a deliberate empty state). Do not commit screenshots.
5. Commit + push after every meaningful step; on retry resume from the existing remote branch.
6. Never commit `khitmee.env`, passwords, `dist/`, `target/` or screenshots.

## 7. Acceptance (whole spec)
- All 14 screens launched via `KHITMEE_INITIAL_SCREEN` show real data from 18086 or an intentional
  empty state, inside the shared shell, with no clipped/overlapping text at 1024×680 and 1920×1080.
- Home → workspace → shortcut → list → row → form → Print → Back ×3 returns to Home with state kept.
- UI never freezes > 100 ms during any network call (verified by moving the window / hovering
  while a report loads).
- No `"$ "` currency literals; MMK shown on this site.
- Wrong password shows "Wrong username or password" on the login screen.
