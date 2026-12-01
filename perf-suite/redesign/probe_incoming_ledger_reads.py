"""Measure batched predecessor reads during native Sales Invoice validation."""

import sys
from datetime import datetime
from functools import wraps
from hashlib import sha256
from inspect import getsource
from unittest.mock import patch

from probe_combined_cashier import ResolverSnapshot
from probe_compiled_fields import same_fields

CORE = {
    "get_previous_sle": "22e3a697b182ebba1fff3d29f7bd620fa91ae9e2449c736d2b1391c285895400",
    "get_stock_ledger_entries": "fcca740140df164ac5124f536662ae0e7ccae54d88bf36c29312cfd9a79b601e",
    "_get_incoming_rate": "e5d793b74b1a82b9653ddb43a5694b0bce123d530aa0f91bb7f225c6bfe023a3",
}
KEY = "__khitmee_lookup"


def read_predecessors(sql, pairs, cutoff):
    """Retain the native comparison and return only predecessors with a unique ordering key."""
    branch = (
        f'(SELECT %s AS {KEY}, ledger.*, posting_datetime AS "timestamp" '
        'FROM `tabStock Ledger Entry` ledger WHERE is_cancelled = 0 '
        'AND posting_datetime <= %s AND item_code = %s AND warehouse = %s '
        'ORDER BY posting_datetime DESC, creation DESC LIMIT 2)'
    )
    rows = sql(
        " UNION ALL ".join([branch] * len(pairs)),
        tuple(value for i, (code, warehouse) in enumerate(pairs) for value in (i, cutoff, code, warehouse)),
        as_dict=1,
    )
    by_pair = {pair: [] for pair in pairs}
    for row in rows:
        index = row.pop(KEY)
        if type(index) is not int or not 0 <= index < len(pairs):
            return {}
        by_pair[pairs[index]].append(row)
    ready = {}
    for pair, matches in by_pair.items():
        if not matches or len(matches) > 2:
            continue
        if any(row.get("posting_datetime") is None or row.get("creation") is None for row in matches):
            continue
        order = [(row.posting_datetime, row.creation) for row in matches]
        if len(order) == 2 and order[0] == order[1]:
            continue
        ready[pair] = matches[max(range(len(order)), key=order.__getitem__)]
    return ready


def incoming_read_scope(frappe, ledger, caller_code, pairs, verify, counts, native):
    db = frappe.local.db
    sql = db.sql
    if db.db_type != "mariadb" or sql("SELECT @@tx_isolation, @@autocommit") != (
        ("REPEATABLE-READ", 0),
    ):
        return native()
    actor = frappe.session.user
    snapshot = ResolverSnapshot(db)
    allowed = frozenset(pairs)
    original = ledger.get_previous_sle
    rows = None
    cutoff = None

    def observe(query, *args, **kwargs):
        if type(query) is not str or query.lstrip().upper().split(None, 1)[0:1] != ["SELECT"]:
            snapshot.invalidate()
        return sql(query, *args, **kwargs)

    def previous(args, *positional, **kwargs):
        nonlocal rows, cutoff
        if (
            sys._getframe(1).f_code is caller_code
            and type(args) is dict
            and not positional
            and not kwargs
            and not args.get("serial_no")
            and not args.get("sle")
            and type(args.get("item_code")) is str
            and type(args.get("warehouse")) is str
            and type(args.get("posting_datetime")) is datetime
            and args["posting_datetime"].tzinfo is None
            and (pair := (args["item_code"], args["warehouse"])) in allowed
            and snapshot.usable()
            and frappe.session.user == actor
            and not frappe.flags.get("in_safe_exec")
            and not frappe.flags.get("in_render_safe_exec")
        ):
            if rows is None:
                cutoff = args["posting_datetime"]
                rows = read_predecessors(sql, pairs, cutoff)
                counts["queries"] += 1
            if args["posting_datetime"] == cutoff and pair in rows:
                result = frappe._dict(rows[pair])
                if verify and not same_fields(result, original(args)):
                    raise AssertionError("Batched predecessor row differs from native ERPNext")
                args["name"] = ""
                counts["rows"] += 1
                return result
        return original(args, *positional, **kwargs)

    with (
        snapshot.watch_boundaries(),
        patch.object(db, "sql", observe),
        patch.object(ledger, "get_previous_sle", previous),
    ):
        return native()


def incoming_reads_patch(frappe, verify, counts):
    from erpnext.accounts.doctype.sales_invoice.sales_invoice import SalesInvoice
    from erpnext.stock import stock_ledger, utils

    for module, name in (
        (stock_ledger, "get_previous_sle"),
        (stock_ledger, "get_stock_ledger_entries"),
        (utils, "_get_incoming_rate"),
    ):
        fn = getattr(module, name)
        if sha256(getsource(fn).encode()).hexdigest() != CORE[name]:
            raise ValueError(f"Unexpected pinned ERPNext function {name}")
    original = SalesInvoice.validate

    @wraps(original)
    def validate(doc):
        def native():
            return original(doc)

        if (
            frappe.local.site != "bench-loadtest.localhost"
            or frappe.conf.db_host != "db"
            or doc.doctype != "Sales Invoice"
            or doc.get("is_return")
            or not doc.is_new()
            or not doc.flags.get("khitmee_stock_prelocked")
            or frappe.flags.get("in_safe_exec")
            or frappe.flags.get("in_render_safe_exec")
        ):
            return native()

        pairs = tuple(dict.fromkeys((row.item_code, row.warehouse) for row in doc.items))
        if not 2 <= len(pairs) <= 200 or any(
            type(field) is not str or not field for pair in pairs for field in pair
        ):
            return native()
        return incoming_read_scope(
            frappe, stock_ledger, utils._get_incoming_rate.__code__, pairs, verify, counts, native
        )

    return patch.object(SalesInvoice, "validate", validate)
