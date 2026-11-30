"""Submit recorded sales through Khitmee in a disposable serial replay."""

import json
from contextlib import ExitStack
from functools import partial
from unittest.mock import patch

from compare_stock_cash_sales import round_trip
from probe_sale_projection import post_projected_stock, project_stock


def submit_replay_sale(
    frappe, operation, posting_date, kernel, ledger_mode="", *, fail_after_stock=False
):
    from erpnext.controllers.stock_controller import StockController
    from khitmee_ops.api import vouchers

    if frappe.local.site != "bench-loadtest.localhost" or frappe.conf.db_host != "db":
        raise ValueError("Expected the isolated synthetic replay site")
    if vouchers.sale_posting.enabled():
        raise ValueError("Serial replay requires synchronous voucher submission")

    native = StockController.make_sl_entries
    posted = []

    def projected(doc, entries, *args, **kwargs):
        data, _, _ = project_stock(frappe, partial(round_trip, kernel), doc, entries)
        ledger_batch = None
        if ledger_mode:
            from probe_ledger_batch import LedgerBatch

            ledger_batch = LedgerBatch(frappe, verify=ledger_mode == "verify")
        post_projected_stock(
            frappe,
            doc,
            entries,
            data,
            partial(native, doc, entries, *args, **kwargs),
            fail_after_stock=fail_after_stock,
            ledger_batch=ledger_batch,
        )
        posted.append(doc.name)

    inputs = operation["input"]
    with ExitStack() as stack:
        # The same pinned seconds give both arms the exact per-item replay order.
        stack.enter_context(
            patch.object(vouchers, "nowdate", return_value=posting_date)
        )
        stack.enter_context(
            patch.object(vouchers, "nowtime", return_value=operation["posting_time"])
        )
        if kernel is not None:
            stack.enter_context(
                patch.object(StockController, "make_sl_entries", projected)
            )
        result = vouchers.submit_sale(
            operation["client_voucher_id"],
            operation["warehouse"],
            inputs["customer"],
            inputs["price_list"],
            json.dumps(inputs["items"]),
            payment_mode=inputs["payment_mode"],
        )
    if kernel is not None and posted != [result["voucher_no"]]:
        raise ValueError("Expected exactly one projected sale")
    return frappe.get_doc("Sales Invoice", result["voucher_no"])
