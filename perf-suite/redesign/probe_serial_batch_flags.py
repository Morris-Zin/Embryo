"""Isolated probe for the two native Item reads in each serial/batch check."""

import os
import sys
from functools import wraps
from hashlib import sha256
from inspect import getsource, unwrap
from unittest.mock import patch

from probe_combined_cashier import ResolverSnapshot

MAKE_BUNDLE_SHA = "62c4a9b884fbe415f39d81858924cec720f3e57c610b674e9befb9272a9026be"
CHECK_FLAGS_SHA = "f788400a34cddf0a038db0a882f744b78dae8bcf092a6f0d164c2d03809e3afb"
FLAGS = ["has_serial_no", "has_batch_no"]


def serial_flag_scope(frappe, checker, codes, verify, counts, native):
    db = frappe.local.db
    sql, get_value = db.sql, db.get_value
    if db.db_type != "mariadb" or sql("SELECT @@tx_isolation, @@autocommit") != (
        ("REPEATABLE-READ", 0),
    ):
        return native()
    snapshot = ResolverSnapshot(db)
    exists = db.exists.__func__.__code__
    actor = frappe.session.user
    keys = frozenset(codes)
    rows = None

    def read(query, *args, **kwargs):
        if type(query) is not str or query.lstrip().upper().split(None, 1)[0:1] != ["SELECT"]:
            snapshot.invalidate()
        return sql(query, *args, **kwargs)

    def value(*args, **kwargs):
        nonlocal rows
        if len(args) not in (2, 3) or args[0] != "Item":
            return get_value(*args, **kwargs)
        name = args[1]
        caller = sys._getframe(1)
        existence = (
            caller.f_code is exists
            and caller.f_back.f_code is checker
            and len(args) == 2
            and kwargs == {"ignore": True, "cache": False, "order_by": None, "debug": False}
        )
        flags = caller.f_code is checker and args[2:] == (FLAGS,) and kwargs == {"as_dict": 1}
        if (
            (existence or flags)
            and type(name) is str
            and name in keys
            and snapshot.usable()
            and frappe.session.user == actor
        ):
            if rows is None:
                rows = {
                    key: (serial, batch)
                    for key, serial, batch in sql(
                        "SELECT name, has_serial_no, has_batch_no FROM `tabItem` WHERE name IN %s",
                        (codes,),
                    )
                    if key in keys
                }
                counts["queries"] += 1
            if name in rows:
                result = name if existence else frappe._dict(zip(FLAGS, rows[name], strict=True))
                if verify:
                    expected = get_value(*args, **kwargs)
                    if type(result) is not type(expected) or result != expected:
                        raise AssertionError("Batched serial/batch Item flags differ from ERPNext")
                counts["existence" if existence else "flags"] += 1
                return result
        return get_value(*args, **kwargs)

    with snapshot.watch_boundaries(), patch.object(db, "sql", read), patch.object(db, "get_value", value):
        return native()


def create_application():
    import frappe
    from erpnext.controllers.stock_controller import StockController
    from probe_permission_item_reads import create_application as permission_application
    from probe_projected_http import request_kind

    application = permission_application()
    method = StockController.make_bundle_using_old_serial_batch_fields
    check = unwrap(StockController.is_serial_batch_item)
    if (
        sha256(getsource(method).encode()).hexdigest() != MAKE_BUNDLE_SHA
        or sha256(getsource(check).encode()).hexdigest() != CHECK_FLAGS_SHA
    ):
        return application
    verify = os.environ.get("KHM_PERMISSION_ITEM_READS_VERIFY") == "1"

    def run(environ, start_response):
        if request_kind(environ) != "sale":
            return application(environ, start_response)
        counts = {"queries": 0, "existence": 0, "flags": 0}

        @wraps(method)
        def resolve(doc, table_name=None, via_landed_cost_voucher=False):
            def native():
                return method(doc, table_name, via_landed_cost_voucher)

            if (
                doc.doctype != "Sales Invoice"
                or table_name not in (None, "items")
                or via_landed_cost_voucher
                or not doc.flags.get("khitmee_stock_prelocked")
                or doc.get("is_return")
                or frappe.local.site != "bench-loadtest.localhost"
                or frappe.conf.db_host != "db"
                or frappe.flags.get("in_safe_exec")
                or frappe.flags.get("in_render_safe_exec")
            ):
                return native()
            codes = tuple(dict.fromkeys(row.get("rm_item_code") or row.get("item_code") for row in doc.items))
            if not 2 <= len(codes) <= 200 or any(type(code) is not str or not code for code in codes):
                return native()
            return serial_flag_scope(frappe, check.__code__, codes, verify, counts, native)

        with patch.object(StockController, "make_bundle_using_old_serial_batch_fields", resolve):
            response = application(environ, start_response)
        if counts["queries"]:
            print("APP_SERIAL_BATCH_FLAGS", counts, flush=True)
        return response

    return run
