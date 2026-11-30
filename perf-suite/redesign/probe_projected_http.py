"""Measure the disposable projected writer under actual cashier HTTP traffic."""

import subprocess
from functools import partial
from pathlib import Path
from unittest.mock import patch

SITE = "bench-loadtest.localhost"
KERNEL = Path(__file__).with_name("khitmee-posting-kernel")
SALE = "/api/method/khitmee_ops.api.vouchers.submit_sale"
TRANSFER = "/api/method/khitmee_ops.api.vouchers.submit_transfer"


def projected_sale_writer(frappe, kernel):
    from erpnext.controllers.stock_controller import StockController
    from probe_ledger_batch import LedgerBatch
    from probe_sale_projection import (
        UnsupportedProjection,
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
            data, _, _ = project_stock(frappe, kernel, doc, entries)
        except ValueError:
            print("APP_HTTP_PROJECTION sale native", flush=True)
            return original()

        # Once publication begins, errors propagate to Frappe's rollback.
        try:
            post_projected_stock(
                frappe, doc, entries, data, original, fail_after_stock=False,
                ledger_batch=LedgerBatch(frappe, verify=False),
            )
        except UnsupportedProjection:
            print("APP_HTTP_PROJECTION sale native", flush=True)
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

    with subprocess.Popen(
        [KERNEL, f"--project-{kind}"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True
    ) as kernel:
        try:
            if kind == "sale":
                writer, posted = projected_sale_writer(frappe, kernel)
            else:
                writer, posted = projected_transfer_writer(
                    frappe, kernel, ledger_mode="bulk", allow_native=True
                )
            with writer:
                response = application(environ, start_response)
            if posted:
                print(f"APP_HTTP_PROJECTION {kind} projected", flush=True)
        finally:
            try:
                kernel.stdin.close()
            except BrokenPipeError:
                pass
            try:
                status = kernel.wait(timeout=5)
            except subprocess.TimeoutExpired:
                kernel.kill()
                status = kernel.wait()
            if status:
                print(f"APP_HTTP_PROJECTION {kind} kernel exit={status}", flush=True)
    return response


def create_application():
    from frappe.app import application as original

    return partial(run, original)
