#!/usr/bin/env python3
"""Extract rollback-safe golden ERPNext Oracle vectors from isolated khitmee-perf.

Captures real inputs + exact unmodified ERPNext Oracle outputs into a compact
JSON fixture (`backend-rust/fixtures/oracle_vectors.json`) so Rust crates can
run sub-second offline behavioral parity unit tests (`cargo test`).

Safety guarantees:
- Runs only inside a bounded sidecar container targeting `khitmee-perf` (never
  `khitmee-erpnext` or `khitmee.localhost`).
- Wraps all write vectors in `CommitGuard` + `frappe.db.rollback()` and asserts
  0 persisted writes across core ledger tables on a fresh connection.
"""

from __future__ import annotations

import argparse
from datetime import date, datetime, timedelta
from decimal import Decimal
import json
import os
from pathlib import Path
import random
import shutil
import subprocess
import sys
import time
from typing import Any

PROJECT = "khitmee-perf"
FORBIDDEN_PROJECT = "khitmee-erpnext"
WSL_DOCKER_DISTRO = "KhitmeeERPNext"
SIDECAR_LABEL = "khitmee.perf.oracle-vectors=1"
BENCH_PYTHON = "/home/frappe/frappe-bench/env/bin/python"
BENCH_SITES = "/home/frappe/frappe-bench/sites"
SCHEMA_VERSION = "khitmee-oracle-vectors-v1"

PERSISTED_TABLES = (
    "tabSales Invoice",
    "tabStock Entry",
    "tabKhitmee Idempotency Log",
    "tabGL Entry",
    "tabStock Ledger Entry",
    "tabPayment Ledger Entry",
    "tabUser",
    "tabUser Permission",
)


