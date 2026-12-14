#!/usr/bin/env python3
"""R2 adversarial live rechecks for Edge Stock Balance prefix snapshots."""

from __future__ import annotations

import argparse
import datetime as dt
import hashlib
import http.client
import json
import os
import subprocess
import sys
import threading
import time
import urllib.parse
from pathlib import Path
from typing import Any

TOOLS_DIR = Path(__file__).resolve().parent
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

import n1_sb_ignore_closing_bench as bench
import r1_snapshot_redteam as r1
import report_delivery_probe as delivery

SITE = r1.SITE
COMPANY = delivery.COMPANY
SHOP1 = delivery.SHOP1
CROSS_COMPANY = "R2 Cross Company"
CROSS_ABBR = "RCX"
CROSS_WAREHOUSE = "R2 Cross Store - RCX"
GP_ROUNDING_WAREHOUSE = "R2 Rounding Store C - KMD"
GP_ROUNDING_RATE = "21.87"
GP_SALE_RATE = "51.84"
GP_BOUNDARY_PCT = 57.812


def fetch_query_report(
	client: delivery.ProbeHttp,
	cookie: str,
	csrf: str,
	report_name: str,
	filters: dict[str, Any],
	request_id: str,
	*,
	site_host: str | None = None,
) -> dict[str, Any]:
	query = urllib.parse.urlencode(
		{
			"report_name": report_name,
			"filters": json.dumps(filters, separators=(",", ":")),
			"ignore_prepared_report": "1",
			"are_default_filters": "0",
		}
	)
	headers = {
		"Cookie": cookie,
		"X-Frappe-CSRF-Token": csrf,
		"Accept": "application/json",
		"Accept-Encoding": "identity",
	}
	if site_host:
		headers["Host"] = site_host
		headers["X-Frappe-Site-Name"] = site_host
	return client.request(
		"GET",
		f"/api/method/frappe.desk.query_report.run?{query}",
		headers=headers,
		request_id=request_id,
		keep_body=True,
	)


def compare_query_reports(
	oracle_url: str,
	edge_url: str,
	password: str,
	shapes: list[tuple[str, str, dict[str, Any]]],
	*,
	timeout: float = 240.0,
) -> list[dict[str, Any]]:
	oracle_client, oracle_cookie, oracle_csrf = bench.login_client(
		oracle_url, "Administrator", password, timeout, site_host=SITE
	)
	edge_client, edge_cookie, edge_csrf = bench.login_client(edge_url, "Administrator", password, timeout)
	results = []
	try:
		for label, report_name, filters in shapes:
			oracle_resp = fetch_query_report(
				oracle_client,
				oracle_cookie,
				oracle_csrf,
				report_name,
				filters,
				f"r2-oracle-{label}",
				site_host=SITE,
			)
			edge_resp = fetch_query_report(
				edge_client,
				edge_cookie,
				edge_csrf,
				report_name,
				filters,
				f"r2-edge-{label}",
			)
			o_masked = bench.mask_execution_time(oracle_resp["body"])
			e_masked = bench.mask_execution_time(edge_resp["body"])
			diff = bench.first_diff_offset(o_masked, e_masked)
			handler = edge_resp["headers"].get("x-khitmee-edge-handler", "")
			if not handler and edge_resp["headers"].get("x-khitmee-handled-by") == "khitmee-edge":
				handler = "rust"
			fallback_reason = edge_resp["headers"].get("x-khitmee-edge-fallback-reason", "") or None
			results.append(
				{
					"shape": label,
					"report_name": report_name,
					"oracle_status": oracle_resp["status"],
					"edge_status": edge_resp["status"],
					"handler": handler or ("fallback" if fallback_reason else "unknown"),
					"fallback_reason": fallback_reason,
					"byte_identical_masked": diff is None,
					"oracle_masked_sha256": hashlib.sha256(o_masked).hexdigest(),
					"edge_masked_sha256": hashlib.sha256(e_masked).hexdigest(),
					"first_diff": diff,
					"oracle_ms": round(oracle_resp["total_ms"], 3),
					"edge_ms": round(edge_resp["total_ms"], 3),
					"edge_gross_profit_pct": extract_gp_percentages(edge_resp["body"]),
					"passed": oracle_resp["status"] == 200 and edge_resp["status"] == 200 and diff is None,
				}
			)
	finally:
		oracle_client.close()
		edge_client.close()
	return results


