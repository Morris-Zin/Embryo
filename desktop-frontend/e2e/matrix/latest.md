# Desktop/web parity matrix

Run `20261208T142049` with targeted reruns shows 102/102 scenarios passing on both targets. Web passes 102/102 and native passes 102/102.
Both targets pass 170/170 coverage rows. Web passes 170/170 and native passes 170/170.
Native executable `C:\khitmee-target\ground-truth\verify\khitmee-desktop.exe` built `2026-12-08T14:16:35.258207Z`, SHA-256 `3d63e7ab36950cfe36537c2ec70afc0ba0ad87f7ebebf334fd24238ffd33858b`.
Native source revision `999867536af0dfb05c0443deff92d8249308f274`.
Web browser `msedge` version `158.0.4370.45`.

Evidence includes targeted reruns of these scenarios after harness fixes.

- `form_header_actions` (web, native), run `20261208T143529`.
- `oracle_app_item_view_report` (web, native), run `20261208T143529`.
- `oracle_app_desktop` (web, native), run `20261208T143637`.
- `oracle_app_modules` (web, native), run `20261208T143637`.
- `oracle_app_user_profile` (web, native), run `20261208T143637`.
- `coverage_page_shortcut` (web, native), run `20261208T143637`.
- `form_new_delivery_note` (web, native), run `20261208T143913`.
- `kanban_open` (web, native), run `20261208T143913`.
- `form_header_visual` (web, native), run `20261208T143913`. Initial SSIM was 0.96401. Retests measured 0.97592 and 0.97257 against a 0.97000 threshold.

