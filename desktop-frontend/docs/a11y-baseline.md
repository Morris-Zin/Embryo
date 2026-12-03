# Desk accessibility baseline

The comparison uses the web oracle at port 18087 and the verify build from
`c539e344`, the tested native source of merged PR #164. The list is the
aligned 20-row capture from that PR. The form, Accounts Payable report and
Home were captured again with the same executable. Home was captured after
dismissing the upstream account-filter dialog through Desk.

The tables contain every unmatched occurrence. Roles use the law's existing
normalization, which maps Chromium links and buttons to `button`, textboxes
to `textinput`, and radios to `radiobutton`. A blank name means Chromium
returned an empty accessible name. The native application cannot match those
identities with the empty name because the law separately requires a name.
Some native-only toolbar actions exist behind a web menu and need their
availability matched at the same interaction state.

| Route | Web controls | Native controls | Web only | Native only |
| --- | ---: | ---: | ---: | ---: |
| `/app/sales-invoice` | 172 | 138 | 84 | 50 |
| `/app/sales-invoice/ACC-SINV-2026-238707` | 74 | 57 | 53 | 36 |
| `/app/query-report/Accounts%20Payable` | 60 | 49 | 49 | 38 |
| `/app/home` | 40 | 48 | 23 | 31 |

## Verification after the native changes

The verify-profile build of `eebbfd59` exposed these identity differences.
The form, report and Home are diagnostic captures. The live law samples
the Sales Invoice list.

| Route | Web only before | Web only after | Native only before | Native only after |
| --- | ---: | ---: | ---: | ---: |
| Sales Invoice list | 84 | 60 | 50 | 29 |
| Sales Invoice form | 53 | 51 | 36 | 34 |
| Accounts Payable | 49 | 47 | 38 | 36 |
| Home | 23 | 20 | 31 | 29 |

The Home web tree had one fewer `Close` button in the after capture. The
shared Search and User Menu names account for the two other matches.

The focused live law failed on identity parity. The remaining list gaps
include different sidebar actions and control roles, rows outside the
initial native viewport, and nine empty Chromium control names. The
full desktop pack reached its worker deadline. Both defective-world
canaries still fail on their intended assertions.

Software-renderer replay passed 83 of 95 tapes with four workers. The
set of failed scenarios matched the PR #164 baseline. Architecture lint,
11 codegen tests, 46 E2E harness tests, and locked Cargo tests passed.

## After merging desktop polish

The verify build of `5186a411` was compared with Desk at 1366 × 768 on
port 18087. The focused `desktop.a11y_tree` law failed on the
Sales Invoice list. The merged build and the follow-up both had 66
web-only and 30 native-only identities. The sets still differ in
sidebar and toolbar actions, filter roles, and rows below the initial
native viewport. Chromium exposes eight unnamed buttons and one unnamed
combobox in the comparison. All native controls had names, as the
law requires.

Grouping cells under their row increased the observed keyboard reach
from 50 to 102 of 136 enabled native controls. The focus trace visits a
row's checkbox and cell actions before moving to the next row. The date
picker exposes one editable date field to assistive technology. The
focused law stops at identity comparison before evaluating its Tab
assertion.

Locked Cargo tests and architecture lint passed. The software-renderer
replay passed all 94 tapes that passed on `4a71b0ad`. The sole failure
was the pre-existing `coverage_calendar_controls` case.

## `/app/sales-invoice`

