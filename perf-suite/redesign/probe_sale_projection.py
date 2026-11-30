"""Compare Rust FIFO publication against native submit_sale in rolled-back transactions."""

import json
import time
from decimal import ROUND_HALF_UP, Decimal
from functools import partial
from unittest.mock import patch

from compare_seasonal_cash_sales import debit_credit, layers
from compare_seasonal_valuation import STOCK_NANOS_PER_UNIT, exact_integer
from compare_stock_cash_sales import journal_key, round_trip


def stock_rate(opening, movement, previous_rate):
    if not movement["qty_after"]:
        return previous_rate

    def queue_value(layers):
        total = 0.0
        for layer in layers:
            total += layer["qty"] * layer["cost"]
        return 0.0 if abs(total) < 1e-7 else total

    delta = queue_value(movement["layers_after"]) - queue_value(opening["layers"])
    value = opening["stock_value_nanos"] / STOCK_NANOS_PER_UNIT + delta
    return (0.0 if abs(value) < 1e-7 else value) / movement["qty_after"]


def decimal_rate(value):
    return Decimal(str(value)).quantize(Decimal("0.000000001"), rounding=ROUND_HALF_UP)


def read_opening(frappe, entries):
    # Read the newest two SLEs for each coordinate. Backdated transactions and
    # ambiguous ordering stay outside the append-only projection experiment.
    sql = """
        (SELECT {line} AS line_number, posting_datetime, creation, stock_queue,
                CAST(qty_after_transaction AS CHAR) AS qty_after_transaction,
                CAST(stock_value AS CHAR) AS stock_value, valuation_rate
         FROM `tabStock Ledger Entry`
         WHERE item_code = %s AND warehouse = %s AND is_cancelled = 0
         ORDER BY posting_datetime DESC, creation DESC LIMIT 2)
    """
    values = [(row.item_code, row.warehouse) for row in entries]
    branches = [sql.format(line=index) for index in range(len(values))]
    rows = frappe.db.sql(
        " UNION ALL ".join(branches),
        [field for coordinate in values for field in coordinate],
        as_dict=True,
    )
    grouped = [[] for _ in values]
    for row in rows:
        grouped[row.line_number].append(row)
    return grouped


def resolve_lines(frappe, doc, entries):
    from erpnext.stock.stock_ledger import get_valuation_method
    from erpnext.stock.utils import get_combine_datetime

    if (
        not doc.get("is_pos")
        or doc.get("is_return")
        or doc.get("taxes")
        or doc.get("discount_amount")
        or doc.get("packed_items")
        or doc.get("conversion_rate") != 1
        or doc.flags.ignore_pricing_rule
        or len(doc.items) != len(entries)
        or len({row.item_code for row in entries}) != len(entries)
    ):
        raise ValueError("Expected a plain cash-sale case")
    posting = get_combine_datetime(doc.posting_date, doc.posting_time)
    openings = read_opening(frappe, entries)
    lines = []
    valuations = []
    for item, entry, rows in zip(doc.items, entries, openings, strict=True):
        if item.item_code != entry.item_code or item.warehouse != entry.warehouse:
            raise ValueError("Sales Invoice and Stock Ledger line identities differ")
        if (
            item.uom != entry.stock_uom
            or item.conversion_factor != 1
            or entry.get("serial_and_batch_bundle")
            or entry.get("outgoing_rate")
            or entry.get("is_cancelled")
            or get_valuation_method(item.item_code, doc.company) != "FIFO"
            or not rows
        ):
            raise ValueError("Expected an in-order FIFO stock sale")
        latest, *older = sorted(
            rows, key=lambda row: (row.posting_datetime, row.creation), reverse=True
        )
        if latest.posting_datetime >= posting or any(
            (row.posting_datetime, row.creation)
            == (latest.posting_datetime, latest.creation)
            for row in older
        ):
            raise ValueError("Expected a unique opening SLE before the sale")
        lines.append(
            {
                "quantity": -exact_integer(entry.actual_qty),
                "opening_quantity": exact_integer(latest.qty_after_transaction),
                "opening": {
                    "item_code": item.item_code,
                    "rate_cents": exact_integer(str(item.rate), 100),
                    "stock_value_nanos": exact_integer(
                        latest.stock_value, STOCK_NANOS_PER_UNIT
                    ),
                    "layers": layers(latest.stock_queue),
                },
            }
        )
        valuations.append(latest.valuation_rate)
    return lines, valuations


