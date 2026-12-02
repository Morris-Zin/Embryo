# Spec: Khitmee Desktop app layer v1 ("an app, not a Desk viewer")

Status: ready for implementation · Owner: Claude (orchestrator) · Workers: Devin SWE-2.1
Builds on: `docs/specs/desktop-polish-v1.md` (Wave 1–2: shell, router, runtime, design system,
screen polish). Integration branch: `feat/desktop-polish`. Same Definition of Done (§6 there).

## 1. Problem (owner feedback 2026-12-02)

> "It does not feel like an app but rather a UI framework — it just shows screens, not the app."

Polish v1 makes each screen correct and pretty, but the product is still a **metadata browser**:

| Symptom | Cause |
| --- | --- |
| The sidebar is 23 generic ERPNext modules (Build, Flow, Website, CRM, Quality, Automation…). Nothing says "Khit Me Distribution" or "your shop". | Navigation = Frappe `Workspace` list verbatim. No product information architecture. |
| Home is ERPNext's "Home" workspace: shortcuts like "New Journal Entry", 15 number cards, most showing `0`. | No business-specific landing page. |
| Two products glued together: the cashier counter (own header, own colours, full screen) and the Desk (shell). A "Desk" button flips between them. | Counter was built separately (screens 0–4) and never joined the shell. |
| The app is started via a `.cmd` + `khitmee.env` with a plaintext password and `KHITMEE_INITIAL_SCREEN`. It forgets where you were and the window size. | No app lifecycle: no saved session, settings, restore, single instance. |
| Nothing happens unless you click: no notifications, no "saved" toasts, no connection status, no recent documents, no command palette. | No app-level services above the screens. |
| Screens don't lead anywhere: a metric doesn't open the filtered list, finishing a sale doesn't offer print/next sale, a list has no "what to do next". | Screens are wired to data, not to tasks. |
| Screen swaps are instant cuts; no loading or transition feedback. | No motion/feedback layer. |

## 2. Users and jobs

- **Cashier / shop staff** (most hours): sell fast, look up item price/stock, take returns, transfer
  stock between shop and warehouse, print receipts.
- **Owner / manager**: "how did we do today?" — sales, profit, cash vs credit, low stock, unpaid
  invoices, per shop; drill into anything.
- **Accountant**: invoices, payments, GL / P&L / stock reports, full ERPNext Desk when needed.

Role detection: from the session user's roles (`frappe.boot.user.roles` / `frappe.client.get_list`
on `Has Role`): `Accounts User/Manager` → accountant, `Sales User` without accounts → cashier,
`System Manager` → owner/all.

## 3. Requirements

### A1 Khitmee information architecture + "Today"
1. Primary sidebar (above everything else), icons from `ui/icons/`:
   **Today · Sell · Stock · Invoices · Customers · Items · Reports**, then a collapsible
   **"All modules (ERPNext)"** group containing the existing 23 workspaces. Cashier role sees
   Today/Sell/Stock/Invoices/Items; accountant/owner see all.
   - Sell → the counter (route `Counter(0)`), Stock → Stock Entry/transfer screen + Stock Balance,
     Invoices → Sales Invoice list, Customers → Customer list, Items → Item list with price/stock
     columns, Reports → curated report hub (A1.3).
2. **Today** page is the default landing route (replaces ERPNext Home as default; Home stays
   reachable under All modules). Content, all live from 18086, per selected shop/company:
   - KPI row: Today's sales (count + total), gross profit today (khitmee_ops Daily Profit Summary
     where available, else ERPNext Gross Profit for today), cash vs credit split, returns today.
     Each KPI has a delta vs yesterday and drills into the filtered list/report.
   - "Needs attention": unpaid overdue invoices, items below reorder level / negative stock,
     pending (draft) stock transfers, failed scheduled jobs / error logs (owner only).
   - Recent invoices (last 10) with status badges → form.
   - Quick actions: New sale (F2), Stock transfer, New customer, Receive payment.
   - Sales last 7/30 days chart with real axis labels.
3. **Reports hub**: curated cards — Daily Sales, Gross Profit, Daily Profit Summary, Stock Balance,
   Accounts Receivable, General Ledger, P&L — plus "All reports" search.
