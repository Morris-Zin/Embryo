# Web Desk oracle: Dashboard, Kanban, Calendar, Print

Observed 2026-12-02 with Playwright (Microsoft Edge, channel `msedge`) against
`http://127.0.0.1:18086` (Frappe / ERPNext 16), user from the untracked `khitmee.env`.
Screenshots stay outside the repo. Behaviour that needs data the bench does not have (Task, Event
and Kanban cards are all empty) was observed by **mocking the read responses inside the browser**
and intercepting the write call; nothing was written to the site.

## Environment notes

* `/app/...` answers `301` to `/desk/...`.
* The 2 GiB stack admits one general request at a time (nginx `limit_conn ... 1`), so parallel
  calls get `429`. The oracle script serialises and retries requests.
* Global Defaults currency is `INR` (the web dashboard shows `₹`); the only company,
  "Khit Me Distribution", uses `USD`. Native formats through `crate::format`, which resolves the
  company currency (`$`). Print output comes from the server and shows `$` on both.
* The user has **no default company**, so the web's dynamic number-card filter
  `frappe.defaults.get_user_default("Company")` evaluates to `""` and the card reads `0.00`.
  `frappe.defaults.get_user_default` is not whitelisted over HTTP, and Global Defaults *does* name a
  company, so native reads `user.defaults` and `current_fiscal_year` from the boot payload exactly
  as the web does.

## 1. Dashboard (`/desk/sales-invoice/view/dashboard`)

Layout (1366x768): page head "Sales Invoice Dashboard"; right side "Dashboard View" switcher,
refresh, "..." menu. Number cards in a three-column grid (label muted, large value, optional
"x % since last month" line). Charts in a two-column grid: title, "Last synced just now", filter /
timespan ("Last Year") / interval ("Monthly") / "..." controls, blue bars, y ticks `0 .. 3.5 M` in
500 K steps with currency symbol, x labels every other month with the year on January, hover
tooltip.

Switcher menu: List View, Report View, Dashboard View, Gantt View, Kanban View, Calendar View,
Tree View.

Empty (`/desk/todo/view/dashboard`): icon, "No charts or cards yet",
"Click Customize to add your first widget.", "Customize" button.

Calls:

| Call | Arguments |
| --- | --- |
| `reportview.get_list` Dashboard Chart | `chart_type in [Count, Sum, Group By]`, `document_type`, `is_public=1`, limit 20 |
| `reportview.get_list` Number Card | `document_type`, `is_public=1`, limit 20 |
| `number_card.get_result` | `doc` (whole card), `filters` = `filters_json` + evaluated `dynamic_filters_json` |
| `number_card.get_percentage_difference` | `doc`, `filters`, `result`; only when `show_percentage_stats` |
| `dashboard_chart.get` | `chart_name`, `filters`, `refresh=1` |

Number formatting (widget source): `shorten_number(value, country, 5)` - values with fewer than
five integer digits are not shortened; otherwise `3.05 M` style - then currency formatting when
the aggregated field is a Currency field. Captions: "since yesterday / last week / last month /
last year".

Dynamic filters used by "Total Outgoing Bills": company = user default company;
posting_date `Between` the current fiscal year (fallback: calendar year).

## 2. Kanban (`/desk/task/view/kanban/Task%20Status`)

Bare `/desk/task/view/kanban` opens the first board ("Task Status", `use_kanban_v2=1`, board filter
`is_template = 0`). Page head: board name; board / view switcher, refresh, "...", "+ Add Task".
Second row: standard filters (Subject, Project, Priority), Filter (1), clear, Group, Duplicate.
Columns about 320 px, 12 px gap, grey lane, header = indicator dot + name + count + "+";
horizontal scroll. Archived columns are skipped.

Card: title (wraps), one row per card field (`card_fields` of the board, else `in_list_view` value
fields, max 6, excluding title and column field), empty values show "Set <Label>..." (with icon) or
a dash, Priority as a coloured pill (Low grey, Medium amber, High / Urgent red), footer with
assignee avatar and age ("2 d", from `modified`).

Calls:

| Call | Arguments |
| --- | --- |
| `kanban_board.get_kanban_boards` | `doctype` |
| `client.get` Kanban Board | board definition (columns, `field_name`, `title_field`, card fields) |
| `kanban_board.get_kanban_board_data` | `board_name`, `doctype`, `fields`, `order_by=modified desc`, `filters`, `with_comment_count=1`; reply `columns[name] = {total, cards: {keys, values}}` |
| `kanban_board.get_kanban_column_page` | `column_name`, `kanban_start`, `kanban_page_length` (more cards) |
| **drag to another column** | `frappe.client.set_value` `doctype`, `name`, `fieldname=<board field>`, `value=<column>`; optimistic, rolled back with toast "Could not move <id>" on error |

