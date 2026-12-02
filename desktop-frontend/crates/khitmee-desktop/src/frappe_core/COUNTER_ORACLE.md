# Sales counter / stock transfer: web oracle

Observed 2026-12-02 on `http://127.0.0.1:18086` with Playwright (Edge, `msedge`, 1366×768 and
1920×1080), logged in through `POST /api/method/login`. Read-only: the only requests were `GET`;
no voucher was submitted. Source: `apps/khitmee_ops/khitmee_ops/www/khitmee_{sales,transfer}.html`,
`public/js/counter_core.js`, `public/css/counter.css`.

## Routes (correction to the brief)

| URL | Result on the live site |
| --- | --- |
| `/khitmee_sales`, `/khitmee_transfer` | The counter pages. **Standalone website pages** (`www/`), no Desk bundle, no Desk navbar or sidebar. |
| `/khitmee-sales` | 404 "Page not found". |
| `/app/khitmee-sales` → `/desk/khitmee-sales` | Desk shows "Page khitmee-sales not found". |
| `Page` records matching `%khitmee%` | none. |

So the web has **no** Desk page for the counter. Hosting the counter inside the native Desk shell
at `/app/khitmee-sales` is a product requirement (`desktop-app-layer-v1.md` A1.7), not observed web
behaviour. Everything *inside* the page below is the oracle.

## Page structure

1. Page head: eyebrow "KHITMEE OPS", title "Sales Counter" / "Stock Transfer", and on the right a
   two-item pill nav "Sales | Transfer" (current one raised). No other header actions.
2. Row 1, two panels (≈0.9fr / 1.4fr; one column below 52rem):
   - **Sale details**, two-column field grid: Shop warehouse (select) · Customer (filter input,
     select, "Load more customers") · Payment mode (select) · Print format (radios
     "Voucher 80mm" (default) / "Canon A4").
   - **Transfer details**: Source warehouse · Target warehouse ("Choose target warehouse") ·
     Transfer mode (Direct transfer / Dispatch to transit / Receive from transit) · Outgoing stock
     entry (disabled unless receive mode; placeholder "Required in receive mode") · Print format.
   - **Scan or search**: label "Barcode / item search" + `F2` keycap, input
     "Scan barcode or type item name…". Nothing else in the panel (no help text).
3. **Lines** panel: heading "Lines" with "Clear" on the right; columns ITEM (code bold, name muted) ·
   QTY (− input +) · UOM · RATE (right, read-only) · AMOUNT (right, read-only) · remove "×".
4. Fixed footer: "Total qty N" and "Subtotal 0.00" (transfer: "Total N") on the left, status
   message centred (error = red, success = green), "Submit & Print `F9`" on the right.

## Behaviour

| Action | Web behaviour |
| --- | --- |
| Load | `get_counter_context?mode=…`; warehouse = `default_warehouse` else first; customer = "Choose customer"; payment = "No payment / credit"; focus on item search; status "Ready. Scan a barcode or press F2 to search." (success). |
| Submit button | Disabled while there are no lines; `F9` still runs submit and reports why. |
| Type in search | 100 ms debounce → `khitmee_ops.api.search.search_items(q, warehouse, price_list, customer, limit=10, include_rates)`. Old results vanish on every keystroke. |
| Result row | Item code bold + name below; right: "Stock 17,702" over rate "38.09" (transfer: "—"). First row active. |
| ↓ / ↑ | Wrap around the results. |
| Enter | Resolve the current text, add the active result. No match: nothing happens, text stays. |
| Click result | Adds it. |
| Add item | Existing code → qty + 1; else new line at the end, qty 1. Search cleared, results hidden, focus back on search. |
| − / + | ±1; reaching 0 removes the line. Typed qty applies on change; 0 removes. |
| Clear | Removes all lines, focus search. |
| Esc | Hides results. |
| F2 | Focus and select the search text. |
| Customer filter | 250 ms debounce → `search_customers(query, start=0)`; the select is refilled and, with nothing chosen before, shows the first match. "Load more customers" pages while `has_more`. |
| Mode tabs | Navigate to the other page (fresh page: lines, selections reset). |
| Transfer mode | Outgoing stock entry enabled only for "Receive from transit". |

## Submit flow

Validation order: "Add at least one item before submitting." → sales: "Choose a shop warehouse." →
"Choose a customer." → "Price list is not configured."; transfer: "Choose a source warehouse." →
"Choose a target warehouse." → "Source and target warehouses must be different." →
"Enter the outgoing stock entry to receive.".
Then status "Submitting voucher…" → POST `khitmee_ops.api.vouchers.submit_sale|submit_transfer`
with a `client_voucher_id` that is kept until success → "Submitted NAME. Printing…" → print
companion → "Submitted NAME and sent to printer." (or the dry-run / fallback note) → lines reset,
focus search. Printing failure keeps the lines: "Voucher NAME posted. Printing failed. Press
Submit to retry printing.".

## Money formatting

The web counter prints bare numbers with two decimals and grouping (`82.44`). The site defaults are
`Global Defaults.default_currency = USD`, company "Khit Me Distribution" = USD, `Currency USD`:
symbol `$`, `#,###.##`, symbol on the left. Per the owner's report the native totals must carry the
site/company currency (never a literal), so native renders money through
`format::format_currency` → `$ 82.44`. `frappe.boot.sysdefaults.currency` is `INR` on this site and
is **not** what money fields use.

## Native mapping and deliberate differences

| Web | Native | Why |
| --- | --- | --- |
| Standalone page | Content inside the Desk shell; F11 hides the shell | `desktop-app-layer-v1.md` A1.7 |
| Bare numbers | Site/company currency (`$ 82.44`) | Owner report: totals showed the wrong currency |
| Server search per keystroke | Local encrypted catalog synced at counter boot | Existing native design; same rows, stock and rates observed |
| Filter input + select + "Load more customers" | One filterable customer field | `desktop-polish-v1.md` R12.3 |
| Rate is read-only | Rate is read-only | Matches web (replaces the earlier editable cell) |
| Status coloured by kind | One muted colour | The shell hands the page plain status text only |
| F2 selects the search text | F2 focuses it | `SearchInput` has no select-all |
