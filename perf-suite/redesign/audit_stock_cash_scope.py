"""Count which sale inputs fit the experimental valuation path on a restored benchmark site."""

import json
import os
from collections import Counter
from decimal import ROUND_HALF_UP
from decimal import Decimal as D
from pathlib import Path

import frappe
from erpnext.stock.valuation import FIFOValuation, round_off_if_near_zero
from frappe.model.meta import get_field_precision
from frappe.utils import flt


def has_precision(value, scale):
    return (D(str(value)) * scale) % 1 == 0


def bin_limitations(row, default_method):
    if not row:
        return {"missing opening bin"}
    reasons = set()
    if (row.valuation_method or default_method) != "FIFO":
        reasons.add("non-FIFO valuation")
    if row.has_batch_no or row.has_serial_no or row.stock_uom != "Nos":
        reasons.add("unsupported stock metadata")
    if not has_precision(row.actual_qty, 1):
        reasons.add("fractional opening quantity")
    layers = [
        (D(str(qty)), D(str(cost)))
        for qty, cost in json.loads(row.stock_queue or "[]")
        if qty
    ]
    if any(not has_precision(qty, 1) or qty < 0 for qty, _ in layers):
        reasons.add("fractional or negative FIFO layer quantity")
    if any(not has_precision(cost, 100) or cost <= 0 for _, cost in layers):
        reasons.add("non-cent or nonpositive FIFO layer cost")
    if sum(qty for qty, _ in layers) != D(str(row.actual_qty)) or sum(
        qty * cost for qty, cost in layers
    ) != D(str(row.stock_value)):
        reasons.add("FIFO layers do not equal opening Bin")
    return reasons


def compare_opening_valuation(plan, by_key, snapshots):
    precision = get_field_precision(
        frappe.get_meta("Stock Ledger Entry").get_field("stock_value")
    )
    stored_scale = D("0.000000001")
    currency_scale = D(10) ** -precision
    touched = set()
    counts = Counter()
    samples = []
    fixtures = []
    for op in plan["operations"]:
        kind = op["type"]
        if kind == "purchase_invoice":
            continue
        warehouse = op["warehouse"]
        client_id = op["client_voucher_id"]
        movements = {}
        if kind == "sale":
            movements = {
                row["voucher_detail_ordinal"]: row
                for row in snapshots[client_id]["snapshot"]["sle"]
            }
        for index, line in enumerate(op["input"]["items"], 1):
            key = warehouse, line["item_code"]
            if kind == "sale" and key not in touched:
                row = by_key[key]
                actual = movements[f"item:{index}"]
                if actual["item_code"] != key[1] or actual["warehouse"] != key[0]:
                    raise ValueError(
                        "Stock replay movement does not match the sale line"
                    )
                qty = line["qty"]
                leaving = D(str(qty))
                queue = FIFOValuation(json.loads(row.stock_queue))
                if queue.get_total_stock_and_value()[0] < qty:
                    raise ValueError(
                        "Insufficient FIFO quantity for recorded first-touch sale"
                    )
                _, native_queue_before = queue.get_total_stock_and_value()
                queue.remove_stock(qty)
                qty_after, native_queue_after = queue.get_total_stock_and_value()
                previous = row.latest_stock_value
                unrounded_native = round_off_if_near_zero(
                    flt(previous) + (native_queue_after - native_queue_before)
                )
                native_after = flt(unrounded_native, precision) if qty_after else 0.0
                native_delta = D(str(native_after - flt(previous))).quantize(
                    stored_scale, ROUND_HALF_UP
                )
                native_rate = (
                    D(str(unrounded_native / qty_after)).quantize(
                        stored_scale, ROUND_HALF_UP
                    )
                    if qty_after
                    else None
                )
                layers = json.loads(row.stock_queue, parse_float=D)
                exact_remaining = []
                for layer_qty, cost in layers:
                    consumed = min(leaving, layer_qty)
                    if consumed < layer_qty:
                        exact_remaining.append((layer_qty - consumed, cost))
                    leaving -= consumed
                previous_exact = D(str(previous))
                layer_total_before = sum(q * cost for q, cost in layers)
                layer_total_after = sum(q * cost for q, cost in exact_remaining)
                exact_after = (
                    (
                        previous_exact + (layer_total_after - layer_total_before)
                    ).quantize(currency_scale, ROUND_HALF_UP)
                    if qty_after
                    else D(0)
                )
                naive_after = D(layer_total_after).quantize(
                    currency_scale, ROUND_HALF_UP
                )
                expected = (
                    D(actual["stock_value"]),
                    D(actual["stock_value_difference"]),
                )
                native = D(str(native_after)), native_delta
                exact = exact_after, exact_after - previous_exact
                naive = naive_after, naive_after - previous_exact
                counts["lines"] += 1
                counts["native_arithmetic_differences"] += int(native != expected)
                counts["decimal_delta_differences"] += int(exact != expected)
                counts["recomputed_layer_total_differences"] += int(naive != expected)
                counts["quantity_differences"] += int(
                    D(str(qty_after)) != D(actual["qty_after_transaction"])
                )
                if native_rate is not None:
                    counts["valuation_rate_differences"] += int(
                        native_rate != D(actual["valuation_rate"])
                    )
                if native != expected and len(samples) < 8:
                    samples.append(
                        {
                            "client_id": client_id,
                            "line": index,
                            "prior_stock_value": str(previous),
                            "unrounded_stock_value": str(unrounded_native),
                            "forecast": list(map(str, native)),
                            "expected": list(map(str, expected)),
                        }
                    )
                if os.environ.get("REDESIGN_CAPTURE_CASES") == "1":
                    fixtures.append(
                        {
                            "id": f"{client_id}:{index}",
                            "quantity": qty,
                            "stored_opening_value": str(previous_exact),
                            "opening_layers": [
                                [str(layer_qty), str(cost)]
                                for layer_qty, cost in layers
                                if layer_qty
                            ],
                            "closing_quantity": actual["qty_after_transaction"],
                            "stock_value": actual["stock_value"],
                            "stock_value_difference": actual["stock_value_difference"],
                        }
                    )
            touched.add(key)
            if kind == "transfer":
                touched.add((op["target_warehouse"], key[1]))
    return {
        "stock_value_precision": precision,
        "rounding_method": frappe.get_system_settings("rounding_method"),
        **counts,
        "native_arithmetic_examples": samples,
        **({"fixtures": fixtures} if fixtures else {}),
    }