Clicking a card opens the form.

## 3. Calendar (`/desk/todo/view/calendar/default`, Sales Invoice, Event)

Page head "<DocType> Calendar"; Filter, sort, "Calendar View" switcher, refresh, "...",
"+ Add <DocType>". Toolbar: `<` "December 2026" `>` on the left; "Today" (disabled while today is
visible) and a Month / Week / Day segmented control on the right. Month grid: Sunday first
(`first_day_of_the_week`), six weeks, Sunday column shaded, other-month days muted, today in a dark
square; events are light blue one-line pills with blue text, all of them listed (the row grows).
Week: title "Nov 29 - Dec 5, 2026", headers "Sun 11/29", an "all-day" row, hourly rows opening at
6am, a red "now" line. Day: one column. Footer: "Select or drag across time slots to create a new
event." and "Hide Weekends". Clicking an event opens its form; dragging a slot creates a document.

The field mapping comes from the DocType's calendar script (`__calendar_js` in `getdoctype`):

| DocType | start / end / title | events method |
| --- | --- | --- |
| Event | `starts_on` / `ends_on` / `subject` (`all_day`, `color`) | `frappe.desk.doctype.event.event.get_events` |
| Task | `exp_start_date` / `exp_end_date` / `subject` | `frappe.desk.calendar.get_events` |
| ToDo | `date` / `date` / `description` | `frappe.desk.calendar.get_events` |
| Sales Order | `delivery_date` x2 / `customer_name` | `...sales_order.sales_order.get_events` |

Call: GET with `doctype`, `start`, `end` (visible grid), `filters=[]`, `field_map`.
A DocType without a calendar script (**Sales Invoice**) gets the default `start`/`end` mapping and
the web shows the message "start is not a valid field of Sales Invoice" over an empty grid.

## 4. Print (`/desk/print/Sales Invoice/<latest>`)

Page head: breadcrumb "Sales Invoice / Khit Customer 0006 / Print"; Download PDF, Email, Form,
menu, **Print**. Left panel (about 290 px): "Format" - Print Format, Language, Letter Head;
"Page" - Paper Size, Orientation, print-setting checkboxes. Grey canvas with a white page; bottom
bar "Page 1 of 1 | - 100% + | Fit". ERPNext may first ask for missing company details
("Skip" dismisses it).

Defaults (page source):
* formats = `Standard` + enabled, non-raw Print Formats of the DocType, DocType
  `default_print_format` ("Sales Invoice Classic") first;
* letter head = the document's `letter_head` if enabled, else the default one
  ("Company Letterhead - Grey"); empty means no letter head;
* language = document, format, user.

The preview is **HTML in an iframe**, not a PDF: builder formats use
`GET /printpreview?doctype&name&print_format&_lang&letterhead`, classic formats use
`frappe.www.printview.get_html_and_style`. "Download PDF" opens `download_pdf`; on this bench PDF
generation fails (`502` for the builder format, `503 Server is busy` for Standard), so a PDF-based
preview would be blank here. Native therefore renders the same preview HTML as the web.
"Download PDF" uses the web's endpoint (`print_format_generator.download_pdf` for builder formats)
and shows the server's failure as a banner.

## Native differences and what is deferred

Controls are only drawn when they do something; these need wiring in files other shards own
(see the pull request, "Contract amendment needed") or are not reproduced yet.

* Dashboard: the timespan / interval are shown as text (no dropdowns), no filter or card menus, no
  Customize. A number card opens the DocType list without the card's filters.
* Kanban: no standard-filter row, Group, Duplicate, "+ Add", column "+", assignment or context
  menus. Long columns page with a "Load more" button (the view sends the card name `__more__`
  through `card-moved`; the controller turns it into `get_kanban_column_page`). Mouse drag moves
  cards, so the board pans with the wheel or the scrollbar.
* Calendar: no create by dragging a slot, no "+ Add", filter or sort controls, no "now" line;
  multi-day events repeat per day instead of spanning.
* Print: the page is laid out natively from the preview HTML (text, fields and tables; no letter head
  images, print styles or page breaks); no language, paper or print-setting fields, no Email.
* Bench `429` busy replies are retried briefly by the view requests.
