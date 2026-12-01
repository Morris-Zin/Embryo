"""Batch native Product Bundle absence checks during isolated invoice packing."""

import os
from functools import lru_cache, wraps
from hashlib import sha256
from inspect import getsource
from unittest.mock import patch

from probe_combined_cashier import ResolverSnapshot

PINNED = {
    "make_packing_list": "d2f4c3310afdb296e5ae614e5ff5d084e5cdd66159c6acbfa05078ae7be4208b",
    "is_product_bundle": "2e590808f9a5f4ab6a3b16c005a038c46b5070ce1a47d6956052da6de44a3f83",
    "get_product_bundle_items": "99598b0a4b44f07b3ebc3a58670668afe794112593b73713bccac617605297c7",
    "update_packing_list": "7a5053612fd7a68b7627a3c2fbed8bf7e77965411b556f05cb12704d89c4036a",
}


@lru_cache(maxsize=8)
def matches_core(function):
    try:
        return sha256(getsource(function).encode()).hexdigest() == PINNED.get(function.__name__)
    except (OSError, TypeError):
        return False


def enabled_bundles(sql, codes):
    """MariaDB compares each bound code with the column under its native collation."""
    query = (
        "SELECT %s AS code WHERE EXISTS (SELECT 1 FROM `tabProduct Bundle` "
        "WHERE new_item_code = %s AND disabled = 0)"
    )
    return {
        row[0]
        for row in sql(
            " UNION ALL ".join([query] * len(codes)),
            tuple(code for code in sorted(codes) for _ in range(2)),
        )
    }


def packing_read_scope(frappe, packed, codes, verify, counts, native):
    db = frappe.local.db
    sql = db.sql
    if db.db_type != "mariadb" or sql("SELECT @@tx_isolation, @@autocommit") != (
        ("REPEATABLE-READ", 0),
    ):
        return native()

    actor = frappe.session.user
    snapshot = ResolverSnapshot(db)
    present = None
    missing = frozenset()

    def observe_sql(query, *args, **kwargs):
        if type(query) is not str or query.lstrip().split(None, 1)[0:1] != ["SELECT"]:
            snapshot.invalidate()
        return sql(query, *args, **kwargs)

    def dispatch(original, kind, absent_result):
        @wraps(original)
        def read(item_code):
            nonlocal present, missing
            if (
                type(item_code) is not str
                or item_code not in codes
                or not snapshot.usable()
                or frappe.session.user != actor
                or frappe.flags.get("in_safe_exec")
            ):
                return original(item_code)
            if present is None:
                present = enabled_bundles(sql, codes)
                if present <= codes:
                    missing = codes - present
                counts["queries"] += 1
            if item_code not in missing:
                return original(item_code)
            result = absent_result()
            if verify:
                expected = original(item_code)
                if type(result) is not type(expected) or result != expected:
                    raise AssertionError(f"Packing {kind} result differs from ERPNext")
            counts[kind] += 1
            return result

        return read

    with (
        snapshot.watch_boundaries(),
        patch.object(db, "sql", observe_sql),
        patch.object(packed, "is_product_bundle", dispatch(packed.is_product_bundle, "checks", bool)),
        patch.object(packed, "get_product_bundle_items", dispatch(packed.get_product_bundle_items, "items", list)),
    ):
        return native()


def create_application():
    import frappe
    from erpnext.accounts.doctype.sales_invoice.sales_invoice import SalesInvoice
    from erpnext.stock.doctype.packed_item import packed_item
    from frappe.boot import get_additional_filters_from_hooks
    from probe_projected_http import request_kind
    from probe_sql_read_template import create_application as template_application

    application = template_application()
    original = SalesInvoice.update_packing_list
    verify = os.environ.get("KHM_PACKING_BUNDLE_READS_VERIFY") == "1"

    def run(environ, start_response):
        if request_kind(environ) != "sale":
            return application(environ, start_response)
        counts = {"queries": 0, "checks": 0, "items": 0}

        @wraps(original)
        def pack(doc):
            def native():
                return original(doc)

            if (
                frappe.local.site != "bench-loadtest.localhost"
                or frappe.conf.db_host != "db"
                or doc.doctype != "Sales Invoice"
                or not doc.flags.get("khitmee_stock_prelocked")
                or doc.get("is_return")
                or not doc.is_new()
                or "=" in get_additional_filters_from_hooks()
                or not all(
                    matches_core(getattr(function, "_khitmee_original", function))
                    for function in (
                        original,
                        packed_item.make_packing_list,
                        packed_item.is_product_bundle,
                        packed_item.get_product_bundle_items,
                    )
                )
            ):
                return native()
            codes = frozenset(row.item_code for row in doc.items)
            if (
                not 2 <= len(codes) <= 200
                or not all(type(code) is str and code and code.strip() == code for code in codes)
            ):
                return native()
            return packing_read_scope(frappe, packed_item, codes, verify, counts, native)

        with patch.object(SalesInvoice, "update_packing_list", pack):
            response = application(environ, start_response)
        if counts["queries"]:
            print("APP_PACKING_BUNDLE_READS", counts, flush=True)
        return response

    return run