def scope_prefix(company: str, descendants: list[str]) -> str:
	company_bytes = company.encode()
	company_prefix = hashlib.sha256(company_bytes).hexdigest()[:12]
	hasher = hashlib.sha256()
	hasher.update((len(company_bytes)).to_bytes(8, "little"))
	hasher.update(company_bytes)
	for warehouse in sorted(descendants):
		raw = warehouse.encode()
		hasher.update((len(raw)).to_bytes(8, "little"))
		hasher.update(raw)
	return f"{company_prefix}_{hasher.hexdigest()[:12]}"


def snapshot_file_for(dir_path: Path, company: str, descendants: list[str], day: str) -> Path:
	return dir_path / f"{scope_prefix(company, descendants)}_{day}.ksb"


def write_result(out_path: Path, payload: dict[str, Any]) -> None:
	out_path.parent.mkdir(parents=True, exist_ok=True)
	out_path.write_text(json.dumps(payload, indent=2, default=str) + "\n")


def stock_shapes_for(warehouse: str, *, company: str = COMPANY, from_date: str = delivery.DATE_1D, to_date: str = delivery.DATE_TO):
	return [
		(
			f"sb_{warehouse}_ignore_closing",
			"Stock Balance",
			{
				"company": company,
				"from_date": from_date,
				"to_date": to_date,
				"warehouse": warehouse,
				"ignore_closing_balance": 1,
			},
		)
	]


def time_edge_query(edge_url: str, password: str, report_name: str, filters: dict[str, Any]) -> dict[str, Any]:
	client, cookie, csrf = bench.login_client(edge_url, "Administrator", password, 240)
	try:
		resp = fetch_query_report(client, cookie, csrf, report_name, filters, "r2-prewarm-" + report_name.replace(" ", "-"))
		return {
			"status": resp["status"],
			"ms": round(resp["total_ms"], 3),
			"handler": resp["headers"].get("x-khitmee-edge-handler") or resp["headers"].get("x-khitmee-handled-by"),
			"fallback_reason": resp["headers"].get("x-khitmee-edge-fallback-reason") or None,
			"body_bytes": len(resp["body"]),
		}
	finally:
		client.close()


def gp_shapes() -> list[tuple[str, str, dict[str, Any]]]:
	out = []
	for group_by in ("Warehouse", "Monthly"):
		for returned in (0, 1):
			out.append(
				(
					f"gp_{group_by.lower()}_30d_ret{returned}_commercial",
					"Fast Gross Profit",
					{
						"company": COMPANY,
						"from_date": delivery.DATE_30D_FROM,
						"to_date": delivery.DATE_TO,
						"group_by": group_by,
						"warehouse": GP_ROUNDING_WAREHOUSE,
						"include_returned_invoices": returned,
					},
				)
			)
	return out


def extract_gp_percentages(body: bytes) -> list[float]:
	try:
		message = json.loads(body).get("message")
	except (ValueError, AttributeError):
		return []
	if not isinstance(message, dict):
		return []
	rows = message.get("result")
	if not isinstance(rows, list):
		return []
	columns = message.get("columns") if isinstance(message.get("columns"), list) else []
	pct_index = None
	for index, column in enumerate(columns):
		if isinstance(column, dict) and column.get("fieldname") == "gross_profit_%":
			pct_index = index
			break
		if isinstance(column, str) and column.split(":", 1)[0] == "gross_profit_%":
			pct_index = index
			break
	values = []
	for row in rows:
		value = None
		if isinstance(row, dict):
			value = row.get("gross_profit_%")
		elif pct_index is not None and isinstance(row, list) and len(row) > pct_index:
			value = row[pct_index]
		try:
			if value is not None:
				values.append(float(value))
		except (TypeError, ValueError):
			pass
	return values


