"""Isolated HTTP experiment composing native resolver reads and batched stock writes."""

from contextlib import ExitStack, contextmanager
from functools import partial, wraps
from unittest.mock import patch


class ResolverSnapshot:
    def __init__(self, db):
        self.db = db
        self.writes = db.transaction_writes
        self.valid = True

    def invalidate(self):
        self.valid = False

    def usable(self):
        if self.db.transaction_writes != self.writes:
            self.invalidate()
        return self.valid

    @contextmanager
    def watch_boundaries(self):
        def invalidate_on_call(method):
            @wraps(method)
            def call(*args, **kwargs):
                self.invalidate()
                return method(*args, **kwargs)

            return call

        with ExitStack() as stack:
            for name in ("begin", "commit", "rollback"):
                stack.enter_context(patch.object(self.db, name, invalidate_on_call(getattr(self.db, name))))
            yield


def read_bins(db, company, codes, warehouses):
    locality = (
        db.sql(
            """
            SELECT item_code, COALESCE(SUM(projected_qty), 0), COALESCE(SUM(actual_qty), 0),
              COALESCE(SUM(reserved_qty), 0)
            FROM tabBin WHERE item_code IN %(codes)s AND warehouse IN %(warehouses)s
            GROUP BY item_code
            """,
            {"codes": codes, "warehouses": tuple(warehouses)},
        )
        if warehouses
        else ()
    )
    totals = dict(
        db.sql(
            """
            SELECT bin.item_code, SUM(bin.actual_qty)
            FROM tabBin bin INNER JOIN tabWarehouse warehouse ON bin.warehouse = warehouse.name
            WHERE bin.item_code IN %(codes)s AND warehouse.company = %(company)s
            GROUP BY bin.item_code
            """,
            {"codes": codes, "company": company},
        )
    )
    # An absent or differently spelled locality retains the native zero shape and collation.
    return {
        code: {
            "projected_qty": projected,
            "actual_qty": actual,
            "reserved_qty": reserved,
            "company_total_stock": totals[code],
        }
        for code, projected, actual, reserved in locality
        if code in totals
    }


def resolver_patch(frappe, verify, counters):
    from erpnext.controllers.accounts_controller import AccountsController
    from erpnext.stock import get_item_details
    from erpnext.stock.doctype.warehouse.warehouse import get_child_warehouses
    from probe_item_price_batch import ItemPriceBatch, fetch_unique_prices

    native_resolve = AccountsController.set_missing_item_details
    native_price = get_item_details.get_item_price
    native_bin = get_item_details._get_bin_details

    def result_for(kind, result, native):
        if result is None:
            return native()
        if verify and result != native():
            raise AssertionError(f"Batched {kind} read differs from ERPNext")
        counters[kind] += 1
        return result

    @wraps(native_resolve)
    def resolve(doc, *args, **kwargs):
        if doc.doctype != "Sales Invoice" or not doc.flags.get("khitmee_stock_prelocked"):
            return native_resolve(doc, *args, **kwargs)
        codes = tuple(sorted({row.item_code for row in doc.items if row.item_code}))
        warehouse, company = doc.set_warehouse, doc.company
        if not (2 <= len(codes) <= 200 and warehouse and company):
            return native_resolve(doc, *args, **kwargs)
        db = frappe.local.db
        if db.sql("SELECT @@tx_isolation, @@autocommit")[0] != ("REPEATABLE-READ", 0):
            return native_resolve(doc, *args, **kwargs)
        snapshot = ResolverSnapshot(db)
        price_batch = ItemPriceBatch(
            codes, partial(fetch_unique_prices, frappe, get_item_details), snapshot.usable
        )
        bin_batch = None
        item_codes = frozenset(codes)

        def price(pctx, code, ignore_party=False, force_batch_no=False, limit=1):
            result = price_batch.find(pctx, code, ignore_party, force_batch_no, limit)
            native = partial(native_price, pctx, code, ignore_party, force_batch_no, limit)
            return result_for("price", None if result is None else [result.copy()], native)

        def bin_details(code, requested_warehouse, requested_company=None, include_child_warehouses=False):
            nonlocal bin_batch
            native = partial(native_bin, code, requested_warehouse, requested_company, include_child_warehouses)
            if (
                (requested_warehouse, requested_company) != (warehouse, company)
                or not include_child_warehouses
                or code not in item_codes
                or not snapshot.usable()
            ):
                return native()
            if bin_batch is None:
                bin_batch = read_bins(db, company, codes, get_child_warehouses(warehouse))
            result = bin_batch.get(code)
            return result_for("bin", None if result is None else result.copy(), native)

        with (
            snapshot.watch_boundaries(),
            patch.object(get_item_details, "get_item_price", price),
            patch.object(get_item_details, "_get_bin_details", bin_details),
        ):
            return native_resolve(doc, *args, **kwargs)

    return patch.object(AccountsController, "set_missing_item_details", resolve)


def create_application():
    import os

    from frappe.app import application
    from probe_projected_http import request_kind, run

    verify = os.environ.get("KHM_COMBINED_RESOLVER_VERIFY") == "1"

    def combined(environ, start_response):
        if request_kind(environ) != "sale":
            return run(application, environ, start_response)

        import frappe

        counters = {"price": 0, "bin": 0}
        with resolver_patch(frappe, verify, counters):
            response = run(application, environ, start_response)
        if counters["price"] or counters["bin"]:
            print("APP_COMBINED_RESOLVER", counters, flush=True)
        return response

    return combined
