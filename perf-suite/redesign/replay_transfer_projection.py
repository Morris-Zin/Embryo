"""Exercise both projected Stock Entry legs in an isolated app replay."""

import json
from functools import partial
from unittest.mock import patch

from compare_seasonal_valuation import exact_integer
from compare_stock_cash_sales import round_trip
from probe_ledger_batch import LedgerBatch
from probe_sale_projection import (
    UnsupportedProjection,
    decimal_rate,
    log_native_fallback,
    post_projected_stock,
    previous_stock_row,
    projection_data,
    read_opening,
    stock_opening,
    stock_rate,
)


def project_transfer(frappe, calculate, doc, source_entries):
    from erpnext.stock.stock_ledger import get_valuation_method
    from erpnext.stock.utils import get_combine_datetime
    from khitmee_ops.api.stock_locks import document_bin_pairs, lock_stock_coordinates

    if (
        doc.docstatus != 1
        or doc.purpose != "Material Transfer"
        or doc.get("outgoing_stock_entry")
        or doc.get("add_to_transit")
        or doc.get("additional_costs")
        or len(doc.items) != len(source_entries)
        or len({item.item_code for item in doc.items}) != len(doc.items)
    ):
        raise UnsupportedProjection("Expected a prelocked direct stock transfer", reason="transfer_shape")
    lock_stock_coordinates(document_bin_pairs(doc), require_prelocked=True)
    targets = []
    for entry, item in zip(source_entries, doc.items, strict=True):
        if (
            entry.item_code != item.item_code
            or entry.warehouse != doc.from_warehouse
            or item.t_warehouse != doc.to_warehouse
            or item.uom != item.stock_uom
            or item.conversion_factor != 1
            or entry.get("serial_and_batch_bundle")
            or entry.get("is_cancelled")
            or get_valuation_method(item.item_code, doc.company) != "FIFO"
        ):
            raise UnsupportedProjection(
                "Expected untracked FIFO transfer legs", reason="transfer_line_shape"
            )
        targets.append(
            frappe._dict(item_code=item.item_code, warehouse=item.t_warehouse)
        )

    n = len(source_entries)
    rows = read_opening(frappe, [*source_entries, *targets])
    posting = get_combine_datetime(doc.posting_date, doc.posting_time)
    source_rows = [previous_stock_row(legs, posting) for legs in rows[:n]]
    target_rows = [
        previous_stock_row(legs, posting) if legs else None for legs in rows[n:]
    ]
    inputs = [
        {
            "item_code": entry.item_code,
            "quantity": -exact_integer(entry.actual_qty),
            "source": stock_opening(source),
            "target": stock_opening(target),
        }
        for entry, source, target in zip(
            source_entries, source_rows, target_rows, strict=True
        )
    ]
    result, _ = calculate(inputs)
    projected = projection_data(result, "transfer_projected")
    arms = []
    for warehouse, key, opening, previous in (
        (doc.from_warehouse, "withdrawn", "source", source_rows),
        (doc.to_warehouse, "received", "target", target_rows),
    ):
        movements = [line[key] for line in projected]
        data = {
            "stock": movements,
            "stock_rates": [
                decimal_rate(
                    stock_rate(
                        line[opening], movement, row.valuation_rate if row else 0
                    )
                )
                for line, movement, row in zip(inputs, movements, previous, strict=True)
            ],
        }
        if key == "received":
            data["incoming_rates"] = [
                decimal_rate(line["incoming_rate"]) for line in projected
            ]
        arms.append((warehouse, data))
    return arms


def projected_transfer_writer(frappe, calculate, *, ledger_mode, fail_after_source=False, allow_native=False):
    from erpnext.stock import stock_ledger
    from erpnext.stock.doctype.stock_entry import stock_entry
    update_ledger = stock_entry.StockEntry.update_stock_ledger
    post = stock_ledger.make_sl_entries
    posted = []

    def project_ledger(doc, *args, **kwargs):
        arms = []
        next_leg = 0
        fallback = False
        ledger_batch = (
            LedgerBatch(
                frappe, verify=ledger_mode == "verify", voucher_type="Stock Entry"
            )
            if ledger_mode
            else None
        )

        def write_legs(entries, *args, **kwargs):
            nonlocal fallback, next_leg
            if fallback:
                return post(entries, *args, **kwargs)
            if not arms:
                try:
                    arms.extend(project_transfer(frappe, calculate, doc, entries))
                except ValueError as error:
                    if not allow_native:
                        raise
                    fallback = True
                    log_native_fallback("transfer", error)
                    return post(entries, *args, **kwargs)
            warehouse, data = arms[next_leg]
            expected = [item.name for item in doc.items]
            if [entry.voucher_detail_no for entry in entries] != expected or any(
                entry.warehouse != warehouse for entry in entries
            ):
                raise ValueError("Unexpected native transfer leg order")
            try:
                post_projected_stock(
                    frappe,
                    doc,
                    entries,
                    data,
                    partial(post, entries, *args, **kwargs),
                    fail_after_stock=fail_after_source and next_leg == 0,
                    ledger_batch=ledger_batch,
                )
            except UnsupportedProjection as error:
                if not allow_native or next_leg:
                    raise
                fallback = True
                log_native_fallback("transfer", error)
                return post(entries, *args, **kwargs)
            next_leg += 1

        with (
            patch.object(stock_entry, "make_sl_entries", write_legs),
            patch.object(stock_ledger, "make_sl_entries", write_legs),
        ):
            update_ledger(doc, *args, **kwargs)
        if fallback:
            return
        if next_leg != 2:
            raise ValueError("Expected both transfer legs to be published")
        posted.append(doc.name)

    return patch.object(stock_entry.StockEntry, "update_stock_ledger", project_ledger), posted


def submit_replay_transfer(
    frappe,
    operation,
    posting_date,
    kernel,
    *,
    fail_after_source=False,
    retry=False,
    ledger_mode="",
):
    from khitmee_ops.api import vouchers

    if frappe.local.site != "bench-loadtest.localhost" or frappe.conf.db_host != "db":
        raise ValueError("Expected the isolated synthetic replay site")
    if ledger_mode not in {"", "bulk", "verify"} or (ledger_mode and kernel is None):
        raise ValueError("Ledger batching requires a projected transfer")

    def submit():
        return vouchers.submit_transfer(
            operation["client_voucher_id"],
            operation["warehouse"],
            operation["target_warehouse"],
            "direct",
            items=json.dumps(operation["input"]["items"]),
        )

    with (
        patch.object(vouchers, "nowdate", return_value=posting_date),
        patch.object(vouchers, "nowtime", return_value=operation["posting_time"]),
    ):
        if kernel is None:
            result = submit()
        else:
            writer, posted = projected_transfer_writer(
                frappe, partial(round_trip, kernel), ledger_mode=ledger_mode, fail_after_source=fail_after_source
            )
            with writer:
                result = submit()
            expected = [] if retry else [result["voucher_no"]]
            if posted != expected:
                raise ValueError("Unexpected stock publication during transfer replay")
    return frappe.get_doc("Stock Entry", result["voucher_no"])
