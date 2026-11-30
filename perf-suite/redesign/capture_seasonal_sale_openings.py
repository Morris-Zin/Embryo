"""Read the exact FIFO predecessors of the mixed seasonal stock replay."""

import json
from collections import defaultdict

import frappe

STOCK_TYPES = {
    "sale": "Sales Invoice",
    "transfer": "Stock Entry",
    "purchase_receipt": "Purchase Receipt",
}


def capture(events):
    vouchers = {
        (STOCK_TYPES[event["type"]], event["voucher_no"]): event["client_voucher_id"]
        for event in events
        if event["type"] in STOCK_TYPES and event["event"] == "voucher_complete"
    }
    if not vouchers:
        raise ValueError("The replay produced no stock vouchers")
    frappe.init(
        site="bench-loadtest.localhost", sites_path="/home/frappe/frappe-bench/sites"
    )
    frappe.connect()
    try:
        if frappe.conf.db_host != "db" or set(
            frappe.get_installed_apps(_ensure_on_bench=True)
        ) != {"erpnext", "frappe"}:
            raise RuntimeError("Expected the isolated unmodified ERPNext oracle")
        frappe.db.rollback()
        frappe.db.sql("START TRANSACTION WITH CONSISTENT SNAPSHOT, READ ONLY")
        rows = frappe.db.sql(
            """
            WITH ordered_sle AS (
                SELECT s.*,
                       LAG(s.stock_queue) OVER stock_order AS opening_queue,
                       LAG(s.qty_after_transaction) OVER stock_order AS opening_qty,
                       LAG(s.valuation_rate) OVER stock_order AS opening_valuation_rate,
                       LAG(s.stock_value) OVER stock_order AS opening_value,
                       LAG(s.tie_count) OVER stock_order AS opening_tie_count
                FROM (
                    SELECT *,
                           COUNT(*) OVER (
                              PARTITION BY item_code, warehouse, posting_datetime, creation
                           ) AS tie_count
                    FROM `tabStock Ledger Entry`
                    WHERE is_cancelled = 0
                ) s
                WINDOW stock_order AS (
                    PARTITION BY s.item_code, s.warehouse ORDER BY s.posting_datetime, s.creation
                )
            )
            SELECT o.voucher_type, o.voucher_no, o.item_code, o.warehouse,
                   COALESCE(i.idx, t.idx, p.idx) AS idx, COALESCE(i.rate, t.valuation_rate, p.rate) AS rate,
                   o.opening_queue, o.opening_value, o.opening_qty, o.opening_valuation_rate,
                   o.actual_qty, o.qty_after_transaction,
                   o.incoming_rate, o.outgoing_rate, o.valuation_rate,
                   o.stock_value, o.stock_value_difference, o.stock_queue,
                   (o.tie_count > 1 OR o.opening_tie_count > 1) AS ambiguous
            FROM ordered_sle o
            LEFT JOIN `tabSales Invoice Item` i
                ON o.voucher_type = 'Sales Invoice' AND i.parent = o.voucher_no AND i.name = o.voucher_detail_no
            LEFT JOIN `tabStock Entry Detail` t
                ON o.voucher_type = 'Stock Entry' AND t.parent = o.voucher_no AND t.name = o.voucher_detail_no
            LEFT JOIN `tabPurchase Receipt Item` p
                ON o.voucher_type = 'Purchase Receipt' AND p.parent = o.voucher_no AND p.name = o.voucher_detail_no
            WHERE o.voucher_type IN %s AND o.voucher_no IN %s
            ORDER BY o.voucher_no, idx, o.actual_qty
            """,
            (tuple(STOCK_TYPES.values()), tuple(voucher for _, voucher in vouchers)),
            as_dict=True,
        )
        results = defaultdict(list)
        for row in rows:
            if row.pop("ambiguous") or row.idx is None:
                raise ValueError(
                    "Ambiguous stock predecessor or unmatched voucher line"
                )
            if row.opening_qty is None:
                row.update(
                    opening_queue="[]",
                    opening_qty=0,
                    opening_value=0,
                    opening_valuation_rate=0,
                )
            identity = row.pop("voucher_type"), row.pop("voucher_no")
            results[vouchers[identity]].append(row)
        if set(results) != set(vouchers.values()):
            raise ValueError("Missing closing Stock Ledger Entries")
        return results
    finally:
        frappe.db.rollback()
        frappe.destroy()


def write_capture(events):
    mixed = capture(events)
    sales = {
        event["client_voucher_id"]
        for event in events
        if event["type"] == "sale" and event["event"] == "voucher_complete"
    }
    print(
        "SEASONAL_SALE_OPENINGS "
        + json.dumps({key: mixed[key] for key in sorted(sales)}, default=str),
        flush=True,
    )
    print("SEASONAL_STOCK_OPENINGS " + json.dumps(mixed, default=str), flush=True)