| Side | Role | Accessible name | Occurrence | Classification |
| --- | --- | --- | ---: | --- |
| Web | button | $ 126.76 | 1 | Missing from native |
| Web | button | $ 267.25 | 1 | Missing from native |
| Web | button | $ 4.04 | 1 | Missing from native |
| Web | button | $ 4.36 | 1 | Missing from native |
| Web | button | $ 45.17 | 1 | Missing from native |
| Web | button | $ 99.09 | 1 | Missing from native |
| Web | button | 2026-09-04 | 15 | Missing from native |
| Web | button | 2026-09-04 | 16 | Missing from native |
| Web | button | 2026-09-04 | 17 | Missing from native |
| Web | button | 2026-09-04 | 18 | Missing from native |
| Web | button | 2026-09-04 | 19 | Missing from native |
| Web | button | 2026-09-04 | 20 | Missing from native |
| Web | button | 2026-09-18 | 15 | Missing from native |
| Web | button | 2026-09-18 | 16 | Missing from native |
| Web | button | 2026-09-18 | 17 | Missing from native |
| Web | button | 2026-09-18 | 18 | Missing from native |
| Web | button | 2026-09-18 | 19 | Missing from native |
| Web | button | 2026-09-18 | 20 | Missing from native |
| Web | button | ACC-SINV-2026-238708 | 1 | Missing from native |
| Web | button | ACC-SINV-2026-238709 | 1 | Missing from native |
| Web | button | ACC-SINV-2026-238710 | 1 | Missing from native |
| Web | button | ACC-SINV-2026-238711 | 1 | Missing from native |
| Web | button | ACC-SINV-2026-238712 | 1 | Missing from native |
| Web | button | ACC-SINV-2026-238713 | 1 | Missing from native |
| Web | button | Accounts Sidebar Menu | 1 | Missing from native |
| Web | button | Accounts | 1 | Missing from native |
| Web | button | All apps | 1 | Missing from native |
| Web | button | Chart of Accounts | 1 | Missing from native |
| Web | button | Clear all filters | 1 | Missing from native |
| Web | button | Collapse sidebar | 1 | Missing from native |
| Web | button | Dashboard | 1 | Missing from native |
| Web | button | Filter 1 | 1 | Name differs |
| Web | button | Journal Entry | 1 | Missing from native |
| Web | button | Khit Customer 0007 | 1 | Missing from native |
| Web | button | Khit Customer 0047 | 1 | Missing from native |
| Web | button | Khit Customer 0056 | 1 | Missing from native |
| Web | button | Khit Customer 0171 | 1 | Missing from native |
| Web | button | Khit Customer 0188 | 1 | Missing from native |
| Web | button | Khit Customer 0215 | 1 | Missing from native |
| Web | button | Khit Customer 0215 | 2 | Missing from native |
| Web | button | Khit Customer 0219 | 1 | Missing from native |
| Web | button | Khit Customer 0222 | 1 | Missing from native |
| Web | button | Khit Customer 0241 | 1 | Missing from native |
| Web | button | Khit Customer 0262 | 1 | Missing from native |
| Web | button | Khit Customer 0327 | 1 | Missing from native |
| Web | button | Khit Customer 0359 | 1 | Missing from native |
| Web | button | Khit Customer 0367 | 1 | Missing from native |
| Web | button | Khit Customer 0375 | 1 | Missing from native |
| Web | button | Khit Customer 0389 | 1 | Missing from native |
| Web | button | Khit Customer 0468 | 1 | Missing from native |
| Web | button | Khit Customer 0475 | 1 | Missing from native |
| Web | button | Khit Customer 0497 | 1 | Missing from native |
| Web | button | Khit Customer 0498 | 1 | Missing from native |
| Web | button | Menu | 1 | Name differs |
| Web | button | More Options | 1 | Missing from native |
| Web | button | Payment Entry | 1 | Missing from native |
| Web | button | Purchase Invoice | 1 | Missing from native |
| Web | button | Sales Invoice | 1 | Missing from native |
| Web | button | Search | 1 | Name differs |
| Web | button | Setup | 1 | Missing from native |
| Web | button | Sidebar Menu | 1 | Missing from native |
| Web | button | User Menu | 1 | Name differs |
| Web | button | ascending | 1 | Name differs |
| Web | button | *(empty)* | 1 | Unnamed web control |
| Web | button | *(empty)* | 2 | Unnamed web control |
| Web | button | *(empty)* | 3 | Unnamed web control |
| Web | button | *(empty)* | 4 | Unnamed web control |
| Web | button | *(empty)* | 5 | Unnamed web control |
| Web | button | *(empty)* | 6 | Unnamed web control |
| Web | button | *(empty)* | 7 | Unnamed web control |
| Web | button | *(empty)* | 8 | Unnamed web control |
| Web | checkbox | Select ACC-SINV-2026-238708 | 1 | Missing from native |
| Web | checkbox | Select ACC-SINV-2026-238709 | 1 | Missing from native |
| Web | checkbox | Select ACC-SINV-2026-238710 | 1 | Missing from native |
| Web | checkbox | Select ACC-SINV-2026-238711 | 1 | Missing from native |
| Web | checkbox | Select ACC-SINV-2026-238712 | 1 | Missing from native |
| Web | checkbox | Select ACC-SINV-2026-238713 | 1 | Missing from native |
| Web | combobox | Company | 1 | Role differs |
| Web | combobox | Customer | 1 | Role differs |
| Web | combobox | *(empty)* | 1 | Unnamed web control |
| Web | radiobutton | 100 | 1 | Role and name differ |
| Web | radiobutton | 20 | 1 | Role and name differ |
| Web | radiobutton | 2500 | 1 | Missing from native |
| Web | radiobutton | 500 | 1 | Role and name differ |
| Native | button | 100 rows per page | 1 | Role and name differ |
| Native | button | 20 rows per page | 1 | Role and name differ |
| Native | button | 500 rows per page | 1 | Role and name differ |
| Native | button | Accounting | 1 | Native chrome |
| Native | button | Administrator | 1 | Name differs |
| Native | button | Back | 1 | Native chrome |
| Native | button | Build | 1 | Native chrome |
| Native | button | Calendar View | 1 | Native-only control |
| Native | button | Customer Name | 1 | Role differs |
| Native | button | Dashboard View | 1 | Native-only control |
| Native | button | Financial Reports | 1 | Native chrome |
| Native | button | Forward | 1 | Native chrome |
| Native | button | Grand Total | 1 | Native-only control |
| Native | button | ID | 1 | Role differs |
| Native | button | Invoice Detail | 1 | Native chrome |
| Native | button | Invoicing | 1 | Native chrome |
| Native | button | Item Search | 1 | Native chrome |
| Native | button | Kanban View | 1 | Native-only control |
| Native | button | More list actions | 1 | Name differs |
| Native | button | Open filters | 1 | Name differs |
| Native | button | Payment Due Date | 1 | Native-only control |
| Native | button | Payments | 1 | Native chrome |
| Native | button | Refresh list | 1 | Name differs |
| Native | button | Reload | 1 | Native chrome |
| Native | button | Report View | 1 | Native-only control |
| Native | button | Sales Counter | 1 | Native chrome |
| Native | button | Sales Invoices | 1 | Native chrome |
| Native | button | Search or jump to | 1 | Name differs |
| Native | button | Sort order | 1 | Name differs |
| Native | button | Status | 1 | Native-only control |
| Native | button | Stock Transfer | 1 | Native chrome |
| Native | button | Support | 1 | Native chrome |
| Native | button | Users | 1 | Native chrome |
| Native | button | Website | 1 | Native chrome |
| Native | listitem | ACC-SINV-2026-238694 | 1 | Role differs |
| Native | listitem | ACC-SINV-2026-238695 | 1 | Role differs |
| Native | listitem | ACC-SINV-2026-238696 | 1 | Role differs |
| Native | listitem | ACC-SINV-2026-238697 | 1 | Role differs |
| Native | listitem | ACC-SINV-2026-238698 | 1 | Role differs |
| Native | listitem | ACC-SINV-2026-238699 | 1 | Role differs |
| Native | listitem | ACC-SINV-2026-238700 | 1 | Role differs |
| Native | listitem | ACC-SINV-2026-238701 | 1 | Role differs |
| Native | listitem | ACC-SINV-2026-238702 | 1 | Role differs |
| Native | listitem | ACC-SINV-2026-238703 | 1 | Role differs |
| Native | listitem | ACC-SINV-2026-238704 | 1 | Role differs |
| Native | listitem | ACC-SINV-2026-238705 | 1 | Role differs |
| Native | listitem | ACC-SINV-2026-238706 | 1 | Role differs |
| Native | listitem | ACC-SINV-2026-238707 | 1 | Role differs |
| Native | textinput | Company | 1 | Role differs |
| Native | textinput | Customer | 1 | Role differs |

