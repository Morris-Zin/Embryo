# Desk services oracle

Observed 2026-12-02 in Playwright Chromium with the Microsoft Edge channel, at
`http://127.0.0.1:18087` on the live v16 Desk. Logged in through
`POST /api/method/login` and observed Home at `/desk/setup/home` at 1280 × 800.
The perf frontend admits one general request at a time and returned HTTP 429
on overlapping startup requests. The successful capture serialized application
requests in the browser and used the installed Frappe source to check behavior
that the current account data did not exercise.

## Alerts and confirmation

`frappe.show_alert` rendered the green “Saved” and red “Could not save” test
messages on the same dark surface (RGB 56, 56, 56), with white 14 px text,
10 px corners, a leading status icon and a close button. Single-line toasts
were 280 × 44 px with an 8 px gap, anchored 20 px from the right and 12 px
from the bottom. The newest appeared at the bottom. Both were present after
3.3 seconds and gone by 7.6 seconds.
`ui/messages.js` sets the default to 7 seconds and maps green/red/orange or
yellow/blue to success/error/warning/info. `ui/components/toast.js` pauses
expiration on hover or focus and starts the full duration again on exit. The
capture invoked the alert API directly with the save text and error text.
The installed form toolbar also has separate “Not Saved” and “Saved” header
states. The “Not Saved” state is orange and follows the dirty flag. A
follow-up browser-only save probe timed out at login before testing the
transition.

`frappe.confirm` displayed “Confirm”, the supplied cancellation question,
then “No” and “Yes” in that order. The dialog was top-centered, about 575 px
wide, with a default 28 px top offset. The test dismissed it without acting.
The installed implementation binds Enter to the primary action.

## Request progress

A `frappe.call` to the logged-user endpoint, held open for 1.2 seconds by
Playwright, produced no visible top-edge progress bar or freeze overlay on
the captured build. The installed form Save wrapper passes `freeze: true`
for its blocking overlay. The thin native top-edge indicator follows the desktop
specification. Its lifecycle must follow outstanding work, with no idle
animation or repeated timer.

## Notifications

The Home session started with `frappe.boot.notification_unread_count = 0`.
Desk issued GET
`frappe.desk.doctype.notification_log.notification_log.get_notification_logs`
with `limit=20` during startup. The dock bell opened a full-height panel
360 px wide next to the sidebar, headed “Notifications” with “All” and
“Events”. Opening it requested the log again, fetched today's events,
set the notification seen flag and signaled other sessions. The badge was
hidden for the observed zero count. Installed
`ui/notifications/notifications.js` shows a bell count only above zero, capped
visually at `99+`. The Notifications panel offers All and Events, Mark all
as read, Notification Settings, and either recent links plus See all Activity
or “No New Notifications” with “You have no new notifications”. The log
endpoint returns the signed-in user's logs newest first. The panel's bulk
action calls `notification_log.mark_all_as_read`. The installed
`notification_log.mark_as_read` endpoint also accepts an individual
`docname`. A row links to its explicit link, referenced document, or its
Notification Log form, in that order.

## Awesomebar

Ctrl+K opened the search modal, focused its search field and highlighted
the first row. Arrow keys changed the highlighted row. Pressing Ctrl+K
again closed it. An empty search showed recent or frequently visited
routes, including Home Workspace and Sales Invoice List in this session.
The modal presents a single scored list containing the result types below.

| Query | Results in observed order |
| --- | --- |
| `sales inv` | Sales Invoice List, Sales Invoice Report, New Sales Invoice, Report Sales Invoice Trends, Search for sales inv |
| `item` | Item List, Item Report, New Item, Item Price List, Item Group Tree, Item Price Report, Item Group Report, New Item Price, New Item Group, Report Item Prices, Item Manufacturer List, Item Tax Template List, then additional results up to the 99-row cap |
| `general ledger` | Report General Ledger, Report General and Payment Ledger Comparison, Search for general ledger |
| `KM-BUNDLE` | Search for KM-BUNDLE |

Typing these queries issued no search HTTP calls. The unrelated dashboard
requests continued during some samples. The installed toolbar filters the
permission-aware boot DocTypes, reports, pages, workspaces, dashboards and
recent routes locally. The boot flag `has_awesomebar_search` was false. If
that flag is true, the toolbar calls `frappe.desk.search.awesomebar_search`
with `txt` and merges hook results by rank. The explicit “Search for”
action enters Global Search, whose results use
`frappe.utils.global_search.search`. `frappe.desk.search.search_link` is
used by Link pickers and did not run for any of the observed Awesomebar
queries. The Awesomebar footer advertises Ctrl+G for Global Search. The
tested Ctrl+G from Home with the palette closed did not open anything.