def native_projection(frappe, doc):
    rows = frappe.db.sql(
        """
        SELECT s.item_code, CAST(s.actual_qty AS CHAR) AS actual_qty,
               CAST(s.qty_after_transaction AS CHAR) AS qty_after_transaction,
               CAST(s.stock_value_difference AS CHAR) AS stock_value_difference,
               CAST(s.stock_value AS CHAR) AS stock_value, s.stock_queue,
               CAST(s.valuation_rate AS CHAR) AS valuation_rate
        FROM `tabStock Ledger Entry` s
        INNER JOIN `tabSales Invoice Item` i ON i.name = s.voucher_detail_no
        WHERE s.voucher_type = 'Sales Invoice' AND s.voucher_no = %s
        ORDER BY i.idx
        """,
        (doc.name,),
        as_dict=True,
    )
    journal = frappe.db.get_all(
        "GL Entry",
        filters={"voucher_type": "Sales Invoice", "voucher_no": doc.name},
        fields=["account", "debit", "credit"],
    )
    return {
        "total_cents": exact_integer(str(doc.grand_total), 100),
        "paid_cents": exact_integer(str(doc.paid_amount), 100),
        "stock_rates": [Decimal(row.valuation_rate) for row in rows],
        "lines": [
            {
                "item_code": row.item_code,
                "qty": exact_integer(row.qty),
                "rate_cents": exact_integer(str(row.rate), 100),
                "amount_cents": exact_integer(str(row.amount), 100),
            }
            for row in doc.items
        ],
        "stock": [
            {
                "item_code": row.item_code,
                "qty_delta": exact_integer(row.actual_qty),
                "qty_after": exact_integer(row.qty_after_transaction),
                "value_delta_nanos": exact_integer(
                    row.stock_value_difference, STOCK_NANOS_PER_UNIT
                ),
                "value_after_nanos": exact_integer(
                    row.stock_value, STOCK_NANOS_PER_UNIT
                ),
                "layers_after": layers(row.stock_queue),
            }
            for row in rows
        ],
        "journal": sorted(
            [
                debit_credit(
                    {
                        "account": row.account,
                        "debit": str(row.debit),
                        "credit": str(row.credit),
                    },
                    doc.set_warehouse,
                )
                for row in journal
            ],
            key=journal_key,
        ),
    }


def post_projected_stock(frappe, doc, entries, projected, native):
    from erpnext.stock import stock_ledger
    from erpnext.stock.doctype.inventory_dimension.inventory_dimension import (
        get_inventory_dimensions,
    )
    from frappe.utils import now

    if not doc.flags.khitmee_stock_prelocked or get_inventory_dimensions():
        raise ValueError(
            "Projection requires prelocked stock with no inventory dimensions"
        )
    if frappe.db.exists("Stock Reservation Entry", {"docstatus": 1}):
        raise ValueError(
            "Projection requires a fixture without active stock reservations"
        )
    if any(
        entry.get("is_adjustment_entry")
        or entry.get("serial_no")
        or entry.get("batch_no")
        for entry in entries
    ):
        raise ValueError("Unsupported stock-ledger entry")
    updates = {
        entry.voucher_detail_no: (movement, rate)
        for entry, movement, rate in zip(
            entries, projected["stock"], projected["stock_rates"], strict=True
        )
    }
    if len(updates) != len(entries):
        raise ValueError("Expected one movement per Sales Invoice Item")

    def repost(
        args, allow_negative_stock=False, via_landed_cost_voucher=False, cancelled=False
    ):
        if (
            allow_negative_stock
            or via_landed_cost_voucher
            or cancelled
            or args.voucher_type != doc.doctype
            or args.voucher_no != doc.name
            or args.get("reserved_stock")
        ):
            raise ValueError("Unexpected repost state in projection probe")
        movement, rate = updates.pop(args.voucher_detail_no)
        if (
            args.item_code != movement["item_code"]
            or args.actual_qty != movement["qty_delta"]
        ):
            raise ValueError("Native stock entry differs from its projected movement")
        qty = movement["qty_after"]
        value = Decimal(movement["value_after_nanos"]) / STOCK_NANOS_PER_UNIT
        difference = Decimal(movement["value_delta_nanos"]) / STOCK_NANOS_PER_UNIT
        queue = [
            [float(layer["qty"]), layer["cost"]] for layer in movement["layers_after"]
        ]
        if not qty:
            # ERPNext retains the predecessor valuation rate as a zero-quantity layer.
            queue = [[0, float(rate)]]
        frappe.db.set_value(
            "Stock Ledger Entry",
            args.name,
            {
                "incoming_rate": 0,
                "valuation_rate": rate,
                "qty_after_transaction": qty,
                "stock_value": value,
                "stock_value_difference": difference,
                "stock_queue": json.dumps(queue),
                "modified": now(),
            },
            update_modified=False,
        )
        stock_ledger.update_bin_columns(
            stock_ledger.get_or_make_bin(args.item_code, args.warehouse),
            {"actual_qty": qty, "stock_value": value, "valuation_rate": rate},
        )

    # Native creation, validation, Bin quantity updates, and accounting still run.
    with patch.object(stock_ledger, "repost_current_voucher", repost):
        native()
    if updates:
        raise ValueError("Native sale did not consume every projected movement")