def create_cross_scope(backend_container: str) -> dict[str, Any]:
	script = f"""
import json, frappe
frappe.init(site="{SITE}", sites_path="/home/frappe/frappe-bench/sites")
frappe.connect()
company = {json.dumps(CROSS_COMPANY)}
warehouse = {json.dumps(CROSS_WAREHOUSE)}
abbr = {json.dumps(CROSS_ABBR)}
created = []
if not frappe.db.exists("Company", company):
    max_rgt = int(frappe.db.sql("SELECT COALESCE(MAX(rgt), 0) FROM tabCompany")[0][0] or 0)
    frappe.db.sql(
        "INSERT INTO tabCompany (name, creation, modified, modified_by, owner, docstatus, idx, company_name, abbr, default_currency, country, is_group, lft, rgt, old_parent) "
        "VALUES (%s, NOW(6), NOW(6), 'Administrator', 'Administrator', 0, 0, %s, %s, 'USD', 'Cambodia', 0, %s, %s, '')",
        (company, company, abbr, max_rgt + 1, max_rgt + 2),
    )
    created.append("company")
if not frappe.db.exists("Warehouse", warehouse):
    max_rgt = int(frappe.db.sql("SELECT COALESCE(MAX(rgt), 0) FROM tabWarehouse")[0][0] or 0)
    frappe.db.sql(
        "INSERT INTO tabWarehouse (name, creation, modified, modified_by, owner, docstatus, idx, warehouse_name, company, is_group, parent_warehouse, lft, rgt, disabled) "
        "VALUES (%s, NOW(6), NOW(6), 'Administrator', 'Administrator', 0, 0, %s, %s, 0, '', %s, %s, 0)",
        (warehouse, warehouse.rsplit(' - ', 1)[0], company, max_rgt + 1, max_rgt + 2),
    )
    created.append("warehouse")
frappe.db.commit()
print("RESULT_JSON:" + json.dumps({{"created": created, "company": company, "warehouse": warehouse}}))
frappe.destroy()
"""
	out = r1.exec_frappe(backend_container, script)
	return json.loads(out.split("RESULT_JSON:", 1)[1].splitlines()[0])


def delete_cross_scope(backend_container: str) -> None:
	script = f"""
import frappe
frappe.init(site="{SITE}", sites_path="/home/frappe/frappe-bench/sites")
frappe.connect()
frappe.db.sql("DELETE FROM tabWarehouse WHERE name = %s", ({json.dumps(CROSS_WAREHOUSE)},))
frappe.db.sql("DELETE FROM tabCompany WHERE name = %s", ({json.dumps(CROSS_COMPANY)},))
frappe.db.commit()
frappe.destroy()
"""
	r1.exec_frappe(backend_container, script)


def attack_cross_company_scope(args: argparse.Namespace, password: str) -> dict[str, Any]:
	backend_container = f"{args.project}-backend-1"
	r1.ensure_shop1_snapshots(args.oracle_url, args.edge_url, password, args.snap_dir)
	shop1_files = sorted(args.snap_dir.glob("*a10353ed1806_*.ksb"))
	if not shop1_files:
		raise RuntimeError("missing Shop 1 source snapshots")
	matching_sources = [path for path in shop1_files if path.name.endswith("_2026-11-25.ksb")]
	source = matching_sources[0] if matching_sources else shop1_files[0]
	setup = create_cross_scope(backend_container)
	target = snapshot_file_for(args.snap_dir, CROSS_COMPANY, [CROSS_WAREHOUSE], "2026-11-25")
	backup = target.read_bytes() if target.exists() else None
	args.snap_dir.mkdir(parents=True, exist_ok=True)
	target.write_bytes(source.read_bytes())
	try:
		comparisons = compare_query_reports(
			args.oracle_url,
			args.edge_url,
			password,
			stock_shapes_for(CROSS_WAREHOUSE, company=CROSS_COMPANY),
		)
	finally:
		if backup is None:
			target.unlink(missing_ok=True)
		else:
			target.write_bytes(backup)
		delete_cross_scope(backend_container)
	exercised_rust = any(c["handler"] == "rust" for c in comparisons)
	return {
		"setup": setup,
		"source_snapshot": source.name,
		"target_snapshot": target.name,
		"comparisons": comparisons,
		"exercised_rust": exercised_rust,
		"inconclusive": not exercised_rust,
		"passed": exercised_rust and all(c["passed"] for c in comparisons),
	}


