"""Batch unambiguous Item Price reads without replacing the native resolver."""

from functools import wraps
from unittest.mock import patch

PRICE_FILTERS = ("price_list", "uom", "batch_no", "customer", "supplier", "transaction_date")
PRICE_FIELDS = ("name", "price_list_rate", "uom", "packing_unit")


class ItemPriceBatch:
    """One price context and one transaction write count per resolver pass."""

    def __init__(self, codes, reads, no_writes):
        self.codes = frozenset(codes)
        self.reads = reads
        self.no_writes = no_writes
        self.context = None
        self.prices = {}

    def find(self, pctx, code, ignore_party, force_batch_no, limit):
        if (
            len(self.codes) < 2
            or code not in self.codes
            or ignore_party
            or force_batch_no
            or pctx.get("batch_no")
            or not (pctx.get("uom") and pctx.get("price_list"))
            or limit is not None
            or not self.no_writes()
        ):
            return None
        context = tuple(pctx.get(field) for field in PRICE_FILTERS)
        if self.context is None:
            self.context = context
            self.prices = self.reads(pctx, sorted(self.codes))
        if self.context == context:
            return self.prices.get(code)
        return None


def fetch_unique_prices(frappe, item_details, pctx, codes):
    from pypika.functions import Count, Min

    query, price = item_details._get_item_price_query(frappe._dict(pctx), codes)
    rows = (
        query.select(Min(price.item_code).as_("item_code"))
        .select(*(Min(price[field]).as_(field) for field in PRICE_FIELDS))
        .groupby(price.item_code)
        .having(Count(price.name) == 1)
        .run(as_dict=True)
    )
    return {
        row.item_code: frappe._dict({field: row[field] for field in PRICE_FIELDS})
        for row in rows
    }


def probe_item_price_batch(frappe, verify):
    from erpnext.controllers.accounts_controller import AccountsController
    from erpnext.stock import get_item_details as item_details

    native_resolve = AccountsController.set_missing_item_details
    native_price = item_details.get_item_price
    counters = {"batches": 0, "hits": 0, "fallbacks": 0, "comparisons": 0}
    check_isolation = True

    @wraps(native_resolve)
    def resolve(doc, *args, **kwargs):
        nonlocal check_isolation
        codes = {row.item_code for row in doc.items if row.item_code} if doc.doctype == "Sales Invoice" else ()
        if not doc.flags.get("khitmee_stock_prelocked") or not 2 <= len(codes) <= 200:
            return native_resolve(doc, *args, **kwargs)
        if check_isolation:
            isolation, autocommit = frappe.db.sql("SELECT @@tx_isolation, @@autocommit")[0]
            if isolation != "REPEATABLE-READ" or autocommit:
                raise RuntimeError("Probe requires MariaDB repeatable-read transactions")
            check_isolation = False
        writes = frappe.db.transaction_writes

        def read(pctx, codes):
            counters["batches"] += 1
            return fetch_unique_prices(frappe, item_details, pctx, codes)

        batch = ItemPriceBatch(codes, read, lambda: frappe.db.transaction_writes == writes)

        def get_price(pctx, code, ignore_party=False, force_batch_no=False, limit=1):
            cached = batch.find(pctx, code, ignore_party, force_batch_no, limit)
            if cached is None:
                counters["fallbacks"] += 1
                return native_price(pctx, code, ignore_party, force_batch_no, limit)
            result = [cached.copy()]
            if verify:
                expected = native_price(pctx, code, ignore_party, force_batch_no, limit)
                if result != expected:
                    raise AssertionError(f"Different ERPNext Item Price rows for {code!r}")
                counters["comparisons"] += 1
            counters["hits"] += 1
            return result

        with patch.object(item_details, "get_item_price", get_price):
            return native_resolve(doc, *args, **kwargs)

    installed = patch.object(AccountsController, "set_missing_item_details", resolve)
    installed.start()

    def stop():
        installed.stop()
        if not counters["hits"]:
            raise RuntimeError("ERPNext did not use batched Item Price reads")
        print("APP_ITEM_PRICE_BATCH", counters, flush=True)

    return stop