## `/app/sales-invoice/ACC-SINV-2026-238707`

| Side | Role | Accessible name | Occurrence | Classification |
| --- | --- | --- | ---: | --- |
| Web | button | Accounts Sidebar Menu | 1 | Missing from native |
| Web | button | Accounts | 1 | Missing from native |
| Web | button | Add attachment | 1 | Missing from native |
| Web | button | All apps | 1 | Missing from native |
| Web | button | Assign | 1 | Name differs |
| Web | button | Attachments | 1 | Missing from native |
| Web | button | Cancel | 1 | Name differs |
| Web | button | Chart of Accounts | 1 | Missing from native |
| Web | button | Collapse sidebar | 1 | Missing from native |
| Web | button | Create | 1 | Missing from native |
| Web | button | Dashboard | 1 | Missing from native |
| Web | button | Download | 1 | Missing from native |
| Web | button | Journal Entry | 1 | Missing from native |
| Web | button | KM-00004: Phsar Select Personal Care 00004 | 1 | Missing from native |
| Web | button | KM-00005: Sahakum Staple 00005 | 1 | Missing from native |
| Web | button | KM-00078: Phsar Select Cleaning 00078 | 1 | Missing from native |
| Web | button | KM-01142: Mekong Fresh Cleaning 01142 | 1 | Missing from native |
| Web | button | KM-01210: Mekong Fresh Snack 01210 | 1 | Missing from native |
| Web | button | KM-CUST-0047 | 1 | Missing from native |
| Web | button | Menu | 1 | Name differs |
| Web | button | New Email | 1 | Missing from native |
| Web | button | Payment Entry | 1 | Missing from native |
| Web | button | Purchase Invoice | 1 | Missing from native |
| Web | button | Sales Invoice | 2 | Missing from native |
| Web | button | Search | 1 | Name differs |
| Web | button | Setup | 1 | Missing from native |
| Web | button | Share | 1 | Missing from native |
| Web | button | Shop 3 - KMD | 1 | Missing from native |
| Web | button | Shop 3 - KMD | 2 | Missing from native |
| Web | button | Shop 3 - KMD | 3 | Missing from native |
| Web | button | Shop 3 - KMD | 4 | Missing from native |
| Web | button | Shop 3 - KMD | 5 | Missing from native |
| Web | button | Shop 3 - KMD | 6 | Missing from native |
| Web | button | Sidebar Menu | 1 | Missing from native |
| Web | button | User Menu | 1 | Name differs |
| Web | button | View | 1 | Missing from native |
| Web | button | *(empty)* | 1 | Unnamed web control |
| Web | button | *(empty)* | 2 | Unnamed web control |
| Web | button | *(empty)* | 3 | Unnamed web control |
| Web | button | *(empty)* | 4 | Unnamed web control |
| Web | button | *(empty)* | 5 | Unnamed web control |
| Web | button | *(empty)* | 6 | Unnamed web control |
| Web | button | *(empty)* | 7 | Unnamed web control |
| Web | button | *(empty)* | 8 | Unnamed web control |
| Web | checkbox | Disable Rounded Total | 1 | Missing from native |
| Web | checkbox | Update Stock | 1 | Missing from native |
| Web | checkbox | Use Company default Cost Center for Round off | 1 | Missing from native |
| Web | checkbox | *(empty)* | 1 | Unnamed web control |
| Web | checkbox | *(empty)* | 2 | Unnamed web control |
| Web | checkbox | *(empty)* | 3 | Unnamed web control |
| Web | checkbox | *(empty)* | 4 | Unnamed web control |
| Web | checkbox | *(empty)* | 5 | Unnamed web control |
| Web | checkbox | *(empty)* | 6 | Unnamed web control |
| Native | button | Accounting | 1 | Native chrome |
| Native | button | Administrator | 1 | Name differs |
| Native | button | Assign To | 1 | Name differs |
| Native | button | Back to list | 1 | Name differs |
| Native | button | Back | 1 | Native chrome |
| Native | button | Build | 1 | Native chrome |
| Native | button | Cancel document | 1 | Name differs |
| Native | button | Currency and Price List | 1 | Native-only control |
| Native | button | Document actions | 1 | Name differs |
| Native | button | Duplicate | 1 | Native-only control |
| Native | button | Edit Items row 1 | 1 | Native-only control |
| Native | button | Edit Items row 2 | 1 | Native-only control |
| Native | button | Edit document | 1 | Native-only control |
| Native | button | Financial Reports | 1 | Native chrome |
| Native | button | Forward | 1 | Native chrome |
| Native | button | Invoice Detail | 1 | Native chrome |
| Native | button | Invoicing | 1 | Native chrome |
| Native | button | Item Search | 1 | Native chrome |
| Native | button | Like document | 1 | Native-only control |
| Native | button | Next document | 1 | Native-only control |
| Native | button | Open KM-CUST-0047 | 1 | Native-only control |
| Native | button | Open Khit Me Distribution | 1 | Native-only control |
| Native | button | Open Shop 3 - KMD | 1 | Native-only control |
| Native | button | Payments | 1 | Native chrome |
| Native | button | Previous document | 1 | Native-only control |
| Native | button | Print document | 1 | Native-only control |
| Native | button | Reload | 1 | Native chrome |
| Native | button | Sales Counter | 1 | Native chrome |
| Native | button | Sales Invoices | 1 | Native chrome |
| Native | button | Search or jump to | 1 | Name differs |
| Native | button | Stock Transfer | 1 | Native chrome |
| Native | button | Support | 1 | Native chrome |
| Native | button | Users | 1 | Native chrome |
| Native | button | Website | 1 | Native chrome |
| Native | tab | Terms | 1 | Native-only control |
| Native | textinput | Customer Name | 1 | Native-only control |

