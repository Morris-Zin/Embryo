//! Canonical MariaDB table and index names verified against live `khitmee-perf`
//! (ERPNext 16.60.0 / Frappe 16.60.2 / MariaDB 11.8.9).

// Core ERPNext transactional tables
pub const TAB_SALES_INVOICE: &str = "tabSales Invoice";
pub const TAB_SALES_INVOICE_ITEM: &str = "tabSales Invoice Item";
pub const TAB_SALES_INVOICE_PAYMENT: &str = "tabSales Invoice Payment";
pub const TAB_STOCK_ENTRY: &str = "tabStock Entry";
pub const TAB_STOCK_ENTRY_DETAIL: &str = "tabStock Entry Detail";
pub const TAB_STOCK_LEDGER_ENTRY: &str = "tabStock Ledger Entry";
pub const TAB_BIN: &str = "tabBin";
pub const TAB_GL_ENTRY: &str = "tabGL Entry";
pub const TAB_PAYMENT_LEDGER_ENTRY: &str = "tabPayment Ledger Entry";
pub const TAB_SERIES: &str = "tabSeries";

// Core ERPNext master & reference tables
pub const TAB_ITEM: &str = "tabItem";
pub const TAB_ITEM_DEFAULT: &str = "tabItem Default";
pub const TAB_ITEM_BARCODE: &str = "tabItem Barcode";
pub const TAB_ITEM_PRICE: &str = "tabItem Price";
pub const TAB_UOM: &str = "tabUOM";
pub const TAB_UOM_CONVERSION_DETAIL: &str = "tabUOM Conversion Detail";
pub const TAB_UOM_CONVERSION_FACTOR: &str = "tabUOM Conversion Factor";
pub const TAB_CUSTOMER: &str = "tabCustomer";
pub const TAB_WAREHOUSE: &str = "tabWarehouse";
pub const TAB_COMPANY: &str = "tabCompany";
pub const TAB_MODE_OF_PAYMENT: &str = "tabMode of Payment";
pub const TAB_MODE_OF_PAYMENT_ACCOUNT: &str = "tabMode of Payment Account";
pub const TAB_ACCOUNT: &str = "tabAccount";
pub const TAB_FISCAL_YEAR: &str = "tabFiscal Year";
pub const TAB_FISCAL_YEAR_COMPANY: &str = "tabFiscal Year Company";
pub const TAB_PRICE_LIST: &str = "tabPrice List";
pub const TAB_PRODUCT_BUNDLE: &str = "tabProduct Bundle";
pub const TAB_PRODUCT_BUNDLE_ITEM: &str = "tabProduct Bundle Item";
pub const TAB_STOCK_RESERVATION_ENTRY: &str = "tabStock Reservation Entry";
pub const TAB_STOCK_RECONCILIATION: &str = "tabStock Reconciliation";
pub const TAB_PRICING_RULE: &str = "tabPricing Rule";
pub const TAB_SINGLES: &str = "tabSingles";
pub const TAB_DELETED_DOCUMENT: &str = "tabDeleted Document";
pub const TAB_REPOST_ITEM_VALUATION: &str = "tabRepost Item Valuation";
pub const TAB_PURCHASE_RECEIPT: &str = "tabPurchase Receipt";
pub const TAB_PURCHASE_INVOICE: &str = "tabPurchase Invoice";

// Frappe auth & permissions tables
pub const TAB_SESSIONS: &str = "tabSessions";
pub const TAB_USER: &str = "tabUser";
pub const TAB_HAS_ROLE: &str = "tabHas Role";
pub const TAB_DOCPERM: &str = "tabDocPerm";
pub const TAB_CUSTOM_DOCPERM: &str = "tabCustom DocPerm";
pub const TAB_USER_PERMISSION: &str = "tabUser Permission";
pub const TAB_DOCSHARE: &str = "tabDocShare";

// khitmee_ops custom tables
pub const TAB_KHITMEE_IDEMPOTENCY_LOG: &str = "tabKhitmee Idempotency Log";
pub const TAB_KHITMEE_CATALOG_TOMBSTONE: &str = "tabKhitmee Catalog Tombstone";
pub const TAB_KHITMEE_INVOICE_SERIES_RESERVATION: &str = "tabKhitmee Invoice Series Reservation";
pub const TAB_DAILY_PROFIT_BY_SHOP: &str = "tabDaily Profit by Shop";
pub const TAB_KHITMEE_PROFIT_DAY_STATE: &str = "tabKhitmee Profit Day State";
pub const TAB_KHITMEE_PROFIT_DIRTY_RANGE: &str = "tabKhitmee Profit Dirty Range";
pub const TAB_KHITMEE_PROFIT_REPLAY_CANDIDATE: &str = "tabKhitmee Profit Replay Candidate";
pub const TAB_KHITMEE_PROFIT_EXPORT_LOG: &str = "tabKhitmee Profit Export Log";
pub const TAB_KHITMEE_SALE_POSTING_REQUEST: &str = "tabKhitmee Sale Posting Request";

// Critical verified MariaDB indexes for FORCE INDEX hints
pub const IDX_BIN_UNIQUE_ITEM_WAREHOUSE: &str = "unique_item_warehouse";
pub const IDX_SLE_ITEM_WH_DT_CREATION: &str = "item_code_warehouse_posting_datetime_creation_index";
pub const IDX_SLE_COMPANY_POSTING_CREATION: &str = "khitmee_sle_company_posting_creation";
pub const IDX_SI_CO_DS_RET_DATE: &str = "khitmee_si_co_ds_ret_date";
pub const IDX_SII_PARENT_WAREHOUSE: &str = "khitmee_sii_parent_warehouse";
pub const IDX_GL_COMPANY_POSTING_DATE: &str = "khitmee_gl_company_posting_date";