def observe(plan):
    sales = [op for op in plan["operations"] if op["type"] == "sale"]
    warehouses = sorted({op["warehouse"] for op in sales})
    if not warehouses:
        raise ValueError("Expected the seasonal plan to contain sales")
    bins = frappe.db.sql(
        """
        WITH latest AS (
            SELECT s.item_code, s.warehouse, s.stock_queue, s.stock_value,
                   ROW_NUMBER() OVER (
                       PARTITION BY s.item_code, s.warehouse
                       ORDER BY s.posting_datetime DESC, s.creation DESC, s.name DESC
                   ) AS rank_within_bin
            FROM `tabStock Ledger Entry` s
            WHERE s.is_cancelled = 0 AND s.warehouse IN %s
        )
        SELECT b.item_code, b.warehouse, b.actual_qty, b.stock_value, i.valuation_method,
               i.stock_uom, i.has_batch_no, i.has_serial_no, l.stock_queue,
               l.stock_value AS latest_stock_value
        FROM `tabBin` b
        JOIN `tabItem` i ON i.name = b.item_code
        LEFT JOIN latest l ON l.item_code = b.item_code AND l.warehouse = b.warehouse
            AND l.rank_within_bin = 1
        WHERE b.warehouse IN %s
        """,
        (warehouses, warehouses),
        as_dict=True,
    )
    default = frappe.db.get_single_value("Stock Settings", "valuation_method")
    by_key = {(row.warehouse, row.item_code): row for row in bins}
    methods, sale_reasons, line_reasons = Counter(), Counter(), Counter()
    eligible_sales, total_lines, eligible_lines = 0, 0, 0
    for op in sales:
        case_reasons = set()
        if len({line["item_code"] for line in op["input"]["items"]}) != len(
            op["input"]["items"]
        ):
            case_reasons.add("duplicate item in sale")
        for line in op["input"]["items"]:
            row = by_key.get((op["warehouse"], line["item_code"]))
            methods[(row.valuation_method or default) if row else "missing"] += 1
            reasons = bin_limitations(row, default)
            if line["uom"] != "Nos" or not has_precision(line["qty"], 1):
                reasons.add("unsupported sale quantity or UOM")
            line_reasons.update(reasons)
            case_reasons.update(reasons)
            total_lines += 1
            eligible_lines += not reasons
        sale_reasons.update(case_reasons)
        eligible_sales += not case_reasons
    evidence = {
        "scope": "opening-stock eligibility only, before any vouchers in the mixed replay",
        "sales": len(sales),
        "sales_with_supported_opening_stock": eligible_sales,
        "sale_lines": total_lines,
        "sale_lines_with_supported_opening_stock": eligible_lines,
        "sale_lines_by_valuation_method": dict(methods),
        "sale_exclusions": dict(sale_reasons),
        "sale_line_exclusions": dict(line_reasons),
        "other_voucher_types": dict(
            Counter(op["type"] for op in plan["operations"] if op["type"] != "sale")
        ),
    }
    receipt_path = Path("/stock-receipt.json")
    if receipt_path.is_file():
        receipt = json.loads(receipt_path.read_text())
        if not (
            receipt["passed"] is True
            and receipt["ledger_order_matches"] is True
            and receipt["operations"]
            == receipt["sections_compared"]["sle"]
            == len(plan["operations"])
            and receipt["difference_count"] == 0
        ):
            raise ValueError(
                "Expected a complete stock replay receipt matching the plan"
            )
        snapshots = json.loads(Path("/candidate-snapshots.json").read_text())
        evidence["first_touch_valuation"] = compare_opening_valuation(
            plan, by_key, snapshots
        )
    return evidence


def run():
    frappe.init(
        site="bench-loadtest.localhost", sites_path="/home/frappe/frappe-bench/sites"
    )
    frappe.connect()
    try:
        if frappe.conf.db_host != "db" or set(
            frappe.get_installed_apps(_ensure_on_bench=True)
        ) != {"erpnext", "frappe"}:
            raise RuntimeError("Expected the isolated stock ERPNext oracle")
        plan = json.loads(Path("/plan.json").read_text())
        frappe.db.rollback()
        frappe.db.sql("START TRANSACTION WITH CONSISTENT SNAPSHOT, READ ONLY")
        print(json.dumps(observe(plan), indent=2))
    finally:
        frappe.db.rollback()
        frappe.destroy()


if __name__ == "__main__":
    run()