## `/app/query-report/Accounts%20Payable`

| Side | Role | Accessible name | Occurrence | Classification |
| --- | --- | --- | ---: | --- |
| Web | button | Accounts Payable Summary | 1 | Missing from native |
| Web | button | Accounts Payable | 1 | Missing from native |
| Web | button | Accounts Receivable | 1 | Missing from native |
| Web | button | Accounts Sidebar Menu | 1 | Missing from native |
| Web | button | Accounts | 1 | Missing from native |
| Web | button | All apps | 1 | Missing from native |
| Web | button | Balance Sheet | 1 | Missing from native |
| Web | button | Cash Flow | 1 | Missing from native |
| Web | button | Chart of Accounts | 1 | Missing from native |
| Web | button | Collapse sidebar | 1 | Missing from native |
| Web | button | Consolidated Report | 1 | Missing from native |
| Web | button | Dashboard | 1 | Missing from native |
| Web | button | General Ledger | 1 | Missing from native |
| Web | button | Journal Entry | 1 | Missing from native |
| Web | button | Menu | 1 | Name differs |
| Web | button | Payment Entry | 1 | Missing from native |
| Web | button | Profit and Loss | 1 | Missing from native |
| Web | button | Profitability Analysis | 1 | Missing from native |
| Web | button | Purchase Invoice | 1 | Missing from native |
| Web | button | Sales Invoice | 1 | Missing from native |
| Web | button | Search | 1 | Name differs |
| Web | button | Setup | 1 | Missing from native |
| Web | button | Sidebar Menu | 1 | Missing from native |
| Web | button | Trial Balance for Party | 1 | Missing from native |
| Web | button | Trial Balance | 1 | Missing from native |
| Web | button | User Menu | 1 | Name differs |
| Web | button | *(empty)* | 1 | Unnamed web control |
| Web | button | *(empty)* | 2 | Unnamed web control |
| Web | button | *(empty)* | 3 | Unnamed web control |
| Web | button | *(empty)* | 4 | Unnamed web control |
| Web | button | *(empty)* | 5 | Unnamed web control |
| Web | button | *(empty)* | 6 | Unnamed web control |
| Web | button | *(empty)* | 7 | Unnamed web control |
| Web | checkbox | Based On Payment Terms | 1 | Missing from native |
| Web | checkbox | Group By Supplier | 1 | Missing from native |
| Web | checkbox | Group by Voucher | 1 | Missing from native |
| Web | checkbox | Handle Employee Advances | 1 | Missing from native |
| Web | checkbox | In Party Currency | 1 | Missing from native |
| Web | checkbox | Include Revaluation Journals | 1 | Missing from native |
| Web | checkbox | Show Future Payments | 1 | Missing from native |
| Web | checkbox | Show Remarks | 1 | Missing from native |
| Web | combobox | Company | 1 | Role differs |
| Web | combobox | Finance Book | 1 | Role differs |
| Web | combobox | Party Type | 1 | Role differs |
| Web | combobox | Payable Account | 1 | Role differs |
| Web | combobox | Payment Terms Template | 1 | Missing from native |
| Web | combobox | *(empty)* | 1 | Unnamed web control |
| Web | combobox | *(empty)* | 2 | Unnamed web control |
| Web | textinput | Ageing Range | 1 | Name differs |
| Native | button | Accounting | 1 | Native chrome |
| Native | button | Administrator | 1 | Name differs |
| Native | button | Back | 1 | Native chrome |
| Native | button | Build | 1 | Native chrome |
| Native | button | Clear | 1 | Native-only control |
| Native | button | Cost Center | 1 | Native-only control |
| Native | button | Export CSV | 1 | Native-only control |
| Native | button | Export XLSX | 1 | Native-only control |
| Native | button | Financial Reports | 1 | Native chrome |
| Native | button | Forward | 1 | Native chrome |
| Native | button | Invoice Detail | 1 | Native chrome |
| Native | button | Invoicing | 1 | Native chrome |
| Native | button | Item Search | 1 | Native chrome |
| Native | button | Party Type | 1 | Role differs |
| Native | button | Party | 1 | Native-only control |
| Native | button | Payable Account | 1 | Role differs |
| Native | button | Payments | 1 | Native chrome |
| Native | button | Posting Date | 1 | Native-only control |
| Native | button | Print | 1 | Native-only control |
| Native | button | Project | 1 | Native-only control |
| Native | button | Reload | 1 | Native chrome |
| Native | button | Run | 1 | Native-only control |
| Native | button | Sales Counter | 1 | Native chrome |
| Native | button | Sales Invoices | 1 | Native chrome |
| Native | button | Search or jump to | 1 | Name differs |
| Native | button | Stock Transfer | 1 | Native chrome |
| Native | button | Support | 1 | Native chrome |
| Native | button | Users | 1 | Native chrome |
| Native | button | View | 1 | Native-only control |
| Native | button | Voucher No | 1 | Native-only control |
| Native | button | Voucher Type | 1 | Native-only control |
| Native | button | Website | 1 | Native chrome |
| Native | button | ↻ Refresh | 1 | Native-only control |
| Native | textinput | Company | 1 | Role differs |
| Native | textinput | Cost Center | 1 | Native-only control |
| Native | textinput | Finance Book | 1 | Role differs |
| Native | textinput | Payable Account | 1 | Role differs |
| Native | textinput | Project | 1 | Native-only control |

