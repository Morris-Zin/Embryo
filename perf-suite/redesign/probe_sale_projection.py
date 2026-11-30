"""Compare Rust FIFO publication against native submit_sale in rolled-back transactions."""

import json
import time
from decimal import ROUND_HALF_UP, Decimal
from functools import partial
from unittest.mock import patch

from compare_seasonal_cash_sales import debit_credit, layers
from compare_seasonal_valuation import (
    STOCK_NANOS_PER_UNIT,
    UnsupportedPrecision,
    exact_integer,
)
from compare_stock_cash_sales import journal_key, round_trip


class InjectedPostingFailure(RuntimeError):
    pass


class UnsupportedProjection(ValueError):
    """The document requires native posting before any projected writes."""

    def __init__(self, message, *, reason="unsupported_stock_entry"):
        super().__init__(message)
        self.reason = reason


def log_native_fallback(kind, error):
    reason = error.reason if isinstance(error, UnsupportedProjection) else "unclassified"
    if isinstance(error, UnsupportedPrecision):
        reason = "unsupported_precision"
    print(f"APP_HTTP_PROJECTION {kind} native reason={reason}", flush=True)


def projection_data(result, expected):
    if result["type"] == expected:
        return result["data"]
    reason = "unexpected_kernel_response"
    if result["type"] == "rejected":
        reason = "kernel_rejected"
        if result["data"] in ("invalid_input", "insufficient_stock", "amount_overflow", "invalid_inventory_state"):
            reason = f"kernel_{result['data']}"
    raise UnsupportedProjection("Kernel did not return a stock projection", reason=reason)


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


def project_stock(frappe, calculate, doc, entries):
    started = time.perf_counter()
    lines, valuations = resolve_lines(frappe, doc, entries)
    read_seconds = time.perf_counter() - started
    result, projection_ms = calculate(lines)
    data = projection_data(result, "sale_projected")
    data["stock_rates"] = [
        decimal_rate(stock_rate(line["opening"], movement, rate))
        for line, movement, rate in zip(lines, data["stock"], valuations, strict=True)
    ]
    return data, read_seconds, projection_ms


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


def previous_stock_row(rows, posting):
    if not rows:
        raise UnsupportedProjection("Expected an opening Stock Ledger Entry", reason="missing_opening")
    latest, *older = sorted(
        rows, key=lambda row: (row.posting_datetime, row.creation), reverse=True
    )
    if latest.posting_datetime == posting:
        raise UnsupportedProjection(
            "Expected an opening SLE before posting", reason="same_posting_time"
        )
    if latest.posting_datetime > posting:
        raise UnsupportedProjection("Expected an opening SLE before posting", reason="backdated")
    if any(
        (row.posting_datetime, row.creation)
        == (latest.posting_datetime, latest.creation)
        for row in older
    ):
        raise UnsupportedProjection(
            "Expected a unique opening SLE before posting", reason="ambiguous_opening"
        )
    return latest


def stock_opening(row):
    if row is None:
        return {"quantity": 0, "stock_value_nanos": 0, "layers": []}
    return {
        "quantity": exact_integer(row.qty_after_transaction),
        "stock_value_nanos": exact_integer(row.stock_value, STOCK_NANOS_PER_UNIT),
        "layers": layers(row.stock_queue),
    }


def resolve_lines(frappe, doc, entries):
    from erpnext.stock.stock_ledger import get_valuation_method
    from erpnext.stock.utils import get_combine_datetime
    from khitmee_ops.api.stock_locks import lock_stock_coordinates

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
        raise UnsupportedProjection("Expected a plain cash-sale case", reason="sale_shape")
    lock_stock_coordinates(
        [(entry.item_code, entry.warehouse) for entry in entries],
        require_prelocked=True,
        ordinary_sale=True,
        company=doc.company,
    )
    posting = get_combine_datetime(doc.posting_date, doc.posting_time)
    openings = read_opening(frappe, entries)
    lines = []
    valuations = []
    for item, entry, rows in zip(doc.items, entries, openings, strict=True):
        if item.item_code != entry.item_code or item.warehouse != entry.warehouse:
            raise UnsupportedProjection(
                "Sales Invoice and Stock Ledger line identities differ", reason="sale_line_identity"
            )
        if (
            item.uom != entry.stock_uom
            or item.conversion_factor != 1
            or entry.get("serial_and_batch_bundle")
            or entry.get("outgoing_rate")
            or entry.get("is_cancelled")
            or get_valuation_method(item.item_code, doc.company) != "FIFO"
        ):
            raise UnsupportedProjection("Expected an untracked FIFO stock sale", reason="sale_line_shape")
        latest = previous_stock_row(rows, posting)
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