| Archetype | Control/action | Scenario | Web | Native | Web failure | Native failure | Web screenshot | Native screenshot |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| calendar | calendar-event/open_event | calendar_event | PASS | PASS |  |  |  |  |
| form | assignment/add_remove | form_assign | PASS | PASS |  |  |  |  |
| form | comment/add_delete | form_comment | PASS | PASS |  |  |  |  |
| form | click-control/click_control | form_connections | PASS | PASS |  |  |  |  |
| form | click-control/click_control | form_grid | PASS | PASS |  |  |  |  |
| form | grid-action/grid_action | form_grid_totals | PASS | PASS |  |  |  |  |
| form | click-action/click_action | form_header_actions | PASS | PASS |  |  |  |  |
| form | form-header/ssim_vs_web | form_header_visual | PASS | PASS |  |  | ../../../../../../../../../khitmee-visual/ground-truth/matrix-final-retest/form_header_visual/web/08-ssim_vs_web.png | ../../../../../../../../../khitmee-visual/ground-truth/matrix-final-retest/form_header_visual/native/08-ssim_vs_web.png |
| form | grid-action/grid_action | form_lifecycle | PASS | PASS |  |  |  |  |
| form | click-control/click_control | form_quick_entry | PASS | PASS |  |  |  |  |
| form | save/shortcut_and_button | form_save | PASS | PASS |  |  |  |  |
| form | choose-link/choose_link | form_select_link | PASS | PASS |  |  |  |  |
| form | tag/add_remove | form_tag | PASS | PASS |  |  |  |  |
| kanban | kanban-card/move_card | kanban_move_card | PASS | PASS |  |  |  |  |
| list | list-row/open_row | list_open_back | PASS | PASS |  |  |  |  |
| print | print-view/open | print_format | PASS | PASS |  |  |  |  |
| print | field-link/focus | print_format | PASS | PASS |  |  |  |  |
| print | field-select/focus | print_format | PASS | PASS |  |  |  |  |
| print | field-check/focus | print_format | PASS | PASS |  |  |  |  |
| form | sidebar/navigate | sidebar_switch | PASS | PASS |  |  |  |  |
| workspace | number-card/open_filtered_list | workspace_navigation | PASS | PASS |  |  |  |  |
| workspace | shortcut/press | workspace_navigation | PASS | PASS |  |  |  |  |
| calendar | button/close | coverage_calendar_controls | PASS | PASS |  |  |  |  |
| calendar | button/menu | coverage_calendar_controls | PASS | PASS |  |  |  |  |
| calendar | button/month | coverage_calendar_controls | PASS | PASS |  |  |  |  |
| calendar | button/next | coverage_calendar_controls | PASS | PASS |  |  |  |  |
| calendar | button/previous | coverage_calendar_controls | PASS | PASS |  |  |  |  |
| calendar | button/week | coverage_calendar_controls | PASS | PASS |  |  |  |  |
| calendar | filter/add_filter | coverage_calendar_controls | PASS | PASS |  |  |  |  |
| calendar | filter/filter | coverage_calendar_controls | PASS | PASS |  |  |  |  |
| calendar | shortcut/press | coverage_calendar_controls | PASS | PASS |  |  |  |  |
| calendar | sort/toggle_sort | coverage_calendar_controls | PASS | PASS |  |  |  |  |
| dashboard | button/close | coverage_dashboard_controls | PASS | PASS |  |  |  |  |
| dashboard | button/menu | coverage_dashboard_controls | PASS | PASS |  |  |  |  |
| dashboard | shortcut/press | coverage_dashboard_controls | PASS | PASS |  |  |  |  |
| form | breadcrumb/navigate | coverage_form_controls | PASS | PASS |  |  |  |  |
| form | button/actions | coverage_form_controls | PASS | PASS |  |  |  |  |
| form | button/menu | coverage_form_controls | PASS | PASS |  |  |  |  |
| form | button/save | coverage_form_controls | PASS | PASS |  |  |  |  |
| form | button/view | coverage_form_controls | PASS | PASS |  |  |  |  |
| form | field-check/focus | coverage_form_controls | PASS | PASS |  |  |  |  |
| form | field-data/focus | coverage_form_controls | PASS | PASS |  |  |  |  |
| form | field-date/focus | coverage_form_controls | PASS | PASS |  |  |  |  |
| form | field-dynamic-link/focus | coverage_form_controls | PASS | PASS |  |  |  |  |
| form | field-float/focus | coverage_form_controls | PASS | PASS |  |  |  |  |
| form | field-link/focus | coverage_form_controls | PASS | PASS |  |  |  |  |
| form | field-select/focus | coverage_form_controls | PASS | PASS |  |  |  |  |
| form | field-table/focus | coverage_form_controls | PASS | PASS |  |  |  |  |
| form | field-time/focus | coverage_form_controls | PASS | PASS |  |  |  |  |
| form | section/toggle_section | coverage_form_controls | PASS | PASS |  |  |  |  |
| form | shortcut/press | coverage_form_controls | PASS | PASS |  |  |  |  |
| form | sort/toggle_sort | coverage_form_controls | PASS | PASS |  |  |  |  |
| list | button/list_view | coverage_list_controls | PASS | PASS |  |  |  |  |
| list | button/menu | coverage_list_controls | PASS | PASS |  |  |  |  |
| list | field-check/focus | coverage_list_controls | PASS | PASS |  |  |  |  |
| list | field-data/focus | coverage_list_controls | PASS | PASS |  |  |  |  |
| list | field-date/focus | coverage_list_controls | PASS | PASS |  |  |  |  |
| list | field-dynamic-link/focus | coverage_list_controls | PASS | PASS |  |  |  |  |
| list | field-link/focus | coverage_list_controls | PASS | PASS |  |  |  |  |
| list | field-select/focus | coverage_list_controls | PASS | PASS |  |  |  |  |
| list | filter/add_filter | coverage_list_controls | PASS | PASS |  |  |  |  |
| list | filter/filter | coverage_list_controls | PASS | PASS |  |  |  |  |
| list | paging/load_more | coverage_list_controls | PASS | PASS |  |  |  |  |
| list | paging/page_size | coverage_list_controls | PASS | PASS |  |  |  |  |
| list | sort/toggle_sort | coverage_list_controls | PASS | PASS |  |  |  |  |
| page | shortcut/press | coverage_page_shortcut | PASS | PASS |  |  |  |  |
| print | field-check/focus | coverage_print_controls | PASS | PASS |  |  |  |  |
| print | field-link/focus | coverage_print_controls | PASS | PASS |  |  |  |  |
| print | field-select/focus | coverage_print_controls | PASS | PASS |  |  |  |  |
| query-report | button/menu | coverage_query_report_controls | PASS | PASS |  |  |  |  |
| query-report | field-autocomplete/focus | coverage_query_report_controls | PASS | PASS |  |  |  |  |
| query-report | field-check/focus | coverage_query_report_controls | PASS | PASS |  |  |  |  |
| query-report | field-data/focus | coverage_query_report_controls | PASS | PASS |  |  |  |  |
| query-report | field-date/focus | coverage_query_report_controls | PASS | PASS |  |  |  |  |
| query-report | field-link/focus | coverage_query_report_controls | PASS | PASS |  |  |  |  |
| query-report | field-select/focus | coverage_query_report_controls | PASS | PASS |  |  |  |  |
| query-report | shortcut/press | coverage_query_report_controls | PASS | PASS |  |  |  |  |
| report | button/list_view | coverage_report_controls | PASS | PASS |  |  |  |  |
| report | button/menu | coverage_report_controls | PASS | PASS |  |  |  |  |
| report | button/report_view | coverage_report_controls | PASS | PASS |  |  |  |  |
| report | field-data/focus | coverage_report_controls | PASS | PASS |  |  |  |  |
| report | field-date/focus | coverage_report_controls | PASS | PASS |  |  |  |  |
| report | field-dynamic-link/focus | coverage_report_controls | PASS | PASS |  |  |  |  |
| report | field-link/focus | coverage_report_controls | PASS | PASS |  |  |  |  |
| report | field-select/focus | coverage_report_controls | PASS | PASS |  |  |  |  |
| report | paging/load_more | coverage_report_controls | PASS | PASS |  |  |  |  |
| report | paging/page_size | coverage_report_controls | PASS | PASS |  |  |  |  |
| report | sort/toggle_sort | coverage_report_controls | PASS | PASS |  |  |  |  |
| tree | button/menu | coverage_tree_controls | PASS | PASS |  |  |  |  |
| tree | button/view | coverage_tree_controls | PASS | PASS |  |  |  |  |
| tree | field-check/focus | coverage_tree_controls | PASS | PASS |  |  |  |  |
| tree | field-data/focus | coverage_tree_controls | PASS | PASS |  |  |  |  |
| tree | field-select/focus | coverage_tree_controls | PASS | PASS |  |  |  |  |
| tree | shortcut/press | coverage_tree_controls | PASS | PASS |  |  |  |  |
| tree | tree-node/toggle_node | coverage_tree_controls | PASS | PASS |  |  |  |  |
| dashboard | route/open_route | oracle_app_account_view_dashboard | PASS | PASS |  |  |  |  |
| dashboard | sidebar/navigate | oracle_app_account_view_dashboard_sidebar_selling | PASS | PASS |  |  |  |  |
| report | route/open_route | oracle_app_account_view_report | PASS | PASS |  |  |  |  |
| tree | route/open_route | oracle_app_account_view_tree | PASS | PASS |  |  |  |  |
| list | route/open_route | oracle_app_customer | PASS | PASS |  |  |  |  |
| dashboard | route/open_route | oracle_app_customer_view_dashboard | PASS | PASS |  |  |  |  |
| dashboard | sidebar/navigate | oracle_app_customer_view_dashboard_sidebar_selling | PASS | PASS |  |  |  |  |
| report | route/open_route | oracle_app_customer_view_report | PASS | PASS |  |  |  |  |
| page | route/open_route | oracle_app_desktop | PASS | PASS |  |  |  |  |
| list | route/open_route | oracle_app_gl_entry | PASS | PASS |  |  |  |  |
| dashboard | route/open_route | oracle_app_gl_entry_view_dashboard | PASS | PASS |  |  |  |  |
| report | route/open_route | oracle_app_gl_entry_view_report | PASS | PASS |  |  |  |  |
| list | route/open_route | oracle_app_item | PASS | PASS |  |  |  |  |
| list | route/open_route | oracle_app_item_new | PASS | PASS |  |  |  |  |
| dashboard | route/open_route | oracle_app_item_view_dashboard | PASS | PASS |  |  |  |  |
| dashboard | sidebar/navigate | oracle_app_item_view_dashboard_sidebar_selling | PASS | PASS |  |  |  |  |
| report | route/open_route | oracle_app_item_view_report | PASS | PASS |  |  |  |  |
| list | route/open_route | oracle_app_journal_entry | PASS | PASS |  |  |  |  |
| dashboard | route/open_route | oracle_app_journal_entry_view_dashboard | PASS | PASS |  |  |  |  |
| dashboard | sidebar/navigate | oracle_app_journal_entry_view_dashboard_sidebar_selling | PASS | PASS |  |  |  |  |
| report | route/open_route | oracle_app_journal_entry_view_report | PASS | PASS |  |  |  |  |
| page | route/open_route | oracle_app_modules | PASS | PASS |  |  |  |  |
| list | route/open_route | oracle_app_payment_entry | PASS | PASS |  |  |  |  |
| dashboard | route/open_route | oracle_app_payment_entry_view_dashboard | PASS | PASS |  |  |  |  |
| dashboard | sidebar/navigate | oracle_app_payment_entry_view_dashboard_sidebar_selling | PASS | PASS |  |  |  |  |
| report | route/open_route | oracle_app_payment_entry_view_report | PASS | PASS |  |  |  |  |
| list | route/open_route | oracle_app_purchase_invoice | PASS | PASS |  |  |  |  |
| dashboard | route/open_route | oracle_app_purchase_invoice_view_dashboard | PASS | PASS |  |  |  |  |
| report | route/open_route | oracle_app_purchase_invoice_view_report | PASS | PASS |  |  |  |  |
| query-report | route/open_route | oracle_app_query_report_accounts_20payable | PASS | PASS |  |  |  |  |
| query-report | route/open_route | oracle_app_query_report_accounts_20payable_20summary | PASS | PASS |  |  |  |  |
| query-report | route/open_route | oracle_app_query_report_accounts_20receivable | PASS | PASS |  |  |  |  |
| query-report | route/open_route | oracle_app_query_report_accounts_20receivable_20summary | PASS | PASS |  |  |  |  |
| query-report | route/open_route | oracle_app_query_report_available_20batch_20report | PASS | PASS |  |  |  |  |
| query-report | route/open_route | oracle_app_query_report_available_20serial_20no | PASS | PASS |  |  |  |  |
| query-report | route/open_route | oracle_app_query_report_balance_20sheet | PASS | PASS |  |  |  |  |
| query-report | route/open_route | oracle_app_query_report_bank_20clearance_20summary | PASS | PASS |  |  |  |  |
| query-report | route/open_route | oracle_app_query_report_bank_20reconciliation_20statement | PASS | PASS |  |  |  |  |
| query-report | route/open_route | oracle_app_query_report_bom_20variance_20report | PASS | PASS |  |  |  |  |
| query-report | route/open_route | oracle_app_query_report_cash_20flow | PASS | PASS |  |  |  |  |
| query-report | route/open_route | oracle_app_query_report_cheques_20and_20deposits_20incorrectly_20cleared | PASS | PASS |  |  |  |  |
| query-report | route/open_route | oracle_app_query_report_consolidated_20financial_20statement | PASS | PASS |  |  |  |  |
| query-report | route/open_route | oracle_app_query_report_customer_20acquisition_20and_20loyalty | PASS | PASS |  |  |  |  |
| query-report | route/open_route | oracle_app_query_report_customer_20credit_20balance | PASS | PASS |  |  |  |  |
| query-report | route/open_route | oracle_app_query_report_financial_20ratios | PASS | PASS |  |  |  |  |
| query-report | route/open_route | oracle_app_query_report_irs_201099 | PASS | PASS |  |  |  |  |
| query-report | route/open_route | oracle_app_query_report_item_20price_20stock | PASS | PASS |  |  |  |  |
| query-report | route/open_route | oracle_app_query_report_item_20variant_20details | PASS | PASS |  |  |  |  |
| query-report | route/open_route | oracle_app_query_report_requested_20items_20to_20be_20transferred | PASS | PASS |  |  |  |  |
| list | route/open_route | oracle_app_sales_invoice | PASS | PASS |  |  |  |  |
| dashboard | route/open_route | oracle_app_sales_invoice_view_dashboard | PASS | PASS |  |  |  |  |
| report | route/open_route | oracle_app_sales_invoice_view_report | PASS | PASS |  |  |  |  |
| list | route/open_route | oracle_app_stock_entry | PASS | PASS |  |  |  |  |
| dashboard | route/open_route | oracle_app_stock_entry_view_dashboard | PASS | PASS |  |  |  |  |
| dashboard | sidebar/navigate | oracle_app_stock_entry_view_dashboard_sidebar_selling | PASS | PASS |  |  |  |  |
| report | route/open_route | oracle_app_stock_entry_view_report | PASS | PASS |  |  |  |  |
| list | route/open_route | oracle_app_stock_ledger_entry | PASS | PASS |  |  |  |  |
| dashboard | route/open_route | oracle_app_stock_ledger_entry_view_dashboard | PASS | PASS |  |  |  |  |
| report | route/open_route | oracle_app_stock_ledger_entry_view_report | PASS | PASS |  |  |  |  |
| list | route/open_route | oracle_app_supplier | PASS | PASS |  |  |  |  |
| dashboard | route/open_route | oracle_app_supplier_view_dashboard | PASS | PASS |  |  |  |  |
| dashboard | sidebar/navigate | oracle_app_supplier_view_dashboard_sidebar_selling | PASS | PASS |  |  |  |  |
| report | route/open_route | oracle_app_supplier_view_report | PASS | PASS |  |  |  |  |
| page | route/open_route | oracle_app_user_profile | PASS | PASS |  |  |  |  |
| dashboard | route/open_route | oracle_app_warehouse_view_dashboard | PASS | PASS |  |  |  |  |
| dashboard | sidebar/navigate | oracle_app_warehouse_view_dashboard_sidebar_selling | PASS | PASS |  |  |  |  |
| report | route/open_route | oracle_app_warehouse_view_report | PASS | PASS |  |  |  |  |
| tree | route/open_route | oracle_app_warehouse_view_tree | PASS | PASS |  |  |  |  |
| calendar | route/open_route | calendar_open | PASS | PASS |  |  |  |  |
| form | click-control/click_control | form_new_delivery_note | PASS | PASS |  |  |  |  |
| workspace | route/open_route | frappe_sidebar_document_routes | PASS | PASS |  |  |  |  |
| workspace | toggle-sidebar-section/toggle_sidebar_section | frappe_sidebar_switch_modules | PASS | PASS |  |  | ../../../../../../../../../khitmee-visual/ground-truth/matrix-current/frappe_sidebar_switch_modules/web/03-ssim_vs_web.png | ../../../../../../../../../khitmee-visual/ground-truth/matrix-current/frappe_sidebar_switch_modules/native/03-ssim_vs_web.png |
| kanban | route/open_route | kanban_open | PASS | PASS |  |  |  |  |
| print | route/open_route | print_open | PASS | PASS |  |  |  |  |
| workspace | sidebar/navigate | workspace_sidebar_navigation | PASS | PASS |  |  |  |  |

## Archetype counts

| Archetype | Total | Web pass | Native pass | Both pass |
| --- | ---: | ---: | ---: | ---: |
| calendar | 12 | 12 | 12 | 12 |
| dashboard | 23 | 23 | 23 | 23 |
| form | 31 | 31 | 31 | 31 |
| kanban | 2 | 2 | 2 | 2 |
| list | 25 | 25 | 25 | 25 |
| page | 4 | 4 | 4 | 4 |
| print | 8 | 8 | 8 | 8 |
| query-report | 28 | 28 | 28 | 28 |
| report | 23 | 23 | 23 | 23 |
| tree | 9 | 9 | 9 | 9 |
| workspace | 5 | 5 | 5 | 5 |
