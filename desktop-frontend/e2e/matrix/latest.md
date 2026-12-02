# Desktop/web parity matrix

Run `20261202T115133`: 40/75 scenarios pass on both targets; web 67/75, native 47/75.

| Archetype | Control/action | Scenario | Web | Native | Web failure | Native failure | Web screenshot | Native screenshot |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| form | assignment/add_remove | form_assign | PASS | FAIL |  | step 5 assign_to: No Button matching 'Assign\|Assign To' in native window (matching labels exposed as Text) |  | ../test-results/full-matrix-live4/form_assign/native/05-assign_to.png |
| form | comment/add_delete | form_comment | PASS | FAIL |  | step 7 click_action: No Button matching 'Delete comment' in native window |  | ../test-results/full-matrix-live4/form_comment/native/07-click_action.png |
| form | form-header/ssim_vs_web | form_header_visual | PASS | FAIL |  | step 8 ssim_vs_web: 0.6979069602743567 | ../test-results/full-matrix-live4/form_header_visual/web/08-ssim_vs_web.png | ../test-results/full-matrix-live4/form_header_visual/native/08-ssim_vs_web.png |
| form | save/shortcut_and_button | form_save | PASS | FAIL |  | step 8 feedback_shown: Saved: hidden |  | ../test-results/full-matrix-live4/form_save/native/08-feedback_shown.png |
| form | tag/add_remove | form_tag | PASS | FAIL |  | step 5 add_tag: No Button matching 'Add Tag\|Tags' in native window (matching labels exposed as Text) |  | ../test-results/full-matrix-live4/form_tag/native/05-add_tag.png |
| list | list-row/open_row | list_open_back | PASS | FAIL |  | step 5 title_contains:  |  | ../test-results/full-matrix-live4/list_open_back/native/05-title_contains.png |
| form | sidebar/navigate | sidebar_switch | PASS | FAIL |  | step 5 route_is: /app/item/E2E-c6cc6e4122aa |  | ../test-results/full-matrix-live4/sidebar_switch/native/05-route_is.png |
| dashboard | route/open_route | oracle_app_account_view_dashboard | PASS | PASS |  |  |  |  |
| dashboard | sidebar/navigate | oracle_app_account_view_dashboard_sidebar_selling | PASS | FAIL |  | step 3 route_is: /app/account/view/dashboard |  | ../test-results/full-matrix-live4/oracle_app_account_view_dashboard_sidebar_selling/native/03-route_is.png |
| report | route/open_route | oracle_app_account_view_report | PASS | FAIL |  | step 2 route_is: timed out |  |  |
| tree | route/open_route | oracle_app_account_view_tree | FAIL | PASS | step 1 open_route: Page.goto: Timeout 20000ms exceeded. Call log:   - navigating to "http://127.0.0.1:18086/desk/selling/account/view/tree", waiting until "commit"  |  |  |  |
| list | route/open_route | oracle_app_customer | PASS | PASS |  |  |  |  |
| dashboard | route/open_route | oracle_app_customer_view_dashboard | PASS | PASS |  |  |  |  |
| dashboard | sidebar/navigate | oracle_app_customer_view_dashboard_sidebar_selling | PASS | FAIL |  | step 3 route_is: /app/customer/view/dashboard |  | ../test-results/full-matrix-live4/oracle_app_customer_view_dashboard_sidebar_selling/native/03-route_is.png |
| report | route/open_route | oracle_app_customer_view_report | PASS | BLOCKED |  | step 1 open_route: Native launch failed: Native Slint MCP did not initialize |  |  |
| page | route/open_route | oracle_app_desktop | FAIL | PASS | step 1 open_route: Locator.wait_for: Timeout 12000ms exceeded. Call log:   - waiting for locator(".page-head:visible").first to be visible  |  | ../test-results/full-matrix-live4/oracle_app_desktop/web/01-open_route.png |  |
| list | route/open_route | oracle_app_gl_entry | PASS | PASS |  |  |  |  |
| dashboard | route/open_route | oracle_app_gl_entry_view_dashboard | PASS | PASS |  |  |  |  |
| report | route/open_route | oracle_app_gl_entry_view_report | PASS | BLOCKED |  | step 1 open_route: Native launch failed: Native Slint MCP did not initialize |  |  |
| list | route/open_route | oracle_app_item | PASS | PASS |  |  |  |  |
| list | route/open_route | oracle_app_item_new | PASS | PASS |  |  |  |  |
| dashboard | route/open_route | oracle_app_item_view_dashboard | PASS | PASS |  |  |  |  |
| dashboard | sidebar/navigate | oracle_app_item_view_dashboard_sidebar_selling | PASS | FAIL |  | step 3 route_is: /app/item/view/dashboard |  | ../test-results/full-matrix-live4/oracle_app_item_view_dashboard_sidebar_selling/native/03-route_is.png |
| report | route/open_route | oracle_app_item_view_report | PASS | BLOCKED |  | step 1 open_route: Native launch failed: Native Slint MCP did not initialize |  |  |
| list | route/open_route | oracle_app_journal_entry | FAIL | BLOCKED | step 1 open_route: Desk navigation returned HTTP 500 | step 1 open_route: Native launch failed: Native Slint MCP did not initialize | ../test-results/full-matrix-live4/oracle_app_journal_entry/web/01-open_route.png |  |
| dashboard | route/open_route | oracle_app_journal_entry_view_dashboard | PASS | PASS |  |  |  |  |
| dashboard | sidebar/navigate | oracle_app_journal_entry_view_dashboard_sidebar_selling | PASS | FAIL |  | step 3 route_is: /app/journal-entry/view/dashboard |  | ../test-results/full-matrix-live4/oracle_app_journal_entry_view_dashboard_sidebar_selling/native/03-route_is.png |
| report | route/open_route | oracle_app_journal_entry_view_report | PASS | BLOCKED |  | step 1 open_route: Native launch failed: Native Slint MCP did not initialize |  |  |
| page | route/open_route | oracle_app_modules | FAIL | PASS | step 1 open_route: Locator.wait_for: Timeout 12000ms exceeded. Call log:   - waiting for locator(".page-head:visible").first to be visible  |  | ../test-results/full-matrix-live4/oracle_app_modules/web/01-open_route.png |  |
| list | route/open_route | oracle_app_payment_entry | PASS | PASS |  |  |  |  |
| dashboard | route/open_route | oracle_app_payment_entry_view_dashboard | PASS | PASS |  |  |  |  |
| dashboard | sidebar/navigate | oracle_app_payment_entry_view_dashboard_sidebar_selling | PASS | FAIL |  | step 3 route_is: /app/payment-entry/view/dashboard |  | ../test-results/full-matrix-live4/oracle_app_payment_entry_view_dashboard_sidebar_selling/native/03-route_is.png |
| report | route/open_route | oracle_app_payment_entry_view_report | PASS | BLOCKED |  | step 1 open_route: Native launch failed: Native Slint MCP did not initialize |  |  |
| list | route/open_route | oracle_app_purchase_invoice | PASS | PASS |  |  |  |  |
| dashboard | route/open_route | oracle_app_purchase_invoice_view_dashboard | PASS | PASS |  |  |  |  |
| report | route/open_route | oracle_app_purchase_invoice_view_report | PASS | BLOCKED |  | step 1 open_route: Native launch failed: Native Slint MCP did not initialize |  |  |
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
| report | route/open_route | oracle_app_sales_invoice_view_report | PASS | BLOCKED |  | step 1 open_route: Native launch failed: Native Slint MCP did not initialize |  |  |
| list | route/open_route | oracle_app_stock_entry | PASS | PASS |  |  |  |  |
| dashboard | route/open_route | oracle_app_stock_entry_view_dashboard | PASS | PASS |  |  |  |  |
| dashboard | sidebar/navigate | oracle_app_stock_entry_view_dashboard_sidebar_selling | PASS | FAIL |  | step 3 route_is: /app/stock-entry/view/dashboard |  | ../test-results/full-matrix-live4/oracle_app_stock_entry_view_dashboard_sidebar_selling/native/03-route_is.png |
| report | route/open_route | oracle_app_stock_entry_view_report | PASS | BLOCKED |  | step 1 open_route: Native launch failed: timed out |  |  |
| list | route/open_route | oracle_app_stock_ledger_entry | FAIL | PASS | step 1 open_route: Page.goto: Timeout 20000ms exceeded. Call log:   - navigating to "http://127.0.0.1:18086/desk/selling/stock-ledger-entry", waiting until "commit"  |  |  |  |
| dashboard | route/open_route | oracle_app_stock_ledger_entry_view_dashboard | PASS | PASS |  |  |  |  |
| report | route/open_route | oracle_app_stock_ledger_entry_view_report | PASS | FAIL |  | step 2 route_is: timed out |  |  |
| list | route/open_route | oracle_app_supplier | FAIL | PASS | step 1 open_route: Page.goto: Timeout 20000ms exceeded. Call log:   - navigating to "http://127.0.0.1:18086/desk/selling/supplier", waiting until "commit"  |  |  |  |
| dashboard | route/open_route | oracle_app_supplier_view_dashboard | PASS | PASS |  |  |  |  |
| dashboard | sidebar/navigate | oracle_app_supplier_view_dashboard_sidebar_selling | PASS | FAIL |  | step 3 route_is: /app/supplier/view/dashboard |  | ../test-results/full-matrix-live4/oracle_app_supplier_view_dashboard_sidebar_selling/native/03-route_is.png |
| report | route/open_route | oracle_app_supplier_view_report | PASS | BLOCKED |  | step 1 open_route: Native launch failed: Native Slint MCP did not initialize |  |  |
| page | route/open_route | oracle_app_user_profile | FAIL | PASS | step 1 open_route: Desk navigation returned HTTP 500 |  | ../test-results/full-matrix-live4/oracle_app_user_profile/web/01-open_route.png |  |
| dashboard | route/open_route | oracle_app_warehouse_view_dashboard | PASS | PASS |  |  |  |  |
| dashboard | sidebar/navigate | oracle_app_warehouse_view_dashboard_sidebar_selling | PASS | FAIL |  | step 3 route_is: /app/warehouse/view/dashboard |  | ../test-results/full-matrix-live4/oracle_app_warehouse_view_dashboard_sidebar_selling/native/03-route_is.png |
| report | route/open_route | oracle_app_warehouse_view_report | PASS | FAIL |  | step 2 route_is: timed out |  |  |
| tree | route/open_route | oracle_app_warehouse_view_tree | FAIL | PASS | step 1 open_route: Page.goto: Timeout 20000ms exceeded. Call log:   - navigating to "http://127.0.0.1:18086/desk/selling/warehouse/view/tree", waiting until "commit"  |  |  |  |

## Archetype counts

| Archetype | Total | Web pass | Native pass | Both pass |
| --- | ---: | ---: | ---: | ---: |
| dashboard | 20 | 20 | 12 | 12 |
| form | 6 | 6 | 0 | 0 |
| list | 12 | 9 | 10 | 8 |
| page | 3 | 0 | 3 | 0 |
| query-report | 20 | 20 | 20 | 20 |
| report | 12 | 12 | 0 | 0 |
| tree | 2 | 0 | 2 | 0 |