def seed_gp_rounding_invoice(backend_container: str) -> dict[str, Any]:
	script = f"""
import json, frappe
frappe.init(site="{SITE}", sites_path="/home/frappe/frappe-bench/sites")
frappe.connect()
frappe.set_user("Administrator")
warehouse = {json.dumps(GP_ROUNDING_WAREHOUSE)}
company = {json.dumps(COMPANY)}
if not frappe.db.exists("Warehouse", warehouse):
    wh = frappe.get_doc({{
        "doctype": "Warehouse",
        "warehouse_name": warehouse.rsplit(" - ", 1)[0],
        "company": company,
        "is_group": 0,
        "parent_warehouse": "All Warehouses - KMD",
    }})
    wh.insert(ignore_permissions=True)
receipt = frappe.get_doc({{
    "doctype": "Stock Entry",
    "stock_entry_type": "Material Receipt",
    "company": company,
    "posting_date": "2026-10-27",
    "posting_time": "08:00:00",
    "set_posting_time": 1,
    "items": [{{
        "item_code": "KM-00001",
        "t_warehouse": warehouse,
        "qty": 1,
        "basic_rate": {GP_ROUNDING_RATE},
        "expense_account": "Stock Adjustment - KMD",
    }}],
}})
receipt.insert(ignore_permissions=True)
receipt.submit()
invoice = frappe.get_doc({{
    "doctype": "Sales Invoice",
    "customer": "KM-CUST-0030",
    "posting_date": "2026-10-28",
    "posting_time": "09:00:00",
    "set_posting_time": 1,
    "company": company,
    "currency": "USD",
    "conversion_rate": 1,
    "selling_price_list": "Standard Selling",
    "price_list_currency": "USD",
    "plc_conversion_rate": 1,
    "debit_to": "Debtors - KMD",
    "cost_center": "Main - KMD",
    "is_pos": 0,
    "update_stock": 1,
    "set_warehouse": warehouse,
    "due_date": "2026-10-28",
    "naming_series": "ACC-SINV-.YYYY.-",
    "items": [{{
        "item_code": "KM-00001",
        "warehouse": warehouse,
        "qty": 1,
        "uom": "Nos",
        "rate": {GP_SALE_RATE},
        "income_account": "Sales - KMD",
        "expense_account": "Cost of Goods Sold - KMD",
        "cost_center": "Main - KMD",
    }}],
}})
invoice.insert(ignore_permissions=True)
invoice.submit()
frappe.db.commit()
from erpnext.stock.doctype.repost_item_valuation.repost_item_valuation import repost
for row in frappe.get_all("Repost Item Valuation", filters={{"docstatus": 1, "status": ["in", ["Queued", "In Progress"]]}}):
    repost(frappe.get_doc("Repost Item Valuation", row.name))
frappe.db.commit()
sle = frappe.db.sql(
    "SELECT valuation_rate, stock_value_difference, actual_qty FROM `tabStock Ledger Entry` WHERE voucher_no=%s AND item_code='KM-00001' ORDER BY creation DESC LIMIT 1",
    (invoice.name,),
)
item_row = frappe.db.sql(
    "SELECT base_net_amount, qty, rate, warehouse FROM `tabSales Invoice Item` WHERE parent=%s LIMIT 1",
    (invoice.name,),
)
print("RESULT_JSON:" + json.dumps({{
    "warehouse": warehouse,
    "receipt": receipt.name,
    "invoice": invoice.name,
    "sle": sle[0] if sle else None,
    "invoice_item": item_row[0] if item_row else None,
}}, default=str))
frappe.destroy()
"""
	out = r1.exec_frappe(backend_container, script)
	return json.loads(out.split("RESULT_JSON:", 1)[1].splitlines()[0])