4. Company/shop switcher in the top bar (Company + default warehouse), persisted.

### A2 App lifecycle and settings
1. First run: sign-in screen with server URL + user + password; on success store the **session**
   (sid cookie / API key pair) in Windows Credential Manager (`keyring` crate — justify in PR) and
   never require `khitmee.env`. Next launches open straight into the app; expired session →
   sign-in sheet over the current route, which is restored after login.
   `khitmee.env` stays supported for automation/tests only.
2. Restore last route, window size/position/maximized, sidebar collapsed state, theme.
3. Single instance: a second launch focuses the existing window.
4. Splash/connecting state at startup (brand mark + "Connecting to <server>…") instead of an empty
   frame; offline → friendly retry screen.
5. Settings page (route `Settings`): server, signed-in user + sign out, theme (light/dark/system),
   default company/shop/warehouse, receipt printer + print format, language (en/my placeholder),
   About (version, build, server version from `frappe.utils.change_log`).

### A3 Global app services
1. Command palette `Ctrl+K`: navigate (sidebar entries, workspaces, doctypes, reports), actions
   (New sale, New customer, Toggle theme, Sign out) and document search (`frappe.desk.search`),
   keyboard-first, recent entries first.
2. Toasts wired through the `ToastHost` primitive for every save/submit/cancel/delete/export and
   for errors (with "Details").
3. Notifications bell: `Notification Log` for the user (unread count badge, mark read, click →
   document). Poll every 60 s in the background runtime.
4. Connection/sync indicator in the top bar: spinner while requests are in flight, red dot +
   "Reconnect" when the server is unreachable.
5. Recent documents (last 20 opened) and pinned items, shown in the palette and on Today.

### A4 One product: counter inside the shell
1. Counter screens (0–4) render inside `AppShell` like every other route; the sidebar can collapse
   to the icon rail, and **Focus mode** (`F11`) hides chrome for the cashier.
2. Same tokens/components as the rest (no separate green theme), same top bar.
3. After a successful sale: toast "Sale ACC-SINV-… saved" with **Print**, **Open**, **New sale**;
   the counter resets ready for the next scan.
4. Remove the "Desk" toggle button (navigation is the sidebar now).

### A5 Connected flows and motion
1. Every number card, chart bar, KPI and report link drills down to a filtered list/report/form.
2. Every list/empty state offers the next action (e.g. "No unpaid invoices 🎉" / "New invoice").
3. Route transitions: 120–150 ms fade/slide of the content area; skeletons while loading; button
   press states; sidebar collapse animation.
4. Window/taskbar identity: proper app icon, title `Khitmee — <page>`, remembers geometry.

## 4. Shards (run after/alongside polish Wave 2; same rules: commit+push every step)
| Shard | Requirements | Owns |
| --- | --- | --- |
| **A1 today-ia** | A1 | new `ui/today.slint`, new `src/today/**`, sidebar entries in `ui/shell.slint` + `src/frappe_core/router.rs` (new `Route::Today`, `Route::ReportsHub`), role detection in `khitmee-erp` |
| **A2 lifecycle** | A2 | new `src/app_state/**` (session store, window state, settings), `ui/settings.slint`, `main.rs` startup, splash |
| **A3 services** | A3 | new `src/services/**` (toasts, notifications, recents, connectivity), command palette `ui/palette.slint`, top-bar indicators in `ui/shell.slint` |
| **A4 counter-in-shell** | A4 | counter screens wiring into `AppShell` (after P10 merges) |
| **A5 flows-motion** | A5 | drill-down wiring across screens + transitions (last, after A1–A4) |

Order: A1 and A2 first (independent), A3 next, A4 after P10, A5 last; P11 QA sweep runs after all.

## 5. Acceptance
- Cold launch with no `khitmee.env` and a saved session opens on **Today** with live numbers for
  Khit Me Distribution in < 2 s (shell paints < 500 ms, data streams in).
- A cashier can sell, print, and start the next sale without touching the mouse or leaving the app
  chrome; the owner can go Today → "Unpaid invoices" → invoice → payment in ≤ 3 clicks.
- Closing and reopening the app returns to the same route, window size and theme.
- Generic ERPNext modules are still reachable under "All modules".
