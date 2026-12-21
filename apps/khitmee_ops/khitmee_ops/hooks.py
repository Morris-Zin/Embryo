app_name = "khitmee_ops"
app_title = "Khitmee Ops"
app_publisher = "Khitmee"
app_description = "Counter operations, voucher printing, and fast ERPNext reports"
app_email = "admin@example.invalid"
app_license = "GNU General Public License (v3)"
app_version = "0.1.0"

# The bench CLI discovers click commands from khitmee_ops.commands in Frappe v16.
# They are intentionally not imported here: importing click/frappe command modules in hooks
# slows every web worker startup.

_profit_stock_voucher_hook = "khitmee_ops.profit_summary.store.on_stock_voucher_change"

extend_doctype_class = {
	"Sales Invoice": ["khitmee_ops.api.voucher_fastpath.CounterSalesInvoiceStatusMixin"],
	"Purchase Receipt": ["khitmee_ops.api.purchase_reads.PurchaseReceiptMixin"],
	"Purchase Invoice": ["khitmee_ops.api.purchase_reads.PurchaseReadsMixin"],
	"Item": ["khitmee_ops.api.purchase_reads.ItemChildrenMixin"],
}

doc_events = {
	"Sales Invoice": {
		"validate": "khitmee_ops.api.vouchers.sync_counter_autopay_payment",
		"before_submit": "khitmee_ops.api.stock_locks.lock_stock_voucher_before_submit",
		"before_cancel": "khitmee_ops.api.stock_locks.lock_stock_voucher_before_cancel",
		"on_submit": "khitmee_ops.profit_summary.store.on_sales_invoice_change",
		"on_cancel": "khitmee_ops.profit_summary.store.on_sales_invoice_change",
		"on_trash": "khitmee_ops.api.invoice_series.install_series_dispatchers",
	},
	"Item": {
		"after_insert": "khitmee_ops.api.search.invalidate_item_search_cache",
		"on_update": "khitmee_ops.api.search.invalidate_item_search_cache",
		"on_trash": [
			"khitmee_ops.api.search.invalidate_item_search_cache",
			"khitmee_ops.api.catalog.record_item_catalog_tombstone",
		],
		"after_rename": [
			"khitmee_ops.api.search.invalidate_item_search_cache",
			"khitmee_ops.api.catalog.record_item_catalog_tombstone",
		],
	},
	"Item Barcode": {
		"after_insert": "khitmee_ops.api.search.invalidate_item_search_cache",
		"on_update": "khitmee_ops.api.search.invalidate_item_search_cache",
		"on_trash": "khitmee_ops.api.search.invalidate_item_search_cache",
	},
	"Purchase Invoice": {
		"before_submit": "khitmee_ops.api.stock_locks.lock_purchase_invoice_stock",
		"before_cancel": "khitmee_ops.api.stock_locks.lock_stock_voucher_before_cancel",
		"on_submit": _profit_stock_voucher_hook,
		"on_cancel": _profit_stock_voucher_hook,
	},
	"Purchase Receipt": {
		"before_submit": "khitmee_ops.api.stock_locks.lock_purchase_receipt_stock",
		"before_cancel": "khitmee_ops.api.stock_locks.lock_stock_voucher_before_cancel",
		"on_submit": _profit_stock_voucher_hook,
		"on_cancel": _profit_stock_voucher_hook,
	},
	"Stock Entry": {
		"before_submit": "khitmee_ops.api.stock_locks.lock_stock_voucher_before_submit",
		"before_cancel": "khitmee_ops.api.stock_locks.lock_stock_voucher_before_cancel",
		"on_submit": _profit_stock_voucher_hook,
		"on_cancel": _profit_stock_voucher_hook,
	},
	"Stock Reconciliation": {
		"before_submit": "khitmee_ops.api.stock_locks.lock_stock_voucher_before_submit",
		"before_cancel": "khitmee_ops.api.stock_locks.lock_stock_voucher_before_cancel",
		"on_submit": _profit_stock_voucher_hook,
		"on_cancel": _profit_stock_voucher_hook,
	},
	"Delivery Note": {
		"before_submit": "khitmee_ops.api.stock_locks.lock_stock_voucher_before_submit",
		"before_cancel": "khitmee_ops.api.stock_locks.lock_stock_voucher_before_cancel",
		"on_submit": _profit_stock_voucher_hook,
		"on_cancel": _profit_stock_voucher_hook,
	},
	"Landed Cost Voucher": {
		"before_submit": "khitmee_ops.api.stock_locks.lock_stock_voucher_before_submit",
		"before_cancel": "khitmee_ops.api.stock_locks.lock_stock_voucher_before_cancel",
		"on_submit": _profit_stock_voucher_hook,
		"on_cancel": _profit_stock_voucher_hook,
	},
	"Subcontracting Receipt": {
		"before_submit": "khitmee_ops.api.stock_locks.lock_stock_voucher_before_submit",
		"before_cancel": "khitmee_ops.api.stock_locks.lock_stock_voucher_before_cancel",
		"on_submit": _profit_stock_voucher_hook,
		"on_cancel": _profit_stock_voucher_hook,
	},
	"Repost Item Valuation": {
		"on_trash": "khitmee_ops.profit_summary.store.on_repost_trash",
	},
}

scheduler_events = {
	"cron": {
		"* * * * *": ["khitmee_ops.api.sale_posting.dispatch_pending_sales"],
		"*/10 * * * *": ["khitmee_ops.profit_summary.rebuilder.process_dirty_slices_scheduled"],
		"5 0 * * *": ["khitmee_ops.profit_summary.rebuilder.enqueue_yesterday_rollover"],
		"40 2 * * *": ["khitmee_ops.profit_summary.reconcile.nightly_reconcile"],
	},
	"hourly": ["khitmee_ops.profit_summary.export_service.cleanup_expired_exports"],
}

after_request = ["khitmee_ops.api.memory.maybe_trim_heap"]
before_request = ["khitmee_ops.api.invoice_series.install_series_dispatchers"]
before_job = ["khitmee_ops.api.invoice_series.install_series_dispatchers"]
after_install = "khitmee_ops.setup.indexes.ensure_runtime_database_objects"
after_migrate = "khitmee_ops.setup.indexes.ensure_runtime_database_objects"