def rebuild_rounding_window(backend_container: str, method: str, from_date: str, to_date: str) -> dict[str, Any]:
	script = f"""
import json, frappe
from datetime import date, timedelta
frappe.init(site="{SITE}", sites_path="/home/frappe/frappe-bench/sites")
frappe.connect()
frappe.set_user("Administrator")
doc = frappe.get_doc("System Settings")
doc.flags.ignore_mandatory = True
doc.rounding_method = {json.dumps(method)}
doc.save(ignore_permissions=True)
frappe.db.commit()
from khitmee_ops.profit_summary import rebuilder, store
start = date.fromisoformat({json.dumps(from_date)})
end = date.fromisoformat({json.dumps(to_date)})
keys = []
cur = start
while cur <= end:
    keys.append(({json.dumps(COMPANY)}, cur.isoformat()))
    cur += timedelta(days=1)
store.bump_dirty_days_ordered(keys)
frappe.db.commit()
rebuilt = 0
for _ in range(4):
    batch = rebuilder.process_dirty_slices(max_slices=max(700, len(keys) + 20), time_budget_seconds=900)
    rebuilt += int(batch or 0)
    if not batch:
        break
states = store.get_day_states({json.dumps(COMPANY)}, {json.dumps(from_date)}, {json.dumps(to_date)})
unclean = sum(
    1
    for state in states.values()
    if state.get("status") != "clean"
    or state.get("built_generation") != state.get("dirty_generation")
    or (state.get("rounding_method") or "") != {json.dumps(method)}
)
frappe.db.commit()
print("RESULT_JSON:" + json.dumps({{"rounding_method": {json.dumps(method)}, "rebuilt": rebuilt, "day_count": len(states), "unclean_or_mismatched": unclean}}))
frappe.destroy()
"""
	out = r1.exec_frappe(backend_container, script)
	return json.loads(out.split("RESULT_JSON:", 1)[1].splitlines()[0])


def attack_commercial_gp(args: argparse.Namespace, password: str) -> dict[str, Any]:
	backend_container = f"{args.project}-backend-1"
	seed = seed_gp_rounding_invoice(backend_container)
	setup = rebuild_rounding_window(backend_container, "Commercial Rounding", delivery.DATE_30D_FROM, delivery.DATE_TO)
	shapes = gp_shapes()
	prewarm = [time_edge_query(args.edge_url, password, report_name, filters) for _, report_name, filters in shapes]
	try:
		comparisons = compare_query_reports(args.oracle_url, args.edge_url, password, shapes)
	finally:
		restore = rebuild_rounding_window(backend_container, "Banker's Rounding (legacy)", delivery.DATE_30D_FROM, delivery.DATE_TO)
	rust_comparisons = sum(1 for c in comparisons if c["handler"] == "rust")
	rebuilt_clean = setup.get("unclean_or_mismatched") == 0
	pct_values = [value for row in comparisons for value in row.get("edge_gross_profit_pct", [])]
	boundary_exercised = any(abs(value - GP_BOUNDARY_PCT) < 0.000001 for value in pct_values)
	return {
		"seed": seed,
		"setup": setup,
		"prewarm": prewarm,
		"restore": restore,
		"comparisons": comparisons,
		"commercial_boundary_pct_values": pct_values,
		"commercial_boundary_exercised": boundary_exercised,
		"exercised_rust": rust_comparisons > 0,
		"inconclusive": rust_comparisons == 0 or not rebuilt_clean or not boundary_exercised,
		"passed": rust_comparisons > 0 and rebuilt_clean and boundary_exercised and all(c["passed"] for c in comparisons),
		"rust_comparisons": rust_comparisons,
	}


def edge_request_path(filters: dict[str, Any]) -> str:
	query = urllib.parse.urlencode(
		{
			"report_name": "Stock Balance",
			"filters": json.dumps(filters, separators=(",", ":")),
			"ignore_prepared_report": "1",
		}
	)
	return f"/api/method/frappe.desk.query_report.run?{query}"


