"""Measure the disposable projected writer under actual cashier HTTP traffic."""

import json
import subprocess
import time
from functools import partial
from pathlib import Path
from unittest.mock import patch

SITE = "bench-loadtest.localhost"
KERNEL = Path(__file__).with_name("khitmee-posting-kernel")
SALE = "/api/method/khitmee_ops.api.vouchers.submit_sale"
TRANSFER = "/api/method/khitmee_ops.api.vouchers.submit_transfer"


def mismatched_fifo_openings(kind, inputs):
    for line in inputs:
        if kind == "sale":
            openings = [("sale", line["opening_quantity"], line["opening"]["layers"])]
            item = line["opening"]["item_code"]
        else:
            openings = [(leg, line[leg]["quantity"], line[leg]["layers"]) for leg in ("source", "target")]
            item = line["item_code"]
        for leg, quantity, layers in openings:
            queued = sum(layer["qty"] for layer in layers)
            if quantity != queued:
                yield {"item": item, "leg": leg, "ledger_qty": quantity, "fifo_qty": queued}


def calculate_projection(kind, inputs):
    started = time.perf_counter_ns()
    result = subprocess.run(
        [KERNEL, f"--project-{kind}"],
        input=json.dumps(inputs) + "\n",
        stdout=subprocess.PIPE,
        text=True,
        check=True,
        timeout=5,
    )
    elapsed_ms = (time.perf_counter_ns() - started) / 1e6
    response = json.loads(result.stdout)
    if response == {"type": "rejected", "data": "invalid_inventory_state"}:
        print(f"APP_HTTP_FIFO_OPENING {json.dumps(list(mismatched_fifo_openings(kind, inputs)))}", flush=True)
    return response, elapsed_ms


def projected_sale_writer(frappe, calculate):
    from erpnext.controllers.stock_controller import StockController

    from probe_ledger_batch import LedgerBatch
    from probe_sale_projection import (
        UnsupportedProjection,
        log_native_fallback,
        post_projected_stock,
        project_stock,
    )

    native = StockController.make_sl_entries
    posted = []

    def post(doc, entries, *args, **kwargs):
        original = partial(native, doc, entries, *args, **kwargs)
        if doc.docstatus != 1 or not entries or not doc.flags.get("khitmee_stock_prelocked"):
            return original()
        try:
            data, _, _ = project_stock(frappe, calculate, doc, entries)
        except ValueError as error:
            log_native_fallback("sale", error)
            return original()

        # Once publication begins, errors propagate to Frappe's rollback.
        try:
            post_projected_stock(
                frappe, doc, entries, data, original, fail_after_stock=False,
                ledger_batch=LedgerBatch(frappe, verify=False),
            )
        except UnsupportedProjection as error:
            log_native_fallback("sale", error)
            return original()
        posted.append(doc.name)

    return patch.object(StockController, "make_sl_entries", post), posted


def request_kind(environ):
    if environ.get("wsgi.multithread") is not False or environ.get("REQUEST_METHOD") != "POST":
        return None
    host = environ.get("HTTP_X_FRAPPE_SITE_NAME") or environ.get("HTTP_HOST", "").partition(":")[0]
    if host != SITE:
        return None
    path = environ.get("PATH_INFO")
    return {SALE: "sale", TRANSFER: "transfer"}.get(path)


def run(application, environ, start_response):
    kind = request_kind(environ)
    if kind is None:
        return application(environ, start_response)

    import frappe

    from replay_transfer_projection import projected_transfer_writer

    calculate = partial(calculate_projection, kind)
    if kind == "sale":
        writer, posted = projected_sale_writer(frappe, calculate)
    else:
        writer, posted = projected_transfer_writer(
            frappe, calculate, ledger_mode="bulk", allow_native=True
        )
    with writer:
        response = application(environ, start_response)
    if posted:
        print(f"APP_HTTP_PROJECTION {kind} projected", flush=True)
    return response


def create_application():
    from frappe.app import application as original

    return partial(run, original)
