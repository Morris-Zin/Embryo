import json
from collections import Counter, defaultdict
from decimal import Decimal

from bench import oracle, quote, rows

GL_COLS = oracle.GL_COLS
SLE_COLS = oracle.SLE_COLS

TABLES = {
    "Sales Invoice": (
        "name",
        (
            *oracle.SALES_INVOICE_COLS[:-1],
            "cost_center",
            "amount_eligible_for_commission",
            "in_words",
            "base_in_words",
            "letter_head",
            "language",
            "title",
            "tax_category",
            "po_no",
            "docstatus",
        ),
    ),
    "Sales Invoice Item": (
        "parent",
        (
            *oracle.SALES_INVOICE_ITEM_COLS,
            "company_total_stock",
            "margin_type",
            "image",
        ),
    ),
    "Sales Invoice Payment": ("parent", oracle.SALES_INVOICE_PAYMENT_COLS),
    "Sales Taxes and Charges": (
        "parent",
        (
            "idx",
            "charge_type",
            "account_head",
            "rate",
            "tax_amount",
            "total",
            "included_in_print_rate",
            "cost_center",
        ),
    ),
    "Purchase Taxes and Charges": (
        "parent",
        (
            "idx",
            "charge_type",
            "account_head",
            "rate",
            "tax_amount",
            "total",
            "included_in_print_rate",
            "cost_center",
        ),
    ),
    "Purchase Order": (
        "name",
        (
            "supplier",
            "docstatus",
            "status",
            "total",
            "grand_total",
            "cost_center",
        ),
    ),
    "Purchase Order Item": (
        "parent",
        (
            "idx",
            "item_code",
            "schedule_date",
            "qty",
            "stock_qty",
            "rate",
            "amount",
            "warehouse",
            "received_qty",
            "cost_center",
        ),
    ),
    "Stock Reconciliation": (
        "name",
        ("posting_date", "purpose", "expense_account", "docstatus"),
    ),
    "Stock Reconciliation Item": (
        "parent",
        (
            "idx",
            "item_code",
            "warehouse",
            "qty",
            "valuation_rate",
            "amount",
            "quantity_difference",
        ),
    ),
    "Stock Entry": ("name", oracle.STOCK_ENTRY_COLS),
    "Stock Entry Detail": ("parent", oracle.STOCK_ENTRY_DETAIL_COLS),
    "Purchase Receipt": (
        "name",
        ("supplier", "posting_date", "status", "total_qty", "grand_total", "docstatus"),
    ),
    "Purchase Receipt Item": (
        "parent",
        ("idx", "item_code", "qty", "warehouse", "rate", "amount"),
    ),
    "Purchase Invoice": (
        "name",
        (
            "supplier",
            "posting_date",
            "status",
            "grand_total",
            "outstanding_amount",
            "docstatus",
        ),
    ),
    "Purchase Invoice Item": (
        "parent",
        ("idx", "item_code", "qty", "warehouse", "rate", "amount"),
    ),
    "Payment Entry": (
        "name",
        (
            "party",
            "posting_date",
            "paid_from",
            "paid_to",
            "paid_amount",
            "received_amount",
            "cost_center",
            "docstatus",
        ),
    ),
    "Payment Entry Reference": (
        "parent",
        (
            "reference_doctype",
            "reference_name",
            "allocated_amount",
            "outstanding_amount",
        ),
    ),
    "Stock Ledger Entry": ("voucher_no", SLE_COLS),
    "GL Entry": ("voucher_no", GL_COLS),
    "Payment Ledger Entry": ("voucher_no", oracle.PLE_COLS),
}


def snapshot(arm, names, sales_only=False):
    docs = defaultdict(lambda: defaultdict(list))
    for i in range(0, len(names), 300):
        batch = ",".join(map(quote, names[i : i + 300]))
        queries = []
        for table, (key, fields) in TABLES.items():
            if (
                sales_only
                and not table.startswith("Sales Invoice")
                and key != "voucher_no"
            ):
                continue
            columns = ",".join(f"`{field}`" for field in fields)
            queries.append(
                f"SELECT '{table}',{key},json_array({columns}) FROM `tab{table}` WHERE {key} IN ({batch})"
            )
        for table, name, data in rows(arm, ";\n".join(queries)):
            values = json.loads(data, parse_float=Decimal)
            if table == "Stock Ledger Entry" and values[11]:
                values[11] = json.loads(values[11], parse_float=Decimal)
            docs[name][table].append(values)
    for doc in docs.values():
        for records in doc.values():
            records.sort(key=str)
    return docs


def balances(arm):
    fields = ",".join(oracle.BIN_DELTA_COLS)
    return {
        (w, code): tuple(Decimal(n) for n in amounts)
        for w, code, *amounts in rows(
            arm, f"SELECT warehouse,item_code,{fields} FROM tabBin"
        )
    }


def compare(left, right):
    diffs = []
    for table in sorted(left.keys() | right.keys()):
        a, b = left.get(table, []), right.get(table, [])
        if len(a) != len(b):
            diffs.append((table, "count", len(a), len(b)))
        for index, (ra, rb) in enumerate(zip(a, b)):
            for field, x, y in zip(TABLES[table][1], ra, rb, strict=True):
                if x != y:
                    diffs.append((table, field, index, x, y))
    return diffs


def invariants(doc):
    errors = []
    gl = doc.get("GL Entry", [])
    if sum(row[3] - row[4] for row in gl) != 0:
        errors.append("unbalanced GL")
    for row in gl:
        if row[3] and row[4]:
            errors.append("two-sided GL")
    for invoice in doc.get("Sales Invoice", []):
        header = dict(zip(TABLES["Sales Invoice"][1], invoice, strict=True))
        if header["docstatus"] != 1:
            continue
        if not gl and header["grand_total"]:
            errors.append("missing GL")
        details = [
            dict(zip(TABLES["Sales Invoice Item"][1], r, strict=True))
            for r in doc["Sales Invoice Item"]
        ]
        for field, total in (
            ("qty", "total_qty"),
            ("amount", "total"),
            ("net_amount", "net_total"),
        ):
            if sum(item[field] for item in details) != header[total]:
                errors.append(f"wrong {total}")
        if header["is_pos"] and (
            header["outstanding_amount"]
            or sum(r[3] for r in doc.get("Sales Invoice Payment", []))
            != header["paid_amount"]
        ):
            errors.append("cash settlement")
        if header["update_stock"]:
            expected = Counter()
            actual = Counter()
            for item in details:
                expected[item["warehouse"], item["item_code"]] -= item["stock_qty"]
            for row in doc.get("Stock Ledger Entry", []):
                if not row[12]:
                    actual[row[1], row[0]] += row[4]
            if expected != actual:
                errors.append("item/SLE quantity")
    for row in doc.get("Stock Entry", []):
        if row[1] == "Material Transfer" and row[-1] == 1:
            net = Counter()
            for entry in doc.get("Stock Ledger Entry", []):
                net[entry[0]] += entry[4]
            if not net or any(net.values()):
                errors.append("transfer conservation")
    return errors


def audit(arm, before, docs):
    delta = Counter()
    failures = []
    for name, doc in docs.items():
        for error in invariants(doc):
            failures.append([name, error])
        for row in doc.get("Stock Ledger Entry", []):
            if not row[12]:
                delta[row[1], row[0]] += row[4]
    after = balances(arm)
    for key in before.keys() | after.keys() | delta.keys():
        expected = before.get(key, (0,))[0] + delta[key]
        if expected != after.get(key, (0,))[0]:
            failures.append([key, "Bin", expected, after.get(key, (0,))[0]])
    return failures