def abort_inflight(args: argparse.Namespace, password: str) -> dict[str, Any]:
	for path in args.snap_dir.glob("*a10353ed1806_*.ksb"):
		path.unlink()
	edge_client, edge_cookie, edge_csrf = bench.login_client(args.edge_url, "Administrator", password, 240)
	filters = dict(bench.SHAPES["sb_30d_shop1_ignore_closing"])
	parsed = urllib.parse.urlsplit(args.edge_url)
	host = parsed.hostname or "127.0.0.1"
	port = parsed.port or 80
	path = edge_request_path(filters)
	headers = {
		"Cookie": edge_cookie,
		"X-Frappe-CSRF-Token": edge_csrf,
		"Accept": "application/json",
		"Accept-Encoding": "identity",
		"Connection": "close",
	}
	started_utc = dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S")
	results: list[dict[str, Any]] = []

	def worker(index: int, wave: int, stop: threading.Event) -> None:
		conn = http.client.HTTPConnection(host, port, timeout=30)
		started = time.monotonic()
		try:
			conn.request("GET", path + f"&_r2abort={index}", headers=headers)
			stop.wait(30)
			results.append({"index": index, "wave": wave, "sent": True, "held_seconds": round(time.monotonic() - started, 3)})
		except Exception as exc:
			results.append({"index": index, "wave": wave, "sent": False, "error": str(exc)})
		finally:
			conn.close()

	for wave in range(3):
		stop = threading.Event()
		threads = [threading.Thread(target=worker, args=(wave * 2 + lane, wave, stop)) for lane in range(2)]
		for thread in threads:
			thread.start()
		time.sleep(2.5)
		stop.set()
		for thread in threads:
			thread.join(timeout=10)
		time.sleep(0.5)
	time.sleep(1.0)
	followups = []
	try:
		for i in range(6):
			resp = bench.fetch_stock_balance(
				edge_client,
				edge_cookie,
				edge_csrf,
				filters,
				f"r2-p1-followup-{i}",
				keep_body=False,
			)
			followups.append(
				{
					"index": i,
					"status": resp["status"],
					"ms": round(resp["total_ms"], 3),
					"handler": resp["headers"].get("x-khitmee-edge-handler") or resp["headers"].get("x-khitmee-handled-by"),
				}
			)
	finally:
		edge_client.close()
	container = f"{args.project}-khitmee-edge-1"
	logs = subprocess.run(
		["docker", "logs", "--since", started_utc, container],
		text=True,
		capture_output=True,
		check=False,
	)
	log_text = logs.stdout + logs.stderr
	return {
		"abort_count": len(results),
		"abort_threads": results,
		"followup_statuses": followups,
		"followup_200": sum(1 for row in followups if row["status"] == 200),
		"mariadb_1568_count": log_text.count("1568") + log_text.count("Transaction characteristics can't be changed"),
		"passed": len(results) == 6 and all(row.get("sent") for row in results) and len(followups) == 6 and all(row["status"] == 200 for row in followups) and "1568" not in log_text and "Transaction characteristics can't be changed" not in log_text,
	}


def ensure_clean_days(backend_container: str, through_date: str) -> dict[str, Any]:
	script = f"""
import json, frappe
frappe.init(site="{SITE}", sites_path="/home/frappe/frappe-bench/sites")
frappe.connect()
from khitmee_ops.profit_summary import rebuilder, store
rebuilt = rebuilder.process_dirty_slices(max_slices=700, time_budget_seconds=900)
states = store.get_day_states({json.dumps(COMPANY)}, "2025-11-26", {json.dumps(through_date)})
unclean = sum(
    1
    for state in states.values()
    if state.get("status") != "clean" or state.get("built_generation") != state.get("dirty_generation")
)
frappe.db.commit()
print("RESULT_JSON:" + json.dumps({{"rebuilt": rebuilt, "day_count": len(states), "unclean": unclean}}))
frappe.destroy()
"""
	out = r1.exec_frappe(backend_container, script)
	return json.loads(out.split("RESULT_JSON:", 1)[1].splitlines()[0])


def insert_boundary_entry(backend_container: str, posting_date: str) -> str:
	script = f"""
import frappe
frappe.init(site="{SITE}", sites_path="/home/frappe/frappe-bench/sites")
frappe.connect()
doc = frappe.get_doc({{
    "doctype": "Stock Entry",
    "stock_entry_type": "Material Receipt",
    "company": {json.dumps(COMPANY)},
    "posting_date": {json.dumps(posting_date)},
    "posting_time": "03:00:00",
    "set_posting_time": 1,
    "items": [{{
        "item_code": "KM-00001",
        "t_warehouse": {json.dumps(SHOP1)},
        "qty": 1,
        "basic_rate": 10.0,
        "expense_account": "Stock Adjustment - KMD",
    }}],
}})
doc.insert(ignore_permissions=True)
doc.submit()
frappe.db.commit()
print("SE_NAME:" + doc.name)
frappe.destroy()
"""
	return r1.exec_frappe(backend_container, script).split("SE_NAME:", 1)[1].splitlines()[0].strip()