def write_projected_bins(frappe, updates):
    from erpnext.stock.doctype.bin.bin import (
        PROJECTED_QTY_ADDITIONS,
        PROJECTED_QTY_DEDUCTIONS,
    )
    from frappe.utils import flt

    detail_fields = (*PROJECTED_QTY_ADDITIONS[1:], *PROJECTED_QTY_DEDUCTIONS)
    rows = frappe.db.get_all(
        "Bin",
        filters={"name": ("in", sorted(updates))},
        fields=["name", *detail_fields],
    )
    if {row.name for row in rows} != updates.keys():
        raise ValueError("Missing Bin in projection probe")
    for row in rows:
        values = updates[row.name]
        projected = float(values["actual_qty"])
        for field in PROJECTED_QTY_ADDITIONS[1:]:
            projected += flt(row[field])
        for field in PROJECTED_QTY_DEDUCTIONS:
            projected -= flt(row[field])
        values.update(
            projected_qty=projected,
            **{
                field: flt(row[field])
                for field in (*PROJECTED_QTY_ADDITIONS[1:], "reserved_qty")
            },
        )
    frappe.db.bulk_update("Bin", updates)
    for name in updates:
        frappe.clear_document_cache("Bin", name)


def post_projected_stock(
    frappe, doc, entries, projected, native, *, fail_after_stock, ledger_batch=None
):
    from erpnext.stock import stock_ledger
    from erpnext.stock.doctype.inventory_dimension.inventory_dimension import (
        get_inventory_dimensions,
    )
    from khitmee_ops.api.stock_locks import lock_stock_coordinates

    lock_stock_coordinates(
        [(entry.item_code, entry.warehouse) for entry in entries],
        require_prelocked=True,
        ordinary_sale=doc.doctype == "Sales Invoice",
        company=doc.company,
    )
    if get_inventory_dimensions():
        raise UnsupportedProjection(
            "Projection requires prelocked stock with no inventory dimensions",
            reason="inventory_dimensions",
        )
    if frappe.db.exists("Stock Reservation Entry", {"docstatus": 1}):
        raise UnsupportedProjection(
            "Projection requires a fixture without active stock reservations",
            reason="active_stock_reservations",
        )
    if any(
        entry.get("is_adjustment_entry")
        or entry.get("serial_no")
        or entry.get("batch_no")
        for entry in entries
    ):
        raise UnsupportedProjection("Unsupported stock-ledger entry")
    incoming_rates = projected.get("incoming_rates", (0,) * len(entries))
    updates = {
        entry.voucher_detail_no: (entry.warehouse, movement, rate, incoming)
        for entry, movement, rate, incoming in zip(
            entries,
            projected["stock"],
            projected["stock_rates"],
            incoming_rates,
            strict=True,
        )
    }
    if len(updates) != len(entries):
        raise ValueError("Expected one movement per voucher line in this leg")

    make_entry = stock_ledger.make_entry
    dimension_checks = stock_ledger.validate_future_dimension_balances
    written = set()
    bin_updates = {}

    def insert_sle(args, *positional, **keywords):
        _, movement, rate, incoming = updates[args.voucher_detail_no]
        qty = movement["qty_after"]
        value = Decimal(movement["value_after_nanos"]) / STOCK_NANOS_PER_UNIT
        difference = Decimal(movement["value_delta_nanos"]) / STOCK_NANOS_PER_UNIT
        queue = [
            [float(layer["qty"]), layer["cost"]] for layer in movement["layers_after"]
        ]
        if not qty:
            # ERPNext retains the predecessor valuation rate as a zero-quantity layer.
            queue = [[0, float(rate)]]
        args.update(
            incoming_rate=incoming,
            valuation_rate=rate,
            qty_after_transaction=qty,
            stock_value=value,
            stock_value_difference=difference,
            stock_queue=json.dumps(queue),
        )
        if ledger_batch is not None:
            return ledger_batch.make_entry(make_entry, args, *positional, **keywords)
        return make_entry(args, *positional, **keywords)

    def check_repost(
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
        warehouse, movement, _, _ = updates[args.voucher_detail_no]
        if (
            args.warehouse != warehouse
            or args.item_code != movement["item_code"]
            or args.actual_qty != movement["qty_delta"]
        ):
            raise ValueError("Native stock entry differs from its projected movement")

    def stage_bin(name, args):
        _, movement, rate, _ = updates[args.voucher_detail_no]
        if name in bin_updates or any(
            args.get(field)
            for field in ("ordered_qty", "reserved_qty", "indented_qty", "planned_qty")
        ):
            raise ValueError("Unexpected Bin quantity adjustment in projection probe")
        written.add(args.voucher_detail_no)
        bin_updates[name] = {
            "actual_qty": movement["qty_after"],
            "stock_value": Decimal(movement["value_after_nanos"])
            / STOCK_NANOS_PER_UNIT,
            "valuation_rate": rate,
        }

    def publish_bins(docs, defer=False):
        if written != updates.keys():
            raise ValueError("Native posting did not consume every projected movement")
        if ledger_batch is not None:
            ledger_batch.flush()
        write_projected_bins(frappe, bin_updates)
        if fail_after_stock:
            raise InjectedPostingFailure(doc.name)
        dimension_checks(docs, defer=defer)

    # Native SLE creation, document validations, and accounting run around the projection.
    with (
        patch.object(stock_ledger, "make_entry", insert_sle),
        patch.object(stock_ledger, "repost_current_voucher", check_repost),
        patch.object(stock_ledger, "update_bin_qty", stage_bin),
        patch.object(stock_ledger, "validate_future_dimension_balances", publish_bins),
    ):
        native()
    if written != updates.keys():
        raise ValueError("Native posting did not consume every projected movement")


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


def compare_sale(
    frappe, parity, kernel, submit, pairs, *, apply, fail_after_stock=False
):
    from erpnext.controllers.stock_controller import StockController

    native = StockController.make_sl_entries
    observations = []
    bin_before = parity.bin_rows(frappe, pairs)

    def observe(doc, entries, *args, **kwargs):
        started = time.perf_counter()
        cpu_started = time.process_time()
        data, read_seconds, projection_ms = project_stock(
            frappe, partial(round_trip, kernel), doc, entries
        )
        diagnostic_cpu = time.process_time() - cpu_started
        diagnostic_seconds = time.perf_counter() - started
        started = time.perf_counter()
        post = partial(native, doc, entries, *args, **kwargs)
        if apply:
            post_projected_stock(
                frappe, doc, entries, data, post, fail_after_stock=fail_after_stock
            )
        else:
            post()
        observations.append(
            (
                doc,
                read_seconds,
                data,
                projection_ms,
                time.perf_counter() - started,
                diagnostic_cpu,
                diagnostic_seconds,
            )
        )

    started = time.perf_counter()
    cpu_started = time.process_time()
    with patch.object(StockController, "make_sl_entries", observe):
        result = submit()
    submit_seconds = time.perf_counter() - started
    submit_cpu = time.process_time() - cpu_started
    (
        (
            doc,
            read_seconds,
            projected,
            projection_ms,
            stock_seconds,
            diagnostic_cpu,
            diagnostic_seconds,
        ),
    ) = observations
    if fail_after_stock:
        raise AssertionError("Expected failure after writing stock and Bins")
    if not apply:
        submit_seconds -= diagnostic_seconds
        submit_cpu -= diagnostic_cpu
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
        "submit_sale_process_cpu_ms": 1000 * submit_cpu,
        "differences": differences,
        "passed": not differences,
    }
    return receipt, read_published_rows(frappe, parity, doc, result, bin_before)


