"""Capture an independent cash-sale projection on a restored stock ERPNext bench."""

import json
import random
import resource
import time
from collections import defaultdict
from decimal import Decimal

import frappe
from frappe.utils import nowdate, nowtime


COMPANY = "Khit Me Distribution"
WAREHOUSE = "Shop 2 - KMD"
CUSTOMER = "KM-CUST-0001"
PRICE_LIST = "Standard Selling"
ACTOR = "cloud-cashier@seasonal.invalid"
ITEM_PREFIX = "REDESIGN-CASH-"
ACCOUNT_MAP = {
    "Cash - KMD": "cash",
    "Debtors - KMD": "receivables",
    "Sales - KMD": "sales",
    "Cost of Goods Sold - KMD": "cost_of_goods_sold",
    "Stock - Shop 2 - KMD": "stock",
}


def integer(value, scale=1):
    exact = Decimal(str(value)) * scale
    if exact != exact.to_integral_value():
        raise ValueError(f"Unexpected precision for {value} at scale {scale}")
    return int(exact)


def initial_items():
    prices = defaultdict(list)
    for row in frappe.db.get_all(
        "Item Price",
        filters={"price_list": PRICE_LIST},
        fields=["item_code", "uom", "price_list_rate", "customer", "supplier", "batch_no",
                "packing_unit", "valid_from", "valid_upto"],
    ):
        prices[row.item_code].append(row)
    items = frappe.db.sql(
        """
        SELECT b.item_code, b.actual_qty, b.valuation_rate
        FROM `tabBin` b JOIN `tabItem` i ON i.name = b.item_code
        WHERE b.warehouse = %s AND b.item_code LIKE %s AND b.actual_qty >= 30 AND i.stock_uom = 'Nos'
          AND i.disabled = 0 AND i.is_stock_item = 1 AND i.has_batch_no = 0 AND i.has_serial_no = 0
        ORDER BY b.item_code
        """,
        (WAREHOUSE, ITEM_PREFIX + "%"),
        as_dict=True,
    )
    opening = []
    for item in items:
        price_rows = prices[item.item_code]
        if len(price_rows) != 1:
            continue
        price = price_rows[0]
        if (
            any(price[field] for field in ("customer", "supplier", "batch_no", "packing_unit", "valid_upto"))
            or price.uom not in (None, "", "Nos")
            or (price.valid_from and str(price.valid_from) > nowdate())
        ):
            continue
        latest = frappe.db.get_all(
            "Stock Ledger Entry",
            filters={"item_code": item.item_code, "warehouse": WAREHOUSE, "is_cancelled": 0, "company": COMPANY},
            fields=["stock_queue", "stock_value", "qty_after_transaction"],
            order_by="posting_datetime desc, creation desc",
            limit=1,
        )[0]
        try:
            qty = integer(item.actual_qty)
            cost = integer(item.valuation_rate, 100)
            value = integer(latest.stock_value, 100)
            rate = integer(price.price_list_rate, 100)
            layers = json.loads(latest.stock_queue or "[]")
            uniform_cost = not layers or all(integer(layer[1], 100) == cost for layer in layers if layer[0])
        except (ValueError, IndexError):
            continue
        if uniform_cost and qty == latest.qty_after_transaction and qty * cost == value and min(rate, cost) > 0:
            opening.append({"item_code": item.item_code, "qty": qty, "rate_cents": rate, "cost_cents": cost})
    if len(opening) < 200:
        raise RuntimeError(f"Expected 200 eligible opening items, found {len(opening)}")
    return opening


def prepare_fixture():
    item_group = frappe.db.get_value("Item", "KM-00001", "item_group")
    if not item_group:
        raise RuntimeError("Expected the seasonal Item Group on the disposable clone")
    stock_rows = []
    for index in range(205):
        code = f"{ITEM_PREFIX}{index:03}"
        price_cents = 125 + 17 * index
        cost_cents = 65 + 11 * index
        frappe.get_doc({
            "doctype": "Item", "item_code": code, "item_name": code, "item_group": item_group,
            "stock_uom": "Nos", "is_stock_item": 1, "valuation_method": "FIFO",
        }).insert()
        frappe.get_doc({
            "doctype": "Item Price", "item_code": code, "price_list": PRICE_LIST,
            "uom": "Nos", "price_list_rate": price_cents / 100,
        }).insert()
        stock_rows.append({
            "item_code": code, "qty": 100, "t_warehouse": WAREHOUSE, "uom": "Nos",
            "basic_rate": cost_cents / 100, "set_basic_rate_manually": 1,
        })
    stock_entry = frappe.get_doc({
        "doctype": "Stock Entry", "stock_entry_type": "Material Receipt", "purpose": "Material Receipt",
        "company": COMPANY, "to_warehouse": WAREHOUSE, "items": stock_rows,
    })
    stock_entry.insert()
    stock_entry.submit()
    frappe.db.commit()


def post_sale(lines):
    doc = frappe.get_doc({
        "doctype": "Sales Invoice",
        "customer": CUSTOMER,
        "company": COMPANY,
        "posting_date": nowdate(),
        "posting_time": nowtime(),
        "set_posting_time": 1,
        "update_stock": 1,
        "set_warehouse": WAREHOUSE,
        "selling_price_list": PRICE_LIST,
        "is_pos": 1,
        "items": [{**line, "uom": "Nos", "warehouse": WAREHOUSE} for line in lines],
        "payments": [{"mode_of_payment": "Cash", "amount": 0}],
    })
    doc.flags.ignore_pos_profile = True
    doc.set_missing_values()
    doc.calculate_taxes_and_totals()
    doc.payments[0].amount = doc.rounded_total or doc.grand_total
    doc.set_paid_amount()
    doc.set_account_for_mode_of_payment()
    doc.insert()
    doc.submit()
    return doc