def advance_timezone_past(backend_container: str, today: str) -> dict[str, Any]:
	script = f"""
import json, frappe
frappe.init(site="{SITE}", sites_path="/home/frappe/frappe-bench/sites")
frappe.connect()
original = frappe.db.sql("SELECT value FROM tabSingles WHERE doctype='System Settings' AND field='time_zone' LIMIT 1")
original_value = original[0][0] if original else None
chosen = None
chosen_now = None
from datetime import datetime, timezone
from zoneinfo import ZoneInfo
utc_now = datetime.now(timezone.utc)
for tz in ("Pacific/Kiritimati", "Pacific/Auckland", "Asia/Tokyo"):
    local_now = utc_now.astimezone(ZoneInfo(tz))
    if local_now.date().isoformat() > {json.dumps(today)}:
        chosen = tz
        chosen_now = local_now.isoformat()
        break
if not chosen:
    raise RuntimeError("no MariaDB timezone expression can advance site_today")
frappe.db.sql(
    "INSERT INTO tabSingles (doctype, field, value) VALUES ('System Settings', 'time_zone', %s) ON DUPLICATE KEY UPDATE value=VALUES(value)",
    (chosen,),
)
frappe.db.commit()
print("RESULT_JSON:" + json.dumps({{"original_time_zone": original_value, "advanced_time_zone": chosen, "advanced_site_now": chosen_now}}))
frappe.destroy()
"""
	out = r1.exec_frappe(backend_container, script)
	return json.loads(out.split("RESULT_JSON:", 1)[1].splitlines()[0])


def restore_timezone(backend_container: str, original: str | None) -> None:
	if original is None:
		write_sql = "DELETE FROM tabSingles WHERE doctype='System Settings' AND field='time_zone'"
		params = "()"
	else:
		write_sql = "INSERT INTO tabSingles (doctype, field, value) VALUES ('System Settings', 'time_zone', %s) ON DUPLICATE KEY UPDATE value=VALUES(value)"
		params = f"({json.dumps(original)},)"
	script = f"""
import frappe
frappe.init(site="{SITE}", sites_path="/home/frappe/frappe-bench/sites")
frappe.connect()
frappe.db.sql({json.dumps(write_sql)}, {params})
frappe.db.commit()
frappe.destroy()
"""
	r1.exec_frappe(backend_container, script)


def current_backend_site_date(backend_container: str) -> dt.date:
	script = f"""
import frappe
from frappe.utils import nowdate
frappe.init(site="{SITE}", sites_path="/home/frappe/frappe-bench/sites")
frappe.connect()
print("SITE_DATE:" + nowdate())
frappe.destroy()
"""
	out = r1.exec_frappe(backend_container, script)
	return dt.date.fromisoformat(out.split("SITE_DATE:", 1)[1].splitlines()[0].strip())