## `/app/home`

| Side | Role | Accessible name | Occurrence | Classification |
| --- | --- | --- | ---: | --- |
| Web | button | Accounts | 1 | Missing from native |
| Web | button | All apps | 1 | Missing from native |
| Web | button | Close | 1 | Missing from native |
| Web | button | Collapse sidebar | 1 | Missing from native |
| Web | button | Company | 1 | Missing from native |
| Web | button | Global Defaults | 1 | Missing from native |
| Web | button | Last Year | 1 | Missing from native |
| Web | button | Monthly | 1 | Missing from native |
| Web | button | Search | 1 | Name differs |
| Web | button | Setup Sidebar Menu | 1 | Missing from native |
| Web | button | Setup | 1 | Missing from native |
| Web | button | Sidebar Menu | 1 | Missing from native |
| Web | button | System Settings | 1 | Missing from native |
| Web | button | User Menu | 1 | Name differs |
| Web | button | *(empty)* | 1 | Unnamed web control |
| Web | button | *(empty)* | 2 | Unnamed web control |
| Web | button | *(empty)* | 3 | Unnamed web control |
| Web | button | *(empty)* | 4 | Unnamed web control |
| Web | button | *(empty)* | 5 | Unnamed web control |
| Web | button | *(empty)* | 6 | Unnamed web control |
| Web | button | *(empty)* | 7 | Unnamed web control |
| Web | button | *(empty)* | 8 | Unnamed web control |
| Web | button | *(empty)* | 9 | Unnamed web control |
| Native | button | Accounting | 1 | Native chrome |
| Native | button | Active Customers | 1 | Native-only control |
| Native | button | Active Suppliers | 1 | Native-only control |
| Native | button | Administrator | 1 | Name differs |
| Native | button | Back | 1 | Native chrome |
| Native | button | Bank Balance | 1 | Native-only control |
| Native | button | Build | 1 | Native chrome |
| Native | button | Financial Reports | 1 | Native chrome |
| Native | button | Forward | 1 | Native chrome |
| Native | button | Invoice Detail | 1 | Native chrome |
| Native | button | Invoicing | 1 | Native chrome |
| Native | button | Item Search | 1 | Native chrome |
| Native | button | Orders to Bill | 1 | Native-only control |
| Native | button | Orders to Deliver | 1 | Native-only control |
| Native | button | Payments Made | 1 | Native-only control |
| Native | button | Payments Received | 1 | Native-only control |
| Native | button | Payments | 1 | Native chrome |
| Native | button | Profit and Loss | 1 | Native-only control |
| Native | button | Purchases Billed | 1 | Native-only control |
| Native | button | Purchases to Bill | 1 | Native-only control |
| Native | button | Purchases to Receive | 1 | Native-only control |
| Native | button | Reload | 1 | Native chrome |
| Native | button | Sales Counter | 1 | Native chrome |
| Native | button | Sales Invoiced | 1 | Native-only control |
| Native | button | Sales Invoices | 1 | Native chrome |
| Native | button | Search or jump to | 1 | Name differs |
| Native | button | Stock Transfer | 1 | Native chrome |
| Native | button | Support | 1 | Native chrome |
| Native | button | Total Active Items | 1 | Native-only control |
| Native | button | Total Stock Value | 1 | Native-only control |
| Native | button | Website | 1 | Native chrome |
