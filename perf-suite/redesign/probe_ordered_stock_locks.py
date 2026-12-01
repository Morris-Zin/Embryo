"""Run the same ordered Item and Bin point reads as one MariaDB routine call."""

import json
from collections import deque
from contextvars import ContextVar
from unittest.mock import patch


def batch_input(plan, fresh_snapshot):
    if (
        not fresh_snapshot
        or not 2 <= len(plan.items) <= 200
        or set(plan.items) != plan.shared.keys()
        or tuple(item for item, _ in plan.pairs) != plan.items
        or len({warehouse for _, warehouse in plan.pairs}) != 1
    ):
        return None
    return json.dumps(
        {
            "items": [(item, plan.shared[item]) for item in plan.items],
            "pairs": plan.pairs,
        },
        ensure_ascii=False,
    )


class OrderedReads:
    def __init__(self, sql, plan, payload):
        self.sql = sql
        self.plan = plan
        self.payload = payload
        self.pending = None

    def __call__(self, query, values=(), **options):
        item = "FROM `tabItem` AS item WHERE item.name = %s LOCK IN SHARE MODE" in query
        bin_row = "FROM `tabBin` FORCE INDEX (`unique_item_warehouse`)" in query
        if not item and not bin_row:
            return self.sql(query, values, **options)

        if self.pending is None:
            [(items, bins)] = self.sql(
                "CALL khitmee_probe_ordered_stock_locks(%s)", (self.payload,)
            )
            self.pending = deque()
            for code, row in zip(self.plan.items, json.loads(items)):
                if not row:
                    self.pending.append(((code,), ()))
                    continue
                name, *flags, method = row
                flags = [int(flag) if flag is not None else None for flag in flags]
                self.pending.append(((code,), ((name, *flags, method),)))
            for coordinate, row in zip(self.plan.pairs, json.loads(bins)):
                self.pending.append((coordinate, (tuple(row),) if row else ()))

        if not self.pending or values != self.pending[0][0]:
            raise RuntimeError("Ordered stock lock reads differ from the native plan")
        return self.pending.popleft()[1]


def create_application():
    import frappe
    from khitmee_ops.api import vouchers
    from probe_projected_http import request_kind
    from probe_sql_read_template import create_application as create_template

    native = vouchers.acquire_stock_plan
    application = create_template()
    sale_request = ContextVar("ordered_lock_sale", default=False)

    def acquire(plan, *, fresh_snapshot=True):
        payload = batch_input(plan, fresh_snapshot) if sale_request.get() else None
        if payload is None or frappe.local.db.db_type != "mariadb":
            return native(plan, fresh_snapshot=fresh_snapshot)
        db = frappe.local.db
        reads = OrderedReads(db.sql, plan, payload)
        with patch.object(db, "sql", reads):
            result = native(plan, fresh_snapshot=fresh_snapshot)
        if reads.pending is None or reads.pending:
            raise RuntimeError("Native lock plan did not consume its batch")
        print(f"APP_ORDERED_STOCK_LOCK_BATCH items={len(plan.items)}", flush=True)
        return result

    vouchers.acquire_stock_plan = acquire

    def request(environ, start_response):
        marker = sale_request.set(request_kind(environ) == "sale")
        try:
            return application(environ, start_response)
        finally:
            sale_request.reset(marker)

    return request