def attack_boundary_d_plus_one(args: argparse.Namespace, password: str) -> dict[str, Any]:
	backend_container = f"{args.project}-backend-1"
	today = current_backend_site_date(backend_container)
	from_date = today.isoformat()
	snapshot_date = (today - dt.timedelta(days=1)).isoformat()
	clean = ensure_clean_days(backend_container, snapshot_date)
	filters = {
		"company": COMPANY,
		"from_date": from_date,
		"to_date": from_date,
		"warehouse": SHOP1,
		"ignore_closing_balance": 1,
	}
	shape = [("sb_boundary_d_plus_one", "Stock Balance", filters)]
	snapshot_file_for(args.snap_dir, COMPANY, [SHOP1], snapshot_date).unlink(missing_ok=True)
	before = compare_query_reports(args.oracle_url, args.edge_url, password, shape)
	advance = advance_timezone_past(backend_container, from_date)
	try:
		voucher = insert_boundary_entry(backend_container, from_date)
		after = compare_query_reports(args.oracle_url, args.edge_url, password, shape)
	finally:
		restore_timezone(backend_container, advance.get("original_time_zone"))
	exercised_rust = any(c["handler"] == "rust" for c in before + after)
	preclean_ok = clean.get("unclean") == 0
	snapshot_path = snapshot_file_for(args.snap_dir, COMPANY, [SHOP1], snapshot_date)
	snapshot_captured = snapshot_path.exists()
	return {
		"from_date": from_date,
		"snapshot_date": snapshot_date,
		"snapshot_file": snapshot_path.name,
		"snapshot_captured": snapshot_captured,
		"preclean": clean,
		"capture_comparison": before,
		"voucher": voucher,
		"timezone_advance": advance,
		"comparisons": after,
		"exercised_rust": exercised_rust,
		"inconclusive": not exercised_rust or not preclean_ok or not snapshot_captured,
		"passed": exercised_rust and preclean_ok and snapshot_captured and all(c["passed"] for c in before + after),
	}


def summarize_comparison_rows(cases: dict[str, Any]) -> dict[str, Any]:
	comparisons = []
	for case in cases.values():
		for row in case.get("comparisons", []):
			comparisons.append(row)
		for row in case.get("capture_comparison", []):
			comparisons.append(row)
	return {
		"total": len(comparisons),
		"byte_identical": sum(1 for row in comparisons if row.get("byte_identical_masked")),
		"rust_mismatches": [row["shape"] for row in comparisons if row.get("handler") == "rust" and not row.get("byte_identical_masked")],
		"handlers": sorted({row.get("handler", "unknown") for row in comparisons}),
	}


def main() -> int:
	parser = argparse.ArgumentParser(description=__doc__)
	parser.add_argument("--env-file", type=Path, required=True)
	parser.add_argument("--oracle-url", required=True)
	parser.add_argument("--edge-url", required=True)
	parser.add_argument("--project", required=True)
	parser.add_argument("--snap-dir", type=Path, required=True)
	parser.add_argument("--out", type=Path, required=True)
	parser.add_argument("--attacks", default="cross,gp,p1,boundary")
	args = parser.parse_args()
	env = delivery.parse_env_file(args.env_file)
	password = env["ADMIN_PASSWORD"]
	selected = {part.strip() for part in args.attacks.split(",") if part.strip()}
	payload: dict[str, Any] = {
		"schema": "r2-snapshot-live-attacks-v1",
		"started_at_utc": dt.datetime.now(dt.timezone.utc).isoformat(),
		"cases": {},
	}
	if args.out.exists():
		try:
			prior = json.loads(args.out.read_text())
			if isinstance(prior.get("cases"), dict):
				payload["cases"] = prior["cases"]
		except (ValueError, TypeError):
			pass
	write_result(args.out, payload)
	if "cross" in selected:
		payload["cases"]["cross_company_scope_confusion"] = attack_cross_company_scope(args, password)
		write_result(args.out, payload)
	if "gp" in selected:
		payload["cases"]["commercial_rounding_gross_profit"] = attack_commercial_gp(args, password)
		write_result(args.out, payload)
	if "p1" in selected:
		payload["cases"]["p1_abort_pool_poisoning"] = abort_inflight(args, password)
		write_result(args.out, payload)
	if "boundary" in selected:
		payload["cases"]["boundary_d_plus_one_backdated_after_time_advance"] = attack_boundary_d_plus_one(args, password)
		write_result(args.out, payload)
	payload["comparison_summary"] = summarize_comparison_rows(payload["cases"])
	payload["passed"] = all(case.get("passed") for case in payload["cases"].values())
	payload["finished_at_utc"] = dt.datetime.now(dt.timezone.utc).isoformat()
	write_result(args.out, payload)
	print(json.dumps({"passed": payload["passed"], "summary": payload["comparison_summary"], "cases": {k: v.get("passed") for k, v in payload["cases"].items()}}, indent=2))
	return 0 if payload["passed"] else 1


if __name__ == "__main__":
	sys.exit(main())
