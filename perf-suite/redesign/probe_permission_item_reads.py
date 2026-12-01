"""Batch Item parent reads while native Frappe still authorizes each row."""

import os
import sys
from functools import wraps
from hashlib import sha256
from inspect import getsource
from unittest.mock import patch

from probe_combined_cashier import ResolverSnapshot
from probe_item_document_batch import PARENT, ItemDocumentReads

PARENT_LOADER_SHA = "501d8836fcf1c12fdedbc8cb2a18db29845933b409644107712feb2b1ae9a0b1"


def permission_read_scope(frappe, parent_loader, codes, verify, counts, native):
    db = frappe.local.db
    sql = db.sql
    if db.db_type != "mariadb" or sql("SELECT @@tx_isolation, @@autocommit") != (
        ("REPEATABLE-READ", 0),
    ):
        return native()

    actor = frappe.session.user
    snapshot = ResolverSnapshot(db)
    reads = ItemDocumentReads(sql, codes, ())

    def read(query, *bound, **options):
        if (
            sys._getframe(1).f_code is parent_loader
            and type(query) is str
            and " ".join(query.split()) == PARENT
            and options == {"as_dict": True}
            and len(bound) == 1
            and type(bound[0]) is str
            and bound[0] in codes
            and snapshot.usable()
            and actor == frappe.session.user
            and not frappe.flags.get("in_safe_exec")
            and not frappe.flags.get("in_render_safe_exec")
            and (result := reads.read_parents().get(bound[0])) is not None
        ):
            if verify:
                expected = sql(query, *bound, **options)
                if type(result) is not type(expected) or result != expected:
                    raise AssertionError("Batched permission Item row differs from Frappe")
            counts["parents"] += 1
            return [row.copy() for row in result]
        if type(query) is not str or query.lstrip().upper().split(None, 1)[0:1] != ["SELECT"]:
            snapshot.invalidate()
        return sql(query, *bound, **options)

    with snapshot.watch_boundaries(), patch.object(db, "sql", read):
        return native()


def create_application():
    import frappe
    from frappe.model.document import Document
    from khitmee_ops.api import vouchers
    from probe_projected_http import request_kind
    from probe_sql_read_template import create_application as template_application

    application = template_application()
    original = vouchers._validate_items
    if sha256(getsource(Document.load_from_db).encode()).hexdigest() != PARENT_LOADER_SHA:
        return application
    parent_loader = Document.load_from_db.__code__
    verify = os.environ.get("KHM_PERMISSION_ITEM_READS_VERIFY") == "1"

    def run(environ, start_response):
        if request_kind(environ) != "sale":
            return application(environ, start_response)
        counts = {"parents": 0}

        @wraps(original)
        def validate(items, *, check_permissions=True):
            def native():
                return original(items, check_permissions=check_permissions)

            if (
                frappe.local.site != "bench-loadtest.localhost"
                or frappe.conf.db_host != "db"
                or not check_permissions
                or frappe.flags.get("in_safe_exec")
                or frappe.flags.get("in_render_safe_exec")
                or not isinstance(items, (list, tuple))
                or not 2 <= len(items) <= 200
                or any(type(row) is not dict or type(row.get("item_code")) is not str for row in items)
            ):
                return native()
            codes = tuple(dict.fromkeys(row["item_code"].strip() for row in items))
            if len(codes) < 2 or "" in codes:
                return native()
            return permission_read_scope(frappe, parent_loader, codes, verify, counts, native)

        with patch.object(vouchers, "_validate_items", validate):
            response = application(environ, start_response)
        if counts["parents"]:
            print("APP_PERMISSION_ITEM_READS", counts, flush=True)
        return response

    return run
