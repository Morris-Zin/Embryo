"""Project plain FIFO receipts through their native Purchase Receipt controller."""

from functools import partial
from unittest.mock import patch

from compare_seasonal_valuation import exact_integer
from compare_stock_cash_sales import round_trip
from probe_sale_projection import (
    decimal_rate,
    post_projected_stock,
    previous_stock_row,
    read_opening,
    stock_opening,
    stock_rate,
)


def project_receipt(frappe, kernel, doc, entries):
    from erpnext.stock.stock_ledger import get_valuation_method
    from erpnext.stock.utils import get_combine_datetime
    from khitmee_ops.api.stock_locks import document_bin_pairs, lock_stock_coordinates

    if (
        doc.docstatus != 1
        or doc.is_return
        or doc.is_subcontracted
        or doc.is_internal_transfer()
        or len(entries) != len(doc.items)
        or len({item.item_code for item in doc.items}) != len(doc.items)
    ):
        raise ValueError("Expected a plain stock purchase receipt")
    lock_stock_coordinates(document_bin_pairs(doc), require_prelocked=True)
    for item, entry in zip(doc.items, entries, strict=True):
        if (
            item.name != entry.voucher_detail_no
            or item.item_code != entry.item_code
            or item.warehouse != entry.warehouse
            or item.uom != item.stock_uom
            or item.conversion_factor != 1
            or item.get("rejected_qty")
            or item.get("purchase_order")
            or entry.get("serial_and_batch_bundle")
            or entry.get("recalculate_rate")
            or entry.get("is_cancelled")
            or get_valuation_method(item.item_code, doc.company) != "FIFO"
        ):
            raise ValueError("Expected in-order, untracked FIFO receipt items")

    posting = get_combine_datetime(doc.posting_date, doc.posting_time)
    predecessors = [
        previous_stock_row(rows, posting) if rows else None
        for rows in read_opening(frappe, entries)
    ]
    inputs = [
        {
            "item_code": entry.item_code,
            "quantity": exact_integer(entry.actual_qty),
            "incoming_rate": float(entry.incoming_rate),
            "opening": stock_opening(row),
        }
        for entry, row in zip(entries, predecessors, strict=True)
    ]
    result, _ = round_trip(kernel, inputs)
    if result["type"] != "receipt_projected":
        raise ValueError("Rust rejected an eligible FIFO receipt")
    movements = result["data"]
    return {
        "stock": movements,
        "incoming_rates": [entry.incoming_rate for entry in entries],
        "stock_rates": [
            decimal_rate(
                stock_rate(line["opening"], movement, row.valuation_rate if row else 0)
            )
            for line, movement, row in zip(inputs, movements, predecessors, strict=True)
        ],
    }


def submit_replay_receipt(frappe, doc, kernel):
    from erpnext.stock.doctype.purchase_receipt.purchase_receipt import PurchaseReceipt

    if frappe.local.site != "bench-loadtest.localhost" or frappe.conf.db_host != "db":
        raise ValueError("Expected the isolated synthetic replay site")
    native = PurchaseReceipt.make_sl_entries
    projected_posts = []

    def write_receipt(receipt, entries, *args, **kwargs):
        data = project_receipt(frappe, kernel, receipt, entries)
        post_projected_stock(
            frappe,
            receipt,
            entries,
            data,
            partial(native, receipt, entries, *args, **kwargs),
            fail_after_stock=False,
        )
        projected_posts.append(receipt.name)

    with patch.object(PurchaseReceipt, "make_sl_entries", write_receipt):
        doc.submit()
    if projected_posts != [doc.name]:
        raise ValueError("Expected one projected posting for the receipt")
