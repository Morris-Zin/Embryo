"""Batch plain-sales Bin reservation reads inside the projected stock writer."""

import os
import sys
from functools import lru_cache, wraps
from hashlib import sha256
from inspect import getsource
from unittest.mock import patch

from probe_combined_cashier import ResolverSnapshot

PINNED_STOCK_WRITER = "7a69e0793ea51b16a6c6e16638a4b9462fbfa9b72161f5ecccb37f1384916125"


@lru_cache(maxsize=1)
def matches_stock_writer(writer):
    try:
        return sha256(getsource(writer).encode()).hexdigest() == PINNED_STOCK_WRITER
    except (OSError, TypeError):
        return False


def fetch_reserved_stock(sql, codes, warehouse):
    rows = sql(
        "SELECT name, item_code, warehouse, reserved_stock FROM `tabBin` "
        "WHERE item_code IN %s AND warehouse = %s LIMIT %s",
        (tuple(sorted(codes)), warehouse, len(codes) + 1),
    )
    # Compare exact coordinates. SQL can also match differently spelled names.
    if len(rows) > len(codes):
        return {}
    result = {}
    seen = set()
    for name, item, stored_warehouse, reserved_stock in rows:
        if (
            item not in codes
            or stored_warehouse != warehouse
            or item in seen
            or name in result
        ):
            return {}
        seen.add(item)
        result[name] = reserved_stock
    return result


def reservation_read_scope(frappe, writer, codes, warehouse, verify, counts, native):
    db = frappe.local.db
    sql, get_value = db.sql, db.get_value
    if db.db_type != "mariadb" or sql("SELECT @@tx_isolation, @@autocommit")[0] != (
        "REPEATABLE-READ",
        0,
    ):
        return native()

    actor = frappe.session.user
    snapshot = ResolverSnapshot(db)
    reserved = None

    def observe_sql(query, *bound, **options):
        if type(query) is not str or query.lstrip().split(None, 1)[0:1] != ["SELECT"]:
            snapshot.invalidate()
        return sql(query, *bound, **options)

    def read(*args, **options):
        nonlocal reserved
        if (
            len(args) == 3
            and args[0] == "Bin"
            and type(args[1]) is str
            and args[2] == "reserved_stock"
            and not options
            and sys._getframe(1).f_code is writer
            and snapshot.usable()
            and frappe.session.user == actor
            and not frappe.flags.get("in_safe_exec")
            and not frappe.flags.get("in_render_safe_exec")
        ):
            if reserved is None:
                reserved = fetch_reserved_stock(sql, codes, warehouse)
                counts["queries"] += 1
            if args[1] in reserved:
                value = reserved[args[1]]
                if verify:
                    expected = get_value(*args)
                    if type(value) is not type(expected) or value != expected:
                        raise AssertionError("Batched Bin reservation differs from ERPNext")
                counts["reads"] += 1
                return value
        return get_value(*args, **options)

    with (
        snapshot.watch_boundaries(),
        patch.object(db, "sql", observe_sql),
        patch.object(db, "get_value", read),
    ):
        return native()


def create_application():
    import probe_projected_http
    import probe_sale_projection
    from probe_sql_read_template import create_application as template_application

    application = template_application()
    verify = os.environ.get("KHM_PROJECTED_BIN_READS_VERIFY") == "1"
    native_post = probe_sale_projection.post_projected_stock
    native_sale_writer = probe_projected_http.projected_sale_writer

    def run(environ, start_response):
        if probe_projected_http.request_kind(environ) != "sale":
            return application(environ, start_response)
        counts = {"queries": 0, "reads": 0}

        @wraps(native_post)
        def post(frappe, doc, entries, projected, native, **options):
            if doc.doctype != "Sales Invoice" or options.get("ledger_batch") is None:
                return native_post(frappe, doc, entries, projected, native, **options)

            # Resolve ERPNext's writer inside the sale so the probe cannot
            # change the shared parent's ERPNext import order.
            from erpnext.stock import stock_ledger
            from frappe.boot import get_additional_filters_from_hooks

            codes = frozenset(entry.item_code for entry in entries)
            warehouse = doc.set_warehouse
            writer = stock_ledger.make_sl_entries
            if (
                2 <= len(codes) == len(entries) <= 200
                and warehouse
                and all(entry.warehouse == warehouse for entry in entries)
                and matches_stock_writer(writer)
                and "=" not in get_additional_filters_from_hooks()
            ):
                original = native

                def native():
                    return reservation_read_scope(
                        frappe, writer.__code__, codes, warehouse, verify, counts, original
                    )

            return native_post(frappe, doc, entries, projected, native, **options)

        def sale_writer(frappe, calculate):
            # The HTTP runner imports the transfer writer before it builds
            # this sale writer. Only the sale writer should bind the probe.
            with patch.object(probe_sale_projection, "post_projected_stock", post):
                return native_sale_writer(frappe, calculate)

        with patch.object(probe_projected_http, "projected_sale_writer", sale_writer):
            response = application(environ, start_response)
        if counts["queries"]:
            print("APP_PROJECTED_BIN_READS", counts, flush=True)
        return response

    return run