def read_published_rows(frappe, parity, doc, result, bin_before):
    # ERPNext assigns fresh row names and timestamps on each replay.
    rows = frappe.db.sql(
        """
        SELECT s.item_code, s.warehouse, s.stock_queue, s.incoming_rate, s.outgoing_rate,
               CAST(s.valuation_rate AS CHAR), CAST(s.stock_value_difference AS CHAR),
               CAST(s.stock_value AS CHAR), s.qty_after_transaction, s.actual_qty
        FROM `tabStock Ledger Entry` s
        INNER JOIN `tabSales Invoice Item` i ON i.name = s.voucher_detail_no
        WHERE s.voucher_type = 'Sales Invoice' AND s.voucher_no = %s
        ORDER BY i.idx
        """,
        (doc.name,),
    )
    payments = frappe.db.sql(
        """
        SELECT account, party, party_type, voucher_type, against_voucher_type,
               against_voucher_no, CAST(amount AS CHAR), CAST(amount_in_account_currency AS CHAR),
               account_currency, delinked
        FROM `tabPayment Ledger Entry`
        WHERE voucher_type = 'Sales Invoice' AND voucher_no = %s
        ORDER BY account, party, against_voucher_no, amount
        """,
        (doc.name,),
    )
    return {
        "invoice": parity.capture_sale_invoice(frappe, doc.name, bin_before),
        "stock": [(*row[:2], json.loads(row[2]), *row[3:]) for row in rows],
        "payments": payments,
        "response": result,
    }


def compare_sale(frappe, parity, kernel, submit, pairs, *, apply=False):
    from erpnext.controllers.stock_controller import StockController

    native = StockController.make_sl_entries
    observations = []
    bin_before = parity.bin_rows(frappe, pairs)

    def observe(doc, entries, *args, **kwargs):
        started = time.perf_counter()
        lines, valuations = resolve_lines(frappe, doc, entries)
        read_seconds = time.perf_counter() - started
        result, projection_ms = round_trip(kernel, lines)
        if result["type"] != "sale_projected":
            raise ValueError("Rust rejected an eligible rollback-only sale")
        data = result["data"]
        data["stock_rates"] = [
            decimal_rate(stock_rate(line["opening"], movement, rate))
            for line, movement, rate in zip(
                lines, data["stock"], valuations, strict=True
            )
        ]
        started = time.perf_counter()
        post = partial(native, doc, entries, *args, **kwargs)
        if apply:
            post_projected_stock(frappe, doc, entries, data, post)
        else:
            post()
        observations.append(
            (doc, read_seconds, data, projection_ms, time.perf_counter() - started)
        )

    started = time.perf_counter()
    with patch.object(StockController, "make_sl_entries", observe):
        result = submit()
    submit_seconds = time.perf_counter() - started
    ((doc, read_seconds, projected, projection_ms, stock_seconds),) = observations
    if result["voucher_no"] != doc.name:
        raise ValueError("submit_sale returned a different invoice")
    projected["journal"].sort(key=journal_key)
    expected = native_projection(frappe, doc)
    differences = [
        field for field, value in expected.items() if value != projected[field]
    ]
    receipt = {
        "lines": len(doc.items),
        "opening_read_ms": 1000 * read_seconds,
        "projection_round_trip_ms": projection_ms,
        "stock_post_ms": 1000 * stock_seconds,
        "submit_sale_ms": 1000 * submit_seconds,
        "differences": differences,
        "passed": not differences,
    }
    return receipt, read_published_rows(frappe, parity, doc, result, bin_before)


def run_probe(frappe, parity, kernel, operations, *, apply=False):
    from khitmee_ops.api.vouchers import submit_sale

    if frappe.local.site != "bench-loadtest.localhost" or frappe.conf.db_host != "db":
        raise ValueError("Expected the isolated synthetic perf site")
    receipts = []
    with parity.CommitGuard(frappe):
        for operation in operations:
            sale = operation["input"]
            submit = partial(
                submit_sale,
                operation["client_voucher_id"],
                operation["warehouse"],
                sale["customer"],
                sale["price_list"],
                json.dumps(sale["items"]),
                payment_mode=sale["payment_mode"],
            )
            pairs = [
                (row["item_code"], operation["warehouse"]) for row in sale["items"]
            ]
            results = []
            for publish in (False, True) if apply else (False,):
                frappe.set_user(operation["actor_user"])
                try:
                    results.append(
                        compare_sale(
                            frappe, parity, kernel, submit, pairs, apply=publish
                        )
                    )
                finally:
                    frappe.db.rollback()
                    parity.clear_document_cache(frappe)
            native, snapshot = results[0]
            if apply:
                candidate, candidate_snapshot = results[1]
                differences = [
                    key for key in snapshot if snapshot[key] != candidate_snapshot[key]
                ]
                native["projected_writer"] = candidate
                native["publication_differences"] = differences
                native["passed"] = (
                    native["passed"] and candidate["passed"] and not differences
                )
            receipts.append(native)
    return receipts