def run_probe(frappe, parity, kernel, operations, *, rounds):
    from khitmee_ops.api.vouchers import submit_sale

    if frappe.local.site != "bench-loadtest.localhost" or frappe.conf.db_host != "db":
        raise ValueError("Expected the isolated synthetic perf site")
    if not operations or rounds < 1:
        raise ValueError("Expected at least one sale and one round")
    receipts = []
    rollback_verified = False
    with parity.CommitGuard(frappe):
        for index, operation in enumerate(operations * rounds):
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
            if index == len(operations) - 1:
                frappe.set_user(operation["actor_user"])
                before = parity.bin_rows(frappe, pairs)
                before_counts = parity.persisted_table_counts(frappe)
                try:
                    compare_sale(
                        frappe,
                        parity,
                        kernel,
                        submit,
                        pairs,
                        apply=True,
                        fail_after_stock=True,
                    )
                except InjectedPostingFailure as error:
                    voucher = str(error)
                finally:
                    frappe.db.rollback()
                    parity.clear_document_cache(frappe)
                rollback_verified = (
                    not frappe.db.exists("Sales Invoice", voucher)
                    and before == parity.bin_rows(frappe, pairs)
                    and before_counts == parity.persisted_table_counts(frappe)
                )
            results = {}
            round_number = index // len(operations)
            for publish in (True, False) if round_number % 2 else (False, True):
                frappe.set_user(operation["actor_user"])
                try:
                    results[publish] = compare_sale(
                        frappe, parity, kernel, submit, pairs, apply=publish
                    )
                finally:
                    frappe.db.rollback()
                    parity.clear_document_cache(frappe)
            native, snapshot = results[False]
            candidate, candidate_snapshot = results[True]
            differences = [
                key for key in snapshot if snapshot[key] != candidate_snapshot[key]
            ]
            native["round"] = round_number + 1
            native["projected_writer"] = candidate
            native["publication_differences"] = differences
            native["passed"] = (
                native["passed"] and candidate["passed"] and not differences
            )
            receipts.append(native)
    return receipts, rollback_verified
