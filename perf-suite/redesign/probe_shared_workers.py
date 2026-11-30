"""Disposable shared-parent replay for the synthetic application site."""

from datetime import date, timedelta
import hashlib
import importlib
import json
import os
from pathlib import Path
import signal
import traceback


MODULES = {
    "cashier": (
        "frappe.app",
        "khitmee_ops.api.vouchers",
        "erpnext.accounts.doctype.sales_invoice.sales_invoice",
        "erpnext.accounts.doctype.purchase_invoice.purchase_invoice",
        "erpnext.stock.doctype.purchase_receipt.purchase_receipt",
        "erpnext.stock.doctype.stock_entry.stock_entry",
    ),
    "general": (
        "frappe.app",
        "frappe.desk.form.load",
        "khitmee_ops.profit_summary.export_service",
        "khitmee_ops.khitmee_ops.report.fast_gross_profit.fast_gross_profit",
    ),
    "jobs": (
        "frappe.utils.background_jobs",
        "khitmee_ops.profit_summary.export_service",
        "khitmee_ops.khitmee_ops.report.fast_gross_profit.fast_gross_profit",
    ),
}


def load(names):
    for name in names:
        importlib.import_module(name)


def read_request(role, user, posting_date):
    import frappe

    cutoff = date.fromisoformat(posting_date) - timedelta(days=1)
    frappe.init(site="bench-loadtest.localhost", sites_path="/home/frappe/frappe-bench/sites")
    frappe.connect()
    try:
        if frappe.conf.db_host != "db":
            raise ValueError("Expected the isolated replay database")
        frappe.set_user(user)
        company = frappe.db.get_single_value("Global Defaults", "default_company")
        filters = {
            "company": company,
            "from_date": (cutoff - timedelta(days=30)).isoformat(),
            "to_date": cutoff.isoformat(),
            "group_by": "Invoice",
        }
        if role == "general":
            rows = frappe.get_list(
                "Sales Invoice",
                filters={"company": company, "docstatus": 1, "posting_date": ["<=", cutoff]},
                fields=["name", "customer", "posting_date", "grand_total"],
                order_by="posting_date desc, name asc",
                limit_page_length=100,
            )
        else:
            from khitmee_ops.profit_summary.export_service import (
                authorize_profit_request,
                run_detail_gross_profit,
            )

            authorize_profit_request(filters, user, require_export=True)
            _, rows = run_detail_gross_profit(filters, enforce_budget=True)
        if not rows:
            raise ValueError(f"Empty {role} result in the synthetic workload")
        payload = json.dumps(rows, sort_keys=True, default=str, separators=(",", ":"))
        return {"rows": len(rows), "digest": hashlib.sha256(payload.encode()).hexdigest()}
    finally:
        frappe.db.rollback()
        frappe.destroy()


def run_sibling(role, user, posting_date, release):
    import frappe

    load(MODULES[role])
    first = read_request(role, user, posting_date)
    try:
        read_request(role, "Guest", posting_date)
    except frappe.PermissionError:
        pass
    else:
        raise ValueError(f"Guest unexpectedly accessed the {role} result")
    second = read_request(role, user, posting_date)
    if first != second:
        raise ValueError(f"Different {role} result after request state reset")
    print("APP_SHARED_WORKER_RESULT " + json.dumps({"role": role, "guest_denied": True, **first}), flush=True)
    os.read(release, 1)


def require_clean_parent(site):
    if site or len(list(Path("/proc/self/task").iterdir())) != 1:
        raise RuntimeError("Expected only import state in the shared parent")
    for link in list(Path("/proc/self/fd").iterdir()):
        try:
            target = os.readlink(link)
        except FileNotFoundError:
            continue
        if target.startswith("socket:"):
            raise RuntimeError("Unexpected socket in the shared parent")


def run_shared_workers(source, mode, users, posting_date):
    if mode == "prefork":
        load(dict.fromkeys(name for names in MODULES.values() for name in names))
        import frappe

        require_clean_parent(getattr(frappe.local, "site", None))
    processes = {}
    release, keep_open = os.pipe()
    try:
        for role in ("general", "jobs", "cashier"):
            pid = os.fork()
            if pid != 0:
                processes[role] = pid
                continue
            os.close(keep_open)
            try:
                if role == "cashier":
                    exec(compile(source, "<cashier replay>", "exec"), {"__name__": "__main__"})
                else:
                    run_sibling(role, users[role], posting_date, release)
                os._exit(0)
            except BaseException:
                traceback.print_exc()
                os._exit(1)
        os.close(release)
        _, cashier_status = os.waitpid(processes.pop("cashier"), 0)
        # Closing the only writer releases the read-only siblings.
        os.close(keep_open)
        keep_open = None
        for role, pid in list(processes.items()):
            _, status = os.waitpid(pid, 0)
            del processes[role]
            if status:
                raise RuntimeError(f"{role} failed with status {status}")
        if cashier_status:
            raise RuntimeError(f"cashier failed with status {cashier_status}")
    finally:
        if keep_open is not None:
            os.close(keep_open)
        for pid in processes.values():
            os.kill(pid, signal.SIGTERM)
            os.waitpid(pid, 0)
