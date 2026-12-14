#!/usr/bin/env python3
"""Deterministic two-session stock-serialization reproduction for GitHub issue #471.

The in-container runner pauses ERPNext immediately after a selected previous-SLE
FOR UPDATE read, starts a native khitmee-edge sale on the same item/warehouse,
and only then releases ERPNext. Final state is audited by replaying the active FIFO
ledger from zero, independently of the persisted qty/valuation chain.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from datetime import UTC, date, datetime, timedelta
from decimal import Decimal, InvalidOperation
from http.cookies import SimpleCookie
from pathlib import Path
from typing import Any

PROJECT = os.environ.get("KHITMEE_S471_PROJECT", "khitmee-s471-serial")
FORBIDDEN_PROJECTS = {
    "khitmee-erpnext",
    "khitmee-perf",
    "khitmee-oracle",
    "khitmee-w4-throughput",
}
DEFAULT_SITE = "bench-loadtest.localhost"
DEFAULT_EDGE_URL = "http://khitmee-edge:8088"
DEFAULT_IMAGE = "frappe/erpnext:v16.60.0"
ROOT = Path(__file__).resolve().parents[2]
QTY_TOL = Decimal("0.000001")
VALUE_TOL = Decimal("0.0051")


def dec(value: Any) -> Decimal:
    if value is None or value == "":
        return Decimal(0)
    if isinstance(value, Decimal):
        return value
    try:
        return Decimal(str(value))
    except (InvalidOperation, ValueError) as exc:
        raise ValueError(f"not a decimal: {value!r}") from exc


def json_default(value: Any) -> str:
    if isinstance(value, Decimal):
        return format(value, "f")
    if isinstance(value, (datetime, date, timedelta)):
        return str(value)
    return str(value)


def atomic_write_json(path: str | Path, payload: dict[str, Any]) -> None:
    target = Path(path)
    tmp = target.with_suffix(target.suffix + ".tmp")
    tmp.write_text(
        json.dumps(payload, indent=2, default=json_default) + "\n", encoding="utf-8"
    )
    tmp.replace(target)


def read_json(path: str | Path) -> dict[str, Any]:
    return json.loads(Path(path).read_text(encoding="utf-8"))


def capture_processlist(frappe) -> list[dict[str, Any]]:
    rows = frappe.db.sql(
        """
        SELECT ID, HOST, COMMAND, TIME, STATE, LEFT(INFO, 2000) AS info
        FROM information_schema.PROCESSLIST
        WHERE COMMAND <> 'Sleep'
        ORDER BY TIME DESC
        """,
        as_dict=True,
    )
    return [
        {
            "id": row.get("ID"),
            "host": row.get("HOST"),
            "command": row.get("COMMAND"),
            "time": row.get("TIME"),
            "state": row.get("STATE"),
            "info": row.get("info"),
        }
        for row in rows
        if "information_schema.PROCESSLIST" not in (row.get("info") or "")
    ]


class FrappeHttpClient:
    def __init__(self, base_url: str, site_name: str, *, timeout: float = 60.0):
        self.base_url = base_url.rstrip("/")
        self.site_name = site_name
        self.timeout = timeout
        self.sid: str | None = None
        self.csrf_token: str | None = None

    def clone(self) -> FrappeHttpClient:
        other = FrappeHttpClient(self.base_url, self.site_name, timeout=self.timeout)
        other.sid = self.sid
        other.csrf_token = self.csrf_token
        return other

    def _headers(self, extra: dict[str, str] | None = None) -> dict[str, str]:
        headers = {
            "Accept": "application/json",
            "Host": self.site_name,
            "X-Frappe-Site-Name": self.site_name,
        }
        if self.sid:
            headers["Cookie"] = f"sid={self.sid}"
        if self.csrf_token:
            headers["X-Frappe-CSRF-Token"] = self.csrf_token
        if extra:
            headers.update(extra)
        return headers

    def request(
        self,
        method: str,
        path: str,
        *,
        json_body: dict[str, Any] | None = None,
        form_body: dict[str, str] | None = None,
        extra_headers: dict[str, str] | None = None,
    ) -> tuple[int, dict[str, str], bytes, list[str]]:
        data = None
        headers = self._headers(extra_headers)
        if json_body is not None:
            data = json.dumps(json_body, default=json_default).encode("utf-8")
            headers["Content-Type"] = "application/json"
        elif form_body is not None:
            data = urllib.parse.urlencode(form_body).encode("utf-8")
            headers["Content-Type"] = "application/x-www-form-urlencoded"
        req = urllib.request.Request(
            self.base_url + path, data=data, headers=headers, method=method
        )
        try:
            with urllib.request.urlopen(req, timeout=self.timeout) as resp:
                return (
                    int(resp.status),
                    {k.lower(): v for k, v in resp.headers.items()},
                    resp.read(),
                    list(resp.headers.get_all("Set-Cookie") or []),
                )
        except urllib.error.HTTPError as exc:
            return (
                int(exc.code),
                {k.lower(): v for k, v in (exc.headers.items() if exc.headers else ())},
                exc.read(),
                list(exc.headers.get_all("Set-Cookie") or []) if exc.headers else [],
            )

    def login(self, user: str, password: str) -> None:
        status, _headers, raw, set_cookies = self.request(
            "POST", "/api/method/login", form_body={"usr": user, "pwd": password}
        )
        if status != 200:
            raise RuntimeError(
                f"edge login failed for {user}: HTTP {status}: {raw[:300]!r}"
            )
        cookie = SimpleCookie()
        for raw_cookie in set_cookies:
            cookie.load(raw_cookie)
        if "sid" in cookie:
            self.sid = cookie["sid"].value
        if "csrf_token" in cookie:
            self.csrf_token = cookie["csrf_token"].value
        if not self.sid:
            raise RuntimeError("edge login returned no sid cookie")
        if not self.csrf_token:
            try:
                body = json.loads(raw.decode("utf-8"))
                msg = body.get("message") if isinstance(body, dict) else None
                if isinstance(msg, dict) and msg.get("csrf_token"):
                    self.csrf_token = str(msg["csrf_token"])
            except ValueError:
                pass
        app_status, _app_headers, app_raw, _app_cookies = self.request(
            "GET",
            "/app",
            extra_headers={"Accept": "text/html,application/xhtml+xml"},
        )
        if 200 <= app_status < 400:
            html = app_raw.decode("utf-8", errors="replace")
            match = re.search(
                r"(?:frappe\.csrf_token|window\.csrf_token)\s*=\s*[\"']([^\"']+)[\"']",
                html,
            )
            if match:
                self.csrf_token = match.group(1)

    def post_json(self, path: str, payload: dict[str, Any]) -> dict[str, Any]:
        status, headers, raw, _cookies = self.request("POST", path, json_body=payload)
        try:
            body = json.loads(raw.decode("utf-8")) if raw else {}
        except ValueError:
            body = {"raw": raw.decode("utf-8", errors="replace")}
        return {"status_code": status, "headers": headers, "body": body}


def extract_handler(
    headers: dict[str, str] | None, body: Any
) -> tuple[str, str | None]:
    hdrs = headers or {}
    handled_by = body.get("handled_by") if isinstance(body, dict) else None
    fallback_reason = body.get("fallback_reason") if isinstance(body, dict) else None
    if not handled_by:
        handled_by = hdrs.get("x-khitmee-edge-handler") or "unknown"
    if not fallback_reason:
        fallback_reason = hdrs.get("x-khitmee-edge-fallback-reason") or hdrs.get(
            "x-khitmee-fallback-reason"
        )
    return str(handled_by), str(fallback_reason) if fallback_reason else None


def connect_frappe(site: str):
    import frappe

    frappe.init(site=site, sites_path="/home/frappe/frappe-bench/sites")
    frappe.connect()
    return frappe


def sql_dicts(frappe, query: str, params: tuple[Any, ...] = ()) -> list[dict[str, Any]]:
    return [dict(row) for row in (frappe.db.sql(query, params, as_dict=True) or [])]


def warehouse(frappe, logical_name: str) -> str:
    rows = frappe.get_all(
        "Warehouse",
        filters={"name": ("like", logical_name + "%"), "is_group": 0},
        pluck="name",
        limit=1,
    )
    if not rows:
        raise RuntimeError(f"warehouse not found: {logical_name}")
    return rows[0]


def company_accounts(frappe, company: str) -> tuple[str | None, str | None]:
    abbr = frappe.get_value("Company", company, "abbr")
    expense = f"Stock Adjustment - {abbr}"
    cost_center = f"Main - {abbr}"
    return (
        expense if frappe.db.exists("Account", expense) else None,
        cost_center if frappe.db.exists("Cost Center", cost_center) else None,
    )


def ensure_item(frappe, item_code: str) -> None:
    if frappe.db.exists("Item", item_code):
        return
    item_group = frappe.get_value(
        "Item", {"is_stock_item": 1}, "item_group"
    ) or frappe.get_value("Item Group", {"is_group": 0}, "name")
    if not item_group:
        raise RuntimeError("no usable Item Group found")
    doc = frappe.get_doc(
        {
            "doctype": "Item",
            "item_code": item_code,
            "item_name": item_code,
            "description": item_code,
            "item_group": item_group,
            "stock_uom": "Nos",
            "is_stock_item": 1,
            "include_item_in_manufacturing": 0,
            "valuation_method": "FIFO",
        }
    )
    doc.insert(ignore_permissions=True)
    if not frappe.db.exists(
        "Item Price",
        {"item_code": item_code, "price_list": "Standard Selling", "selling": 1},
    ):
        price = frappe.get_doc(
            {
                "doctype": "Item Price",
                "item_code": item_code,
                "item_name": item_code,
                "price_list": "Standard Selling",
                "selling": 1,
                "buying": 0,
                "currency": "USD",
                "uom": "Nos",
                "price_list_rate": 50,
                "valid_from": "2026-01-01",
            }
        )
        price.insert(ignore_permissions=True)
    frappe.db.commit()


def stock_entry_doc(
    frappe,
    entry_type: str,
    item_code: str,
    qty: float,
    *,
    source: str | None,
    target: str | None,
    company: str,
    rate: float | None = None,
    posting_at: datetime | None = None,
):
    expense, cost_center = company_accounts(frappe, company)
    row: dict[str, Any] = {
        "item_code": item_code,
        "qty": qty,
        "uom": "Nos",
        "stock_uom": "Nos",
        "conversion_factor": 1,
    }
    if source:
        row["s_warehouse"] = source
    if target:
        row["t_warehouse"] = target
    if rate is not None:
        row["basic_rate"] = rate
    if expense:
        row["expense_account"] = expense
    if cost_center:
        row["cost_center"] = cost_center
    return frappe.get_doc(
        {
            "doctype": "Stock Entry",
            "stock_entry_type": entry_type,
            "purpose": entry_type,
            "company": company,
            "posting_date": (posting_at or frappe.utils.now_datetime())
            .date()
            .isoformat(),
            "posting_time": (posting_at or frappe.utils.now_datetime())
            .time()
            .isoformat(),
            "set_posting_time": 1,
            "items": [row],
        }
    )


def submit_stock_entry(
    frappe,
    entry_type: str,
    item_code: str,
    qty: float,
    *,
    source: str | None,
    target: str | None,
    company: str,
    rate: float | None = None,
    posting_at: datetime | None = None,
) -> str:
    doc = stock_entry_doc(
        frappe,
        entry_type,
        item_code,
        qty,
        source=source,
        target=target,
        company=company,
        rate=rate,
        posting_at=posting_at,
    )
    doc.insert(ignore_permissions=True)
    doc.submit()
    frappe.db.commit()
    return doc.name


def prepare_fixture(frappe, case: str, run_token: str) -> dict[str, Any]:
    item_code = f"K471-{case[:1].upper()}-{run_token}"[:24]
    source = warehouse(frappe, "Dist Hub 1")
    target = warehouse(frappe, "Shop 2")
    overflow = warehouse(frappe, "Shop 1")
    company = frappe.get_value("Warehouse", source, "company")
    ensure_item(frappe, item_code)
    frappe.db.rollback()
    seeds = []
    posting_base = frappe.utils.now_datetime() - timedelta(minutes=10)
    seeds.append(
        submit_stock_entry(
            frappe,
            "Material Receipt",
            item_code,
            100,
            source=None,
            target=source,
            company=company,
            rate=20,
            posting_at=posting_base,
        )
    )
    seeds.append(
        submit_stock_entry(
            frappe,
            "Material Receipt",
            item_code,
            60,
            source=None,
            target=source,
            company=company,
            rate=20,
            posting_at=posting_base + timedelta(seconds=1),
        )
    )
    seeds.append(
        submit_stock_entry(
            frappe,
            "Material Receipt",
            item_code,
            10,
            source=None,
            target=overflow,
            company=company,
            rate=30,
            posting_at=posting_base + timedelta(seconds=2),
        )
    )
    if case == "submit":
        seeds.append(
            submit_stock_entry(
                frappe,
                "Material Receipt",
                item_code,
                1,
                source=None,
                target=target,
                company=company,
                rate=5,
                posting_at=posting_base + timedelta(seconds=3),
            )
        )
        seeds.append(
            submit_stock_entry(
                frappe,
                "Material Issue",
                item_code,
                1,
                source=target,
                target=None,
                company=company,
                posting_at=posting_base + timedelta(seconds=4),
            )
        )
    frappe.db.rollback()
    return {
        "item_code": item_code,
        "source_warehouse": source,
        "target_warehouse": target,
        "overflow_warehouse": overflow,
        "company": company,
        "seed_vouchers": seeds,
        "posting_base": posting_base.isoformat(),
    }


def install_prevsle_gate(
    frappe,
    *,
    item_code: str,
    held_path: str,
    release_path: str,
    timeout: float,
    lock_warehouse: str = "",
) -> None:
    from erpnext.stock import stock_ledger

    original = stock_ledger.get_previous_sle_of_current_voucher
    fired = False

    def gated(args, *extra_args, **extra_kwargs):
        nonlocal fired
        result = original(args, *extra_args, **extra_kwargs)
        if (
            not fired
            and result
            and args.get("item_code") == item_code
            and (not lock_warehouse or args.get("warehouse") == lock_warehouse)
        ):
            fired = True
            atomic_write_json(
                held_path,
                {
                    "held_after_previous_sle_for_update": True,
                    "pid": os.getpid(),
                    "args": {
                        k: args.get(k)
                        for k in (
                            "item_code",
                            "warehouse",
                            "posting_date",
                            "posting_time",
                            "posting_datetime",
                            "voucher_type",
                            "voucher_no",
                            "creation",
                            "sle_id",
                            "cancelled",
                        )
                    },
                    "previous_sle": {
                        k: result.get(k)
                        for k in (
                            "name",
                            "item_code",
                            "warehouse",
                            "qty_after_transaction",
                            "valuation_rate",
                            "stock_value",
                            "stock_queue",
                            "posting_datetime",
                            "creation",
                            "voucher_type",
                            "voucher_no",
                        )
                    }
                    if result
                    else {},
                    "held_at": datetime.now(UTC).isoformat().replace("+00:00", "Z"),
                },
            )
            deadline = time.monotonic() + timeout
            while not os.path.exists(release_path):
                if time.monotonic() > deadline:
                    raise RuntimeError(
                        "timed out waiting for reproduction release gate"
                    )
                time.sleep(0.05)
        return result

    stock_ledger.get_previous_sle_of_current_voucher = gated


def worker_main(args: argparse.Namespace) -> int:
    frappe = connect_frappe(args.site)
    frappe.set_user(args.user)
    install_prevsle_gate(
        frappe,
        item_code=args.item_code,
        held_path=args.held_path,
        release_path=args.release_path,
        timeout=args.gate_timeout,
        lock_warehouse=args.lock_warehouse,
    )
    result: dict[str, Any] = {"case": args.worker_case}
    try:
        if args.worker_case == "cancel":
            doc = frappe.get_doc("Stock Entry", args.voucher_no)
            if doc.docstatus != 1:
                raise RuntimeError(
                    f"cancel fixture voucher {args.voucher_no} is not submitted"
                )
            doc.cancel()
            result["voucher_no"] = args.voucher_no
        else:
            doc = stock_entry_doc(
                frappe,
                "Material Transfer",
                args.item_code,
                args.transfer_qty,
                source=args.source_warehouse,
                target=args.target_warehouse,
                company=args.company,
            )
            doc.insert(ignore_permissions=True)
            doc.submit()
            result["voucher_no"] = doc.name
        frappe.db.commit()
        result["ok"] = True
    except Exception as exc:
        frappe.db.rollback()
        result["ok"] = False
        result["error"] = f"{type(exc).__name__}: {exc}"
        result["traceback"] = frappe.get_traceback()
        atomic_write_json(args.done_path, result)
        return 1
    atomic_write_json(args.done_path, result)
    return 0


def ledger_rows(
    frappe, item_code: str, warehouse_name: str, *, active_only: bool = True
) -> list[dict[str, Any]]:
    cancelled = "AND is_cancelled = 0" if active_only else ""
    return sql_dicts(
        frappe,
        f"""
        SELECT name, item_code, warehouse, posting_datetime, creation, actual_qty,
               qty_after_transaction, incoming_rate, outgoing_rate, valuation_rate,
               stock_value, stock_value_difference, stock_queue, voucher_type, voucher_no,
               voucher_detail_no, is_cancelled
        FROM `tabStock Ledger Entry`
        WHERE item_code = %s AND warehouse = %s {cancelled}
        ORDER BY posting_datetime ASC, creation ASC, name ASC
        """,
        (item_code, warehouse_name),
    )


def parse_queue(raw: Any) -> list[list[Decimal]]:
    if raw in (None, ""):
        return []
    if isinstance(raw, str):
        try:
            raw = json.loads(raw)
        except ValueError:
            return []
    out: list[list[Decimal]] = []
    if isinstance(raw, list):
        for layer in raw:
            if isinstance(layer, (list, tuple)) and len(layer) >= 2:
                out.append([dec(layer[0]), dec(layer[1])])
    return out


def normalize_queue(queue: list[list[Decimal]]) -> list[list[Decimal]]:
    collapsed: list[list[Decimal]] = []
    for qty, rate in queue:
        if abs(qty) <= QTY_TOL:
            continue
        if collapsed and abs(collapsed[-1][1] - rate) <= VALUE_TOL:
            collapsed[-1][0] += qty
        else:
            collapsed.append([qty, rate])
    return collapsed


def queue_json(queue: list[list[Decimal]]) -> list[list[str]]:
    return [[format(q, "f"), format(r, "f")] for q, r in normalize_queue(queue)]


def consume_fifo(queue: list[list[Decimal]], qty: Decimal) -> Decimal:
    need = qty
    cost = Decimal(0)
    while need > QTY_TOL:
        if not queue:
            raise RuntimeError(f"FIFO queue exhausted with {need} still to consume")
        layer_qty, layer_rate = queue[0]
        take = min(layer_qty, need)
        cost += take * layer_rate
        layer_qty -= take
        need -= take
        if layer_qty <= QTY_TOL:
            queue.pop(0)
        else:
            queue[0][0] = layer_qty
    return cost


def replay_fifo(rows: list[dict[str, Any]]) -> dict[str, Any]:
    qty = Decimal(0)
    value = Decimal(0)
    queue: list[list[Decimal]] = []
    mismatches: list[dict[str, Any]] = []
    replayed = []
    for row in rows:
        delta = dec(row.get("actual_qty"))
        note = {
            "name": row.get("name"),
            "voucher_no": row.get("voucher_no"),
            "actual_qty": format(delta, "f"),
        }
        try:
            if delta > 0:
                rate = dec(row.get("incoming_rate"))
                if rate == 0:
                    rate = dec(row.get("valuation_rate"))
                cost = delta * rate
                qty += delta
                value += cost
                queue.append([delta, rate])
                note["incoming_rate_used"] = format(rate, "f")
            elif delta < 0:
                issue_qty = -delta
                cost = consume_fifo(queue, issue_qty)
                qty -= issue_qty
                value -= cost
                note["fifo_outgoing_rate"] = format(cost / issue_qty, "f")
            expected_rate = (value / qty) if qty else Decimal(0)
            actual_qty_after = dec(row.get("qty_after_transaction"))
            actual_value = dec(row.get("stock_value"))
            actual_queue = parse_queue(row.get("stock_queue"))
            row_bad = []
            if abs(actual_qty_after - qty) > QTY_TOL:
                row_bad.append("qty_after_transaction")
            if abs(actual_value - value) > VALUE_TOL:
                row_bad.append("stock_value")
            actual_active_queue = normalize_queue(actual_queue)
            expected_active_queue = normalize_queue(queue)
            if (actual_active_queue or expected_active_queue) and (
                len(actual_active_queue) != len(expected_active_queue)
                or any(
                    abs(aq - eq) > QTY_TOL or abs(ar - er) > VALUE_TOL
                    for (aq, ar), (eq, er) in zip(
                        actual_active_queue, expected_active_queue
                    )
                )
            ):
                row_bad.append("stock_queue")
            note["expected"] = {
                "qty_after_transaction": format(qty, "f"),
                "stock_value": format(value, "f"),
                "valuation_rate": format(expected_rate, "f"),
                "stock_queue": queue_json(queue),
            }
            note["actual"] = {
                "qty_after_transaction": format(actual_qty_after, "f"),
                "stock_value": format(actual_value, "f"),
                "valuation_rate": format(dec(row.get("valuation_rate")), "f"),
                "stock_queue": queue_json(actual_queue),
            }
            if row_bad:
                note["mismatch_fields"] = row_bad
                mismatches.append(note)
            replayed.append(note)
        except (InvalidOperation, TypeError, ValueError, RuntimeError) as exc:
            note["mismatch_fields"] = ["replay_error"]
            note["error"] = str(exc)
            mismatches.append(note)
            replayed.append(note)
            break
    return {
        "passed": not mismatches,
        "mismatches": mismatches,
        "final": {
            "actual_qty": format(qty, "f"),
            "stock_value": format(value, "f"),
            "valuation_rate": format((value / qty) if qty else Decimal(0), "f"),
            "stock_queue": queue_json(queue),
        },
        "row_count": len(rows),
        "replayed_rows": replayed,
    }


def audit_item(frappe, item_code: str, warehouses: list[str]) -> dict[str, Any]:
    out: dict[str, Any] = {"passed": True, "warehouses": {}}
    for wh in warehouses:
        rows = ledger_rows(frappe, item_code, wh, active_only=True)
        replay = replay_fifo(rows)
        bin_rows = sql_dicts(
            frappe,
            "SELECT name, actual_qty, valuation_rate, stock_value FROM `tabBin` WHERE item_code = %s AND warehouse = %s LIMIT 1",
            (item_code, wh),
        )
        bin_row = bin_rows[0] if bin_rows else {}
        final = replay["final"]
        bin_bad = []
        if not bin_row:
            bin_bad.append("missing_bin")
        else:
            if abs(dec(bin_row.get("actual_qty")) - dec(final["actual_qty"])) > QTY_TOL:
                bin_bad.append("actual_qty")
            if (
                abs(dec(bin_row.get("stock_value")) - dec(final["stock_value"]))
                > VALUE_TOL
            ):
                bin_bad.append("stock_value")
        cancelled_count = frappe.db.sql(
            "SELECT COUNT(*) FROM `tabStock Ledger Entry` WHERE item_code = %s AND warehouse = %s AND is_cancelled = 1",
            (item_code, wh),
        )[0][0]
        wh_passed = replay["passed"] and not bin_bad
        out["passed"] = out["passed"] and wh_passed
        out["warehouses"][wh] = {
            "passed": wh_passed,
            "chain": replay,
            "bin": bin_row,
            "bin_mismatch_fields": bin_bad,
            "cancelled_rows": int(cancelled_count or 0),
        }
    return out


class EdgeCall:
    def __init__(self, client: FrappeHttpClient, payload: dict[str, Any]):
        self.client = client.clone()
        self.payload = payload
        self.done = threading.Event()
        self.started_at = 0.0
        self.finished_at = 0.0
        self.response: dict[str, Any] | None = None
        self.error: str | None = None
        self.thread = threading.Thread(target=self._run, daemon=True)

    def _run(self) -> None:
        try:
            self.response = self.client.post_json(
                "/api/method/khitmee_ops.api.vouchers.submit_sale", self.payload
            )
        except Exception as exc:
            self.error = f"{type(exc).__name__}: {exc}"
        finally:
            self.finished_at = time.monotonic()
            self.done.set()

    def start(self) -> None:
        self.started_at = time.monotonic()
        self.thread.start()

    def elapsed(self) -> float | None:
        if self.started_at and self.finished_at:
            return self.finished_at - self.started_at
        return None


def wait_for_file(path: str, timeout: float) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if os.path.exists(path):
            return True
        time.sleep(0.05)
    return False


def run_cancel_control(frappe, args: argparse.Namespace, token: str) -> dict[str, Any]:
    fixture = prepare_fixture(frappe, "cancel", f"{token}x")
    item = fixture["item_code"]
    source = fixture["source_warehouse"]
    target = fixture["target_warehouse"]
    overflow = fixture["overflow_warehouse"]
    posting_base = datetime.fromisoformat(fixture["posting_base"])
    transfer = submit_stock_entry(
        frappe,
        "Material Transfer",
        item,
        100,
        source=source,
        target=target,
        company=fixture["company"],
        posting_at=posting_base + timedelta(seconds=3),
    )
    future = submit_stock_entry(
        frappe,
        "Material Receipt",
        item,
        40,
        source=None,
        target=source,
        company=fixture["company"],
        rate=20,
        posting_at=posting_base + timedelta(seconds=4),
    )
    doc = frappe.get_doc("Stock Entry", transfer)
    doc.cancel()
    frappe.db.commit()
    control_issue = submit_stock_entry(
        frappe,
        "Material Issue",
        item,
        1,
        source=source,
        target=None,
        company=fixture["company"],
        posting_at=posting_base + timedelta(seconds=5),
    )
    audit = audit_item(frappe, item, [source, target, overflow])
    return {
        "fixture": fixture,
        "initial_voucher": transfer,
        "future_voucher": future,
        "control_issue_voucher": control_issue,
        "independent_fifo_repost_audit": audit,
        "corruption_detected": not audit.get("passed", False),
    }


def run_case(
    frappe, edge_client: FrappeHttpClient, args: argparse.Namespace, case: str
) -> dict[str, Any]:
    token = f"{int(time.time()) % 1000000:06d}{os.getpid() % 1000:03d}"
    fixture = prepare_fixture(frappe, case, token)
    item = fixture["item_code"]
    source = fixture["source_warehouse"]
    target = fixture["target_warehouse"]
    overflow = fixture["overflow_warehouse"]
    case_report: dict[str, Any] = {
        "case": case,
        "fixture": fixture,
        "harness_passed": False,
        "errors": [],
    }

    initial_voucher = None
    if case == "cancel":
        case_report["cancel_control"] = run_cancel_control(frappe, args, token)
        posting_base = datetime.fromisoformat(fixture["posting_base"])
        initial_voucher = submit_stock_entry(
            frappe,
            "Material Transfer",
            item,
            100,
            source=source,
            target=target,
            company=fixture["company"],
            posting_at=posting_base + timedelta(seconds=3),
        )
        case_report["initial_voucher"] = initial_voucher
        future_voucher = submit_stock_entry(
            frappe,
            "Material Receipt",
            item,
            40,
            source=None,
            target=source,
            company=fixture["company"],
            rate=20,
            posting_at=posting_base + timedelta(seconds=4),
        )
        case_report["future_voucher"] = future_voucher

    gate_id = f"k471-{case}-{os.getpid()}-{int(time.time() * 1000)}"
    held_path = f"/tmp/{gate_id}.held.json"
    release_path = f"/tmp/{gate_id}.release"
    done_path = f"/tmp/{gate_id}.done.json"
    stdout_path = f"/tmp/{gate_id}.worker.out"
    stderr_path = f"/tmp/{gate_id}.worker.err"
    for path in (held_path, release_path, done_path, stdout_path, stderr_path):
        try:
            os.unlink(path)
        except FileNotFoundError:
            pass

    worker_cmd = [
        sys.executable,
        os.path.abspath(__file__),
        "--inside-container",
        "--worker",
        "--worker-case",
        case,
        "--site",
        args.site,
        "--user",
        args.user,
        "--item-code",
        item,
        "--source-warehouse",
        source,
        "--target-warehouse",
        target,
        "--lock-warehouse",
        source,
        "--company",
        fixture["company"],
        "--held-path",
        held_path,
        "--release-path",
        release_path,
        "--done-path",
        done_path,
        "--gate-timeout",
        str(args.gate_timeout),
    ]
    if case == "cancel":
        worker_cmd.extend(["--voucher-no", initial_voucher or ""])
    else:
        worker_cmd.extend(["--transfer-qty", "100"])

    with open(stdout_path, "wb") as stdout, open(stderr_path, "wb") as stderr:
        proc = subprocess.Popen(worker_cmd, stdout=stdout, stderr=stderr)
    case_report["worker"] = {
        "pid": proc.pid,
        "stdout_path": stdout_path,
        "stderr_path": stderr_path,
    }

    if not wait_for_file(held_path, args.hold_timeout):
        proc.kill()
        case_report["errors"].append("worker did not reach the previous-SLE lock point")
        return finish_case(frappe, case_report, item, [source, target, overflow])
    held = read_json(held_path)
    case_report["lock_point"] = held
    processlist_snapshots: dict[str, list[dict[str, Any]]] = {}
    processlist_snapshots["at_lock_point"] = capture_processlist(frappe)
    case_report["processlist_snapshots"] = processlist_snapshots
    held_wh = ((held.get("args") or {}).get("warehouse") or "").strip()
    edge_source = target if held_wh == target else held_wh or source
    edge_payload = {
        "client_voucher_id": f"s471-{case}-{token}",
        "warehouse": edge_source,
        "customer": "KM-CUST-0001",
        "price_list": "Standard Selling",
        "items": [{"item_code": item, "qty": 1}],
        "printer_type": "voucher",
        "override_rate": False,
    }
    case_report["edge_request"] = edge_payload
    edge_call = EdgeCall(edge_client, edge_payload)
    edge_call.start()
    time.sleep(2.0)
    processlist_snapshots["two_seconds_after_edge_start"] = capture_processlist(frappe)
    remaining_wait = max(0.0, args.edge_wait_seconds - 2.0)
    edge_call.done.wait(remaining_wait)
    completed_before_release = edge_call.done.is_set()
    case_report["edge_completed_before_release"] = completed_before_release
    processlist_snapshots["before_release"] = capture_processlist(frappe)
    Path(release_path).write_text("release\n", encoding="utf-8")
    edge_call.done.wait(args.gate_timeout)
    processlist_snapshots["after_gate_wait"] = capture_processlist(frappe)
    worker_rc = proc.wait(timeout=args.gate_timeout)
    case_report["worker"]["returncode"] = worker_rc
    if os.path.exists(done_path):
        case_report["worker_result"] = read_json(done_path)
    else:
        case_report["errors"].append("worker wrote no result")
    if os.path.exists(stderr_path):
        stderr_text = Path(stderr_path).read_text(encoding="utf-8", errors="replace")
        if stderr_text.strip():
            case_report["worker_stderr_tail"] = stderr_text[-4000:]
    if edge_call.error:
        case_report["errors"].append(f"edge call error: {edge_call.error}")
    elif edge_call.response is None:
        case_report["errors"].append("edge call did not complete")
    else:
        response = edge_call.response
        handled_by, fallback_reason = extract_handler(
            response.get("headers"), response.get("body")
        )
        message = (
            (response.get("body") or {}).get("message")
            if isinstance(response.get("body"), dict)
            else None
        )
        case_report["edge_response"] = {
            "status_code": response.get("status_code"),
            "handled_by": handled_by,
            "fallback_reason": fallback_reason,
            "voucher_no": (message or {}).get("voucher_no")
            if isinstance(message, dict)
            else None,
            "elapsed_seconds": edge_call.elapsed(),
            "body_excerpt": response.get("body"),
        }
        if response.get("status_code") != 200:
            case_report["errors"].append(
                f"edge HTTP status {response.get('status_code')}"
            )
        if handled_by != "rust" or fallback_reason:
            case_report["errors"].append(
                f"edge was not native rust: handled_by={handled_by} fallback={fallback_reason}"
            )
    if worker_rc != 0 or not ((case_report.get("worker_result") or {}).get("ok")):
        case_report["errors"].append("ERPNext worker failed")

    before_release_info = "\n".join(
        row.get("info") or "" for row in processlist_snapshots.get("before_release", [])
    )
    case_report["edge_reached_sle_insert_before_release"] = (
        before_release_info.startswith("INSERT INTO `tabStock Ledger Entry`")
        or ("\nINSERT INTO `tabStock Ledger Entry`" in before_release_info)
    )
    return finish_case(frappe, case_report, item, [source, target, overflow])


def finish_case(
    frappe, case_report: dict[str, Any], item: str, warehouses: list[str]
) -> dict[str, Any]:
    frappe.db.rollback()
    audit = audit_item(frappe, item, warehouses)
    case_report["independent_fifo_repost_audit"] = audit
    case_report["corruption_detected"] = not audit["passed"]
    case_report["harness_passed"] = not case_report["errors"]
    return case_report


def inside_main(args: argparse.Namespace) -> int:
    if args.worker:
        return worker_main(args)
    frappe = connect_frappe(args.site)
    frappe.set_user(args.user)
    edge_client = FrappeHttpClient(args.edge_url, args.site, timeout=args.timeout)
    edge_client.login(args.user, args.admin_password)
    report: dict[str, Any] = {
        "schema": "khitmee.stock_serialization_471.v1",
        "issue": 471,
        "site": args.site,
        "edge_url": args.edge_url,
        "project": PROJECT,
        "edge_binary_sha256": args.edge_binary_sha256,
        "created_at": datetime.now(UTC).isoformat().replace("+00:00", "Z"),
        "method": "ERPNext is paused after its first previous-SLE FOR UPDATE read; a native edge sale is started on the same item/warehouse before ERPNext is released. Final state is independently replayed from zero using active FIFO SLE rows.",
        "cases": [],
        "harness_passed": True,
        "corruption_detected": False,
    }
    try:
        for case in args.cases:
            report["cases"].append(run_case(frappe, edge_client, args, case))
    finally:
        frappe.destroy()
    report["harness_passed"] = all(
        case.get("harness_passed") for case in report["cases"]
    ) and len(report["cases"]) == len(args.cases)
    report["corruption_detected"] = any(
        case.get("corruption_detected") for case in report["cases"]
    )
    if args.json_out:
        Path(args.json_out).parent.mkdir(parents=True, exist_ok=True)
        Path(args.json_out).write_text(
            json.dumps(report, indent=2, default=json_default) + "\n", encoding="utf-8"
        )
    print(
        json.dumps(
            {
                "harness_passed": report["harness_passed"],
                "corruption_detected": report["corruption_detected"],
                "cases": [
                    {
                        "case": c.get("case"),
                        "edge_completed_before_release": c.get(
                            "edge_completed_before_release"
                        ),
                        "corruption_detected": c.get("corruption_detected"),
                        "errors": c.get("errors"),
                    }
                    for c in report["cases"]
                ],
            },
            indent=2,
        )
    )
    return 0 if report["harness_passed"] else 1


def _read_env_file(path: Path) -> dict[str, str]:
    if not path.is_file():
        return {}
    out = {}
    for line in path.read_text(encoding="utf-8").splitlines():
        if "=" in line and not line.lstrip().startswith("#"):
            key, value = line.split("=", 1)
            out[key.strip()] = value.strip().strip("'\"")
    return out


def _to_wsl_path(path: Path) -> str:
    raw = str(path)
    if raw.startswith("/mnt/"):
        return raw
    text = str(path.resolve()).replace("\\", "/")
    if re.match(r"^[A-Za-z]:/", text):
        return f"/mnt/{text[0].lower()}/{text[3:]}"
    return text


def sha256_file(path: Path) -> str:
    if not path.is_file():
        return ""
    import hashlib

    return hashlib.sha256(path.read_bytes()).hexdigest()


def launch_in_sidecar(args: argparse.Namespace) -> int:
    if PROJECT in FORBIDDEN_PROJECTS:
        raise SystemExit(f"refusing protected project {PROJECT}")
    env_entries = _read_env_file(
        Path("/srv/khitmee-s471-serial/docker/.env")
    ) or _read_env_file(ROOT / "perf-suite/docker/.env")
    admin_pwd = args.admin_password or env_entries.get("ADMIN_PASSWORD", "")
    if not admin_pwd:
        raise SystemExit("ADMIN_PASSWORD missing from private stack env")
    binary_sha = args.edge_binary_sha256 or sha256_file(
        Path("/srv/khitmee-s471-serial/bin/khitmee-edge")
    )
    inner_args = [
        "--inside-container",
        "--edge-url",
        args.edge_url,
        "--site",
        args.site,
        "--user",
        args.user,
        "--timeout",
        str(args.timeout),
        "--edge-wait-seconds",
        str(args.edge_wait_seconds),
        "--gate-timeout",
        str(args.gate_timeout),
        "--hold-timeout",
        str(args.hold_timeout),
        "--edge-binary-sha256",
        binary_sha,
        "--cases",
        *args.cases,
    ]
    repo_wsl = _to_wsl_path(ROOT)
    docker_cmd = [
        "docker",
        "run",
        "--rm",
        "-i",
        "--network",
        f"{PROJECT}_default",
        "--volumes-from",
        f"{PROJECT}-backend-1",
        "-v",
        f"{repo_wsl}/tools:/opt/khitmee-tools:ro",
    ]
    if args.json_out:
        out_path = Path(args.json_out).expanduser().resolve()
        out_path.parent.mkdir(parents=True, exist_ok=True)
        docker_cmd.extend(
            ["-v", f"{_to_wsl_path(out_path.parent)}:/opt/khitmee-out:rw"]
        )
        inner_args.extend(["--json-out", f"/opt/khitmee-out/{out_path.name}"])
    docker_cmd.extend(
        [
            "--memory",
            "1536m",
            "--memory-swap",
            "1536m",
            "-w",
            "/home/frappe/frappe-bench/sites",
            "-e",
            "PYTHONDONTWRITEBYTECODE=1",
            "-e",
            "PYTHONPATH=/home/frappe/frappe-bench/apps/khitmee_ops:/opt/khitmee-tools",
            "-e",
            f"KHITMEE_DIFF_ADMIN_PWD={admin_pwd}",
            "--entrypoint",
            "/home/frappe/frappe-bench/env/bin/python",
            env_entries.get("CUSTOM_IMAGE", "frappe/erpnext")
            + ":"
            + env_entries.get("CUSTOM_TAG", "v16.60.0"),
            "/opt/khitmee-tools/stock-serialization-471/stock_serialization_471.py",
            *inner_args,
        ]
    )
    proc = subprocess.run(docker_cmd, check=False)
    return int(proc.returncode)


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Deterministic stock serialization reproducer for issue #471"
    )
    parser.add_argument(
        "--inside-container", action="store_true", help=argparse.SUPPRESS
    )
    parser.add_argument("--worker", action="store_true", help=argparse.SUPPRESS)
    parser.add_argument("--worker-case", choices=("cancel", "submit"), default="submit")
    parser.add_argument(
        "--cases", nargs="+", choices=("cancel", "submit"), default=["cancel", "submit"]
    )
    parser.add_argument("--edge-url", default=DEFAULT_EDGE_URL)
    parser.add_argument("--site", default=DEFAULT_SITE)
    parser.add_argument("--user", default="Administrator")
    parser.add_argument(
        "--admin-password", default=os.environ.get("KHITMEE_DIFF_ADMIN_PWD", "")
    )
    parser.add_argument("--timeout", type=float, default=60.0)
    parser.add_argument("--edge-wait-seconds", type=float, default=15.0)
    parser.add_argument("--gate-timeout", type=float, default=60.0)
    parser.add_argument("--hold-timeout", type=float, default=30.0)
    parser.add_argument("--json-out", default="")
    parser.add_argument("--edge-binary-sha256", default="")
    parser.add_argument("--item-code", default="")
    parser.add_argument("--source-warehouse", default="")
    parser.add_argument("--target-warehouse", default="")
    parser.add_argument("--lock-warehouse", default="")
    parser.add_argument("--company", default="")
    parser.add_argument("--voucher-no", default="")
    parser.add_argument("--transfer-qty", type=float, default=100.0)
    parser.add_argument("--held-path", default="")
    parser.add_argument("--release-path", default="")
    parser.add_argument("--done-path", default="")
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    if args.inside_container:
        return inside_main(args)
    return launch_in_sidecar(args)


if __name__ == "__main__":
    sys.exit(main())