def projection(doc):
    if doc.docstatus != 1 or doc.owner != ACTOR or doc.currency != "USD":
        raise RuntimeError("Unexpected native document identity")
    if doc.outstanding_amount or doc.total_taxes_and_charges or doc.discount_amount:
        raise RuntimeError("Native invoice falls outside the cash-sale slice")
    if integer(doc.grand_total, 100) != integer(doc.paid_amount, 100):
        raise RuntimeError("Native total and cash diverged")
    movements = frappe.db.get_all(
        "Stock Ledger Entry",
        filters={"voucher_type": "Sales Invoice", "voucher_no": doc.name, "is_cancelled": 0},
        fields=["voucher_detail_no", "item_code", "warehouse", "actual_qty",
                "qty_after_transaction", "stock_value_difference", "stock_value"],
    )
    by_detail = {m.voucher_detail_no: m for m in movements}
    if len(doc.items) != len(movements) or len(by_detail) != len(movements):
        raise RuntimeError("Expected one native movement per invoice detail")
    lines, stock = [], []
    for item in doc.items:
        movement = by_detail[item.name]
        if movement.item_code != item.item_code or movement.warehouse != WAREHOUSE:
            raise RuntimeError("Native movement assigned to the wrong item or warehouse")
        qty_after = integer(movement.qty_after_transaction)
        value_after = integer(movement.stock_value, 100)
        final_bin = frappe.db.get_value(
            "Bin", {"item_code": item.item_code, "warehouse": WAREHOUSE}, ["actual_qty", "stock_value"]
        )
        if (integer(final_bin[0]), integer(final_bin[1], 100)) != (qty_after, value_after):
            raise RuntimeError("Native Bin disagrees with closing movement")
        lines.append({
            "item_code": item.item_code, "qty": integer(item.qty),
            "rate_cents": integer(item.rate, 100), "amount_cents": integer(item.amount, 100),
        })
        stock.append({
            "item_code": item.item_code, "qty_delta": integer(movement.actual_qty),
            "qty_after": qty_after, "value_delta_cents": integer(movement.stock_value_difference, 100),
            "value_after_cents": value_after,
        })
    journal = frappe.db.get_all(
        "GL Entry",
        filters={"voucher_type": "Sales Invoice", "voucher_no": doc.name, "is_cancelled": 0},
        fields=["account", "debit", "credit"],
    )
    return {
        "total_cents": integer(doc.grand_total, 100),
        "paid_cents": integer(doc.paid_amount, 100),
        "lines": lines, "stock": stock,
        "journal": [
            {"account": ACCOUNT_MAP[row.account], "debit_cents": integer(row.debit, 100),
             "credit_cents": integer(row.credit, 100)}
            for row in journal
        ],
    }


def run():
    frappe.init(site="bench-loadtest.localhost", sites_path="/home/frappe/frappe-bench/sites")
    frappe.connect()
    try:
        if (frappe.conf.db_host != "db" or
                set(frappe.get_installed_apps(_ensure_on_bench=True)) != {"erpnext", "frappe"}):
            raise RuntimeError("Expected the isolated unmodified ERPNext oracle")
        if frappe.db.get_single_value("Stock Settings", "allow_negative_stock"):
            raise RuntimeError("The differential fixture must disallow negative stock")
        prepare_fixture()
        opening = initial_items()
        randomizer = random.Random(81623)
        codes = [item["item_code"] for item in opening]
        print(json.dumps({"type": "seed", "data": {
            "warehouse": WAREHOUSE, "actors": [ACTOR], "items": opening,
        }}), flush=True)
        frappe.set_user(ACTOR)
        for index, size in enumerate((10, 50, 200) * 4):
            lines = [
                {"item_code": code, "qty": randomizer.randint(1, 3)} for code in randomizer.sample(codes, size)
            ]
            sale = {
                "actor": ACTOR, "client_id": f"redesign-{index:03}", "warehouse": WAREHOUSE,
                "customer": CUSTOMER, "lines": lines,
            }
            wall_start, cpu_start = time.perf_counter_ns(), time.process_time_ns()
            doc = post_sale(lines)
            frappe.db.commit()
            wall_ms = (time.perf_counter_ns() - wall_start) / 1e6
            cpu_ms = (time.process_time_ns() - cpu_start) / 1e6
            print(json.dumps({
                "type": "sale", "data": sale, "native": projection(doc), "native_voucher": doc.name,
                "native_wall_ms": wall_ms, "native_cpu_ms": cpu_ms,
                "native_peak_rss_kib": resource.getrusage(resource.RUSAGE_SELF).ru_maxrss,
            }), flush=True)
        oversell = {"item_code": opening[-1]["item_code"], "qty": opening[-1]["qty"] + 1}
        lines = [{"item_code": opening[0]["item_code"], "qty": 1}, oversell]
        try:
            post_sale(lines)
        except Exception as error:
            frappe.db.rollback()
            if type(error).__name__ != "NegativeStockError":
                raise
        else:
            raise RuntimeError("Native ERPNext accepted the negative-stock case")
        print(json.dumps({
            "type": "sale", "data": dict(sale, client_id="redesign-oversell", lines=lines),
            "native_error": "insufficient_stock",
        }), flush=True)
    finally:
        frappe.db.rollback()
        frappe.destroy()


if __name__ == "__main__":
    run()