def _scalar(value: Any) -> Any:
    if isinstance(value, Decimal):
        return str(value)
    if isinstance(value, (datetime, date)):
        return value.isoformat()
    if isinstance(value, timedelta):
        return str(value)
    if isinstance(value, (bytes, bytearray)):
        return value.decode("utf-8", errors="replace")
    if isinstance(value, dict):
        return {str(k): _scalar(v) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        return [_scalar(v) for v in value]
    return value


def _docker_prefix() -> list[str]:
    if shutil.which("docker"):
        return ["docker"]
    if shutil.which("wsl.exe") or shutil.which("wsl"):
        return ["wsl.exe", "-d", WSL_DOCKER_DISTRO, "--exec", "docker"]
    raise RuntimeError("docker is unavailable on PATH and wsl.exe was not found")


def _inspect_backend(backend: str, template: str, docker_prefix: list[str]) -> str:
    return subprocess.check_output(
        [*docker_prefix, "inspect", "-f", template, backend],
        text=True,
        stderr=subprocess.DEVNULL,
    ).strip()


# ---------------------------------------------------------------------------
# Sidecar inner execution (runs inside khitmee-perf sidecar with Frappe)
# ---------------------------------------------------------------------------


def _connect_frappe(site: str | None = None) -> tuple[Any, str]:
    import frappe

    if not site:
        configs = sorted(Path.cwd().glob("*/site_config.json"))
        if len(configs) != 1:
            raise RuntimeError(f"expected 1 site_config.json below {Path.cwd()}, found {len(configs)}")
        site = configs[0].parent.name
    lowered = site.lower()
    if lowered == "khitmee.localhost" or lowered.endswith(".khitmee.localhost"):
        raise RuntimeError(f"refusing live-stack site {site!r}")
    frappe.init(site=site, sites_path=str(Path.cwd()))
    frappe.connect()
    if getattr(frappe.conf, "db_host", None) != "db":
        frappe.destroy()
        raise RuntimeError("unexpected database host; must run inside isolated khitmee-perf")
    frappe.set_user("Administrator")
    return frappe, site


def _table_counts(frappe: Any) -> dict[str, int]:
    return {t: int(frappe.db.sql(f"SELECT COUNT(*) FROM `{t}`")[0][0]) for t in PERSISTED_TABLES}


def _resolve_warehouse(frappe: Any, logical_name: str) -> str:
    exact = frappe.db.get_value("Warehouse", {"name": logical_name}, "name")
    if exact:
        return str(exact)
    by_label = frappe.db.get_value("Warehouse", {"warehouse_name": logical_name}, "name")
    if by_label:
        return str(by_label)
    rows = frappe.db.sql(
        "SELECT name FROM `tabWarehouse` WHERE is_group = 0 AND disabled = 0 ORDER BY name LIMIT 1"
    )
    if not rows:
        raise RuntimeError(f"no leaf warehouse found for {logical_name}")
    return str(rows[0][0])


class _CommitGuard:
    def __init__(self, frappe: Any):
        self.frappe = frappe
        self.original = None

    def __enter__(self) -> _CommitGuard:
        self.original = self.frappe.db.commit

        def _blocked(*_a: Any, **_kw: Any) -> None:
            raise RuntimeError("commit blocked during rollback-only oracle vector extraction")

        self.frappe.db.commit = _blocked
        return self

    def __exit__(self, *_exc: Any) -> bool:
        self.frappe.db.commit = self.original
        return False


def _capture_master_snapshot(
    frappe: Any,
    item_codes: list[str],
    warehouses: list[str],
    price_list: str,
) -> dict[str, Any]:
    codes = sorted(set(item_codes))
    whs = sorted(set(warehouses))
    ph_codes = ", ".join(["%s"] * len(codes))
    ph_whs = ", ".join(["%s"] * len(whs))

    items = frappe.db.sql(
        f"""
        SELECT name, item_code, item_name, item_group, brand, stock_uom, is_stock_item,
               has_batch_no, has_serial_no, valuation_method, valuation_rate,
               standard_rate, allow_negative_stock, disabled
        FROM `tabItem`
        WHERE name IN ({ph_codes})
        ORDER BY name
        """,
        codes,
        as_dict=True,
    )
    uoms = frappe.db.sql(
        f"""
        SELECT parent AS item_code, uom, conversion_factor
        FROM `tabUOM Conversion Detail`
        WHERE parent IN ({ph_codes})
        ORDER BY parent, uom
        """,
        codes,
        as_dict=True,
    )
    prices = frappe.db.sql(
        f"""
        SELECT item_code, price_list, uom, currency, price_list_rate, valid_from, valid_upto, customer
        FROM `tabItem Price`
        WHERE item_code IN ({ph_codes}) AND price_list = %s AND selling = 1
        ORDER BY item_code, uom, name
        """,
        [*codes, price_list],
        as_dict=True,
    )
    bins = frappe.db.sql(
        f"""
        SELECT item_code, warehouse, actual_qty, projected_qty, reserved_qty,
               valuation_rate, stock_value, stock_uom
        FROM `tabBin`
        WHERE item_code IN ({ph_codes}) AND warehouse IN ({ph_whs})
        ORDER BY item_code, warehouse
        """,
        [*codes, *whs],
        as_dict=True,
    )
    prior_sles = []
    for code in codes:
        for wh in whs:
            row = frappe.db.sql(
                """
                SELECT name, item_code, warehouse, posting_date, posting_time, posting_datetime,
                       actual_qty, qty_after_transaction, incoming_rate, valuation_rate,
                       stock_value, stock_value_difference, stock_queue, voucher_type, voucher_no
                FROM `tabStock Ledger Entry`
                WHERE item_code = %s AND warehouse = %s AND is_cancelled = 0
                ORDER BY posting_datetime DESC, creation DESC
                LIMIT 1
                """,
                (code, wh),
                as_dict=True,
            )
            if row:
                prior_sles.append(row[0])
    return _scalar({
        "items": items,
        "uoms": uoms,
        "item_prices": prices,
        "bins_before": bins,
        "prior_sles": prior_sles,
    })


def _capture_voucher_outputs(frappe: Any, doctype: str, name: str, item_codes: list[str], warehouses: list[str], *, compact: bool = False) -> dict[str, Any]:
    doc = frappe.get_doc(doctype, name)
    if doctype == "Sales Invoice":
        header_fields = (
            "name", "company", "customer", "posting_date", "posting_time", "currency",
            "conversion_rate", "selling_price_list", "is_pos", "is_return", "update_stock",
            "set_warehouse", "total_qty", "total", "base_total", "net_total", "base_net_total",
            "total_taxes_and_charges", "discount_amount", "grand_total", "base_grand_total",
            "rounding_adjustment", "rounded_total", "base_rounded_total", "paid_amount",
            "base_paid_amount", "change_amount", "outstanding_amount", "debit_to",
            "disable_rounded_total",
        )
        item_fields = (
            "idx", "item_code", "item_name", "warehouse", "qty", "uom", "stock_uom",
            "conversion_factor", "stock_qty", "price_list_rate", "discount_percentage",
            "discount_amount", "rate", "amount", "base_rate", "base_amount", "net_rate",
            "net_amount", "base_net_rate", "base_net_amount", "incoming_rate",
            "income_account", "expense_account", "cost_center",
        )
    else:
        header_fields = (
            "name", "company", "stock_entry_type", "purpose", "posting_date", "posting_time",
            "from_warehouse", "to_warehouse", "total_outgoing_value", "total_incoming_value",
            "value_difference", "total_amount",
        )
        item_fields = (
            "idx", "item_code", "s_warehouse", "t_warehouse", "qty", "uom", "stock_uom",
            "conversion_factor", "transfer_qty", "basic_rate", "basic_amount",
            "valuation_rate", "amount", "expense_account", "cost_center",
        )

    header = {f: _scalar(doc.get(f)) for f in header_fields}
    items = [{f: _scalar(row.get(f)) for f in item_fields} for row in doc.items]
    payments = (
        [{f: _scalar(p.get(f)) for f in ("mode_of_payment", "amount", "base_amount", "account", "type")} for p in (doc.get("payments") or [])]
        if doctype == "Sales Invoice"
        else []
    )

    gl_rows = frappe.db.sql(
        """
        SELECT account, party_type, party, debit, credit, debit_in_account_currency,
               credit_in_account_currency, against, cost_center, voucher_type,
               voucher_subtype, against_voucher_type, against_voucher, is_cancelled
        FROM `tabGL Entry`
        WHERE voucher_type = %s AND voucher_no = %s
        ORDER BY account, party, debit, credit, name
        """,
        (doctype, name),
        as_dict=True,
    )
    sle_rows = frappe.db.sql(
        """
        SELECT item_code, warehouse, actual_qty, qty_after_transaction,
               incoming_rate, outgoing_rate, valuation_rate, stock_value,
               stock_value_difference, stock_queue, voucher_type, is_cancelled
        FROM `tabStock Ledger Entry`
        WHERE voucher_type = %s AND voucher_no = %s
        ORDER BY item_code, warehouse, creation, name
        """,
        (doctype, name),
        as_dict=True,
    )
    ple_rows = frappe.db.sql(
        """
        SELECT party_type, party, account, account_type, voucher_type, against_voucher_type,
               amount, amount_in_account_currency, delinked
        FROM `tabPayment Ledger Entry`
        WHERE voucher_type = %s AND voucher_no = %s
        ORDER BY account, party, amount, name
        """,
        (doctype, name),
        as_dict=True,
    )
    codes = sorted(set(item_codes))
    whs = sorted(set(warehouses))
    ph_codes = ", ".join(["%s"] * len(codes))
    ph_whs = ", ".join(["%s"] * len(whs))
    bins_after = frappe.db.sql(
        f"""
        SELECT item_code, warehouse, actual_qty, projected_qty, reserved_qty,
               valuation_rate, stock_value, stock_uom
        FROM `tabBin`
        WHERE item_code IN ({ph_codes}) AND warehouse IN ({ph_whs})
        ORDER BY item_code, warehouse
        """,
        [*codes, *whs],
        as_dict=True,
    )

    gl_debit = sum((Decimal(str(r["debit"] or 0)) for r in gl_rows), Decimal(0))
    gl_credit = sum((Decimal(str(r["credit"] or 0)) for r in gl_rows), Decimal(0))
    sle_qty = sum((Decimal(str(r["actual_qty"] or 0)) for r in sle_rows), Decimal(0))
    sle_val_diff = sum((Decimal(str(r["stock_value_difference"] or 0)) for r in sle_rows), Decimal(0))

    summary = {
        "item_count": len(items),
        "gl_count": len(gl_rows),
        "gl_debit_sum": str(gl_debit),
        "gl_credit_sum": str(gl_credit),
        "sle_count": len(sle_rows),
        "sle_actual_qty_sum": str(sle_qty),
        "sle_stock_value_diff_sum": str(sle_val_diff),
        "ple_count": len(ple_rows),
    }

    if compact:
        # Keep 200-line fixture compact: full header, summary, first/last 5 items & SLEs, full GL/PLE
        return _scalar({
            "doc": header,
            "summary": summary,
            "items_head": items[:5],
            "items_tail": items[-5:],
            "payments": payments,
            "gl_entries": gl_rows,
            "ple_entries": ple_rows,
            "sle_head": sle_rows[:5],
            "sle_tail": sle_rows[-5:],
            "bins_after_count": len(bins_after),
        })
    return _scalar({
        "doc": header,
        "summary": summary,
        "items": items,
        "payments": payments,
        "gl_entries": gl_rows,
        "ple_entries": ple_rows,
        "sle_entries": sle_rows,
        "bins_after": bins_after,
    })


def _choose_items(frappe: Any, seed: int, count: int, *, override: bool = False) -> list[dict[str, Any]]:
    rng = random.Random(seed)
    rows = frappe.db.sql(
        """
        SELECT i.name AS item_code, i.stock_uom
        FROM `tabItem` i
        JOIN `tabBin` b ON b.item_code = i.name AND b.actual_qty >= 20
        WHERE i.disabled = 0 AND i.has_variants = 0 AND i.is_stock_item = 1
        GROUP BY i.name, i.stock_uom
        ORDER BY i.name
        LIMIT 260
        """,
        as_dict=True,
    )
    chosen = rng.sample(rows, min(count, len(rows)))
    items: list[dict[str, Any]] = []
    for row in chosen:
        uom = row["stock_uom"] or "Nos"
        alt = frappe.db.get_value("UOM Conversion Detail", {"parent": row["item_code"]}, "uom")
        if alt and alt != uom and rng.randrange(3) == 0:
            uom = alt
        entry: dict[str, Any] = {"item_code": row["item_code"], "qty": rng.randint(1, 3), "uom": uom}
        if override:
            entry["rate"] = round(rng.uniform(1.01, 99.99), rng.choice((2, 3)))
        items.append(entry)
    return items


def run_inside_sidecar(args: argparse.Namespace) -> int:
    frappe = None
    try:
        frappe, site = _connect_frappe(args.site)
        import khitmee_ops.api.search as search_mod
        import khitmee_ops.api.vouchers as vouchers_mod
        from erpnext.accounts.report.gross_profit.gross_profit import execute as stock_gp_execute
        from khitmee_ops.khitmee_ops.report.fast_gross_profit.fast_gross_profit import execute as fast_gp_execute

        before_counts = _table_counts(frappe)
        shop1 = _resolve_warehouse(frappe, "Shop 1")
        shop2 = _resolve_warehouse(frappe, "Shop 2")
        dist1 = _resolve_warehouse(frappe, "Dist Hub 1")
        company = str(frappe.db.get_value("Warehouse", shop1, "company") or "Khit Me Distribution")
        customer = str(frappe.db.get_value("Customer", {"disabled": 0}, "name", order_by="name"))
        price_list = str(frappe.db.get_value("Price List", {"enabled": 1, "selling": 1}, "name", order_by="name"))
        payment_mode = (
            frappe.db.get_value("Mode of Payment", {"enabled": 1, "type": "Cash"}, "name")
            or frappe.db.get_value("Mode of Payment", {"enabled": 1}, "name")
        )
        company_doc = frappe.get_doc("Company", company)
        environment = _scalar({
            "site": site,
            "company": company,
            "default_currency": company_doc.default_currency,
            "default_receivable_account": company_doc.default_receivable_account,
            "default_income_account": company_doc.default_income_account,
            "default_expense_account": company_doc.default_expense_account,
            "default_inventory_account": company_doc.default_inventory_account,
            "round_off_account": company_doc.round_off_account,
            "cost_center": company_doc.cost_center,
            "enable_perpetual_inventory": int(company_doc.enable_perpetual_inventory or 0),
            "currency_precision": int(frappe.db.get_default("currency_precision") or 3),
            "float_precision": int(frappe.db.get_default("float_precision") or 2),
            "rounding_method": frappe.db.get_default("rounding_method") or "Banker's Rounding (legacy)",
            "valuation_method": frappe.db.get_single_value("Stock Settings", "valuation_method") or "FIFO",
            "allow_negative_stock": int(frappe.db.get_single_value("Stock Settings", "allow_negative_stock") or 0),
            "disable_rounded_total": int(frappe.db.get_single_value("Global Defaults", "disable_rounded_total") or 0),
            "warehouses": {"shop1": shop1, "shop2": shop2, "dist1": dist1},
            "customer": customer,
            "price_list": price_list,
            "payment_mode": payment_mode,
        })

        sale_vectors: list[dict[str, Any]] = []
        transfer_vectors: list[dict[str, Any]] = []
        with _CommitGuard(frappe):
            sale_specs = (
                ("sale_pos_10_lines", 10, False, payment_mode, False),
                ("sale_price_override_rounding", 4, True, payment_mode, False),
                ("sale_credit_2_lines", 2, False, None, False),
                ("sale_pos_50_lines", 50, False, payment_mode, True),
                ("sale_pos_200_lines", 200, False, payment_mode, True),
            )
            for idx, (label, lines, override, pmode, compact) in enumerate(sale_specs):
                items = _choose_items(frappe, args.seed + 10 + idx, lines, override=override)
                codes = [row["item_code"] for row in items]
                masters = _capture_master_snapshot(frappe, codes[:10] if compact else codes, [shop1], price_list)
                cid = f"vec-{label}-{args.seed}"
                try:
                    res = vouchers_mod.submit_sale(
                        cid,
                        shop1,
                        customer,
                        price_list,
                        json.dumps(items),
                        payment_mode=pmode,
                        printer_type="voucher",
                        override_rate=override,
                    )
                    voucher_no = res["voucher_no"] if isinstance(res, dict) else getattr(res, "name", None)
                    outputs = _capture_voucher_outputs(frappe, "Sales Invoice", voucher_no, codes, [shop1], compact=compact)
                    sale_vectors.append({
                        "case": label,
                        "compact": compact,
                        "request": {
                            "client_voucher_id": cid,
                            "warehouse": shop1,
                            "customer": customer,
                            "price_list": price_list,
                            "payment_mode": pmode,
                            "override_rate": override,
                            "items": items,
                        },
                        "api_response": _scalar(res),
                        "masters_before": masters,
                        "oracle_output": outputs,
                    })
                finally:
                    frappe.db.rollback()
                    cache = getattr(getattr(frappe, "local", None), "document_cache", None)
                    if hasattr(cache, "clear"):
                        cache.clear()

            # Direct transfer vector (10 lines)
            t_items = _choose_items(frappe, args.seed + 99, 10, override=False)
            t_codes = [row["item_code"] for row in t_items]
            t_masters = _capture_master_snapshot(frappe, t_codes, [dist1, shop2], price_list)
            tcid = f"vec-direct-transfer-{args.seed}"
            try:
                res = vouchers_mod.submit_transfer(
                    tcid,
                    dist1,
                    shop2,
                    "direct",
                    outgoing_stock_entry=None,
                    items=json.dumps(t_items),
                    printer_type="voucher",
                )
                voucher_no = res["voucher_no"] if isinstance(res, dict) else getattr(res, "name", None)
                t_outputs = _capture_voucher_outputs(frappe, "Stock Entry", voucher_no, t_codes, [dist1, shop2], compact=False)
                transfer_vectors.append({
                    "case": "direct_transfer_10_lines",
                    "request": {
                        "client_voucher_id": tcid,
                        "source": dist1,
                        "target": shop2,
                        "mode": "direct",
                        "items": t_items,
                    },
                    "api_response": _scalar(res),
                    "masters_before": t_masters,
                    "oracle_output": t_outputs,
                })
            finally:
                frappe.db.rollback()
                cache = getattr(getattr(frappe, "local", None), "document_cache", None)
                if hasattr(cache, "clear"):
                    cache.clear()

            # Search vectors (including Myanmar Unicode + special LIKE chars)
            search_terms = (
                "KM-00001",
                "%",
                "_",
                "definitely-no-such-item-xyz",
                "Angkor Best Beverage 00001",
                "Beverages",
                "Angkor Best",
                "8850000000010",
                "aNGKOR bEST bEVERAGE 00001",
                "\u1019\u101b\u103e\u102d\u101e\u1031\u102c\u1000\u102f\u1014\u103a\u1015\u1005\u1039\u1005\u100a\u103a\u1038",
            )
            search_vectors = []
            for term in search_terms:
                resp = search_mod.search_items(q=term, warehouse=shop1, price_list=price_list, limit=15)
                search_vectors.append({
                    "request": {"q": term, "warehouse": shop1, "price_list": price_list, "limit": 15},
                    "oracle_response": _scalar(resp),
                })

            # Gross Profit vectors (1d Warehouse, 30d Warehouse, 30d Monthly, 1d Invoice detail)
            gp_specs = (
                ("gp_1d_warehouse", {"company": company, "from_date": "2026-11-26", "to_date": "2026-11-26", "group_by": "Warehouse"}, True),
                ("gp_30d_warehouse", {"company": company, "from_date": "2026-10-27", "to_date": "2026-11-26", "group_by": "Warehouse"}, False),
                ("gp_30d_monthly", {"company": company, "from_date": "2026-10-27", "to_date": "2026-11-26", "group_by": "Monthly"}, False),
                (
                    "gp_1d_invoice_detail_50",
                    {
                        "company": company,
                        "from_date": "2026-11-26",
                        "to_date": "2026-11-26",
                        "warehouse": shop1,
                        "group_by": "Invoice",
                        "invoice_page": 1,
                    },
                    True,
                ),
            )
            gp_vectors = []
            for label, flt, run_stock in gp_specs:
                fast_res = fast_gp_execute(frappe._dict(dict(flt)))
                fast_cols, fast_rows = fast_res[0], fast_res[1]
                entry: dict[str, Any] = {
                    "case": label,
                    "filters": flt,
                    "fast_columns": _scalar(fast_cols),
                    "fast_rows": _scalar(fast_rows[:60]),
                    "fast_row_count": len(fast_rows),
                }
                if run_stock:
                    stock_flt = {k: v for k, v in flt.items() if k not in ("page_length", "invoice_page")}
                    stock_cols, stock_rows = stock_gp_execute(frappe._dict(stock_flt))
                    entry["stock_columns"] = _scalar(stock_cols)
                    entry["stock_rows"] = _scalar(stock_rows[:60])
                    entry["stock_row_count"] = len(stock_rows)
                gp_vectors.append(entry)

        frappe.db.rollback()
        frappe.destroy()
        frappe = None

        # Verify 0 persisted writes on a fresh connection
        fresh_frappe, _ = _connect_frappe(site)
        try:
            after_counts = _table_counts(fresh_frappe)
        finally:
            fresh_frappe.destroy()
        deltas = {k: after_counts[k] - before_counts[k] for k in PERSISTED_TABLES}
        if any(v != 0 for v in deltas.values()):
            raise RuntimeError(f"rollback-only extraction persisted writes: {deltas}")

        bundle = {
            "schema_version": SCHEMA_VERSION,
            "generated_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
            "seed": args.seed,
            "persisted_writes": 0,
            "environment": environment,
            "sale_vectors": sale_vectors,
            "transfer_vectors": transfer_vectors,
            "search_vectors": search_vectors,
            "gross_profit_vectors": gp_vectors,
        }
        print(json.dumps(bundle, indent=2, sort_keys=True))
        return 0
    finally:
        if frappe is not None:
            try:
                frappe.db.rollback()
            except Exception:
                pass
            frappe.destroy()


def host_exec(args: argparse.Namespace) -> int:
    docker_prefix = _docker_prefix()
    backend = f"{PROJECT}-backend-1"
    project = _inspect_backend(backend, '{{ index .Config.Labels "com.docker.compose.project" }}', docker_prefix)
    if project != PROJECT or project == FORBIDDEN_PROJECT:
        print(f"refusing vector extraction: {backend} project is {project!r}", file=sys.stderr)
        return 3

    image = _inspect_backend(backend, "{{.Config.Image}}", docker_prefix)
    networks_map = json.loads(
        _inspect_backend(backend, "{{json .NetworkSettings.Networks}}", docker_prefix) or "{}"
    )
    networks = list(networks_map.keys()) if isinstance(networks_map, dict) else []
    env = json.loads(_inspect_backend(backend, "{{json .Config.Env}}", docker_prefix) or "[]")
    network = f"{PROJECT}_default" if f"{PROJECT}_default" in networks else (networks[0] if networks else "")
    if not image or not network or not network.startswith(PROJECT):
        print(f"refusing sidecar: unexpected image {image!r} or network {network!r}", file=sys.stderr)
        return 3

    env_args: list[str] = []
    for entry in env:
        if entry.split("=", 1)[0] in ("HOSTNAME", "HOME"):
            continue
        env_args += ["-e", entry]

    inner_argv = ["--inside-sidecar", "--seed", str(args.seed)]
    if args.site:
        inner_argv += ["--site", args.site]
    cmd = [
        *docker_prefix,
        "run",
        "--rm",
        "-i",
        "--name",
        f"{PROJECT}-vectors-{int(time.time())}",
        "--label",
        SIDECAR_LABEL,
        "--network",
        network,
        "--volumes-from",
        backend,
        "--memory",
        args.sidecar_memory,
        "--memory-swap",
        args.sidecar_memory,
        *env_args,
        "-e",
        "PYTHONDONTWRITEBYTECODE=1",
        "-w",
        BENCH_SITES,
        "--entrypoint",
        BENCH_PYTHON,
        image,
        "-",
        *inner_argv,
    ]
    source = Path(__file__).read_bytes()
    proc = subprocess.run(cmd, input=source, stdout=subprocess.PIPE, stderr=None)
    if proc.returncode != 0:
        return proc.returncode

    out_path = Path(args.output)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_bytes(proc.stdout)
    data = json.loads(proc.stdout.decode("utf-8"))
    print(
        f"Wrote {out_path} ({out_path.stat().st_size / 1024:.1f} KiB): "
        f"{len(data['sale_vectors'])} sales, {len(data['transfer_vectors'])} transfers, "
        f"{len(data['search_vectors'])} searches, {len(data['gross_profit_vectors'])} GP reports, "
        f"persisted_writes={data['persisted_writes']}"
    )
    return 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="Extract rollback-safe ERPNext Oracle vectors for offline Rust tests")
    parser.add_argument("--output", default="backend-rust/fixtures/oracle_vectors.json")
    parser.add_argument("--seed", type=int, default=20261128)
    parser.add_argument("--site", default=None)
    parser.add_argument("--sidecar-memory", default="1536m")
    parser.add_argument("--inside-sidecar", action="store_true", help=argparse.SUPPRESS)
    return parser


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    if args.inside_sidecar:
        return run_inside_sidecar(args)
    return host_exec(args)


if __name__ == "__main__":
    raise SystemExit(main())
