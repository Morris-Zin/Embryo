import json
import os
import re
import secrets
import subprocess
import sys
import time
import urllib.error
from collections import Counter
from datetime import timedelta
from pathlib import Path
from unittest.mock import patch

import frappe
from erpnext.stock.stock_ledger import NegativeStockError
from frappe.utils import getdate, now_datetime, nowdate
from frappe.utils.password import update_password
from khitmee_ops.api import sale_posting, vouchers
from rust_oracle_diff import FrappeHttpClient


REPOST = "erpnext.stock.doctype.repost_item_valuation.repost_item_valuation.repost_entries"
RENAME = "erpnext.accounts.doctype.gl_entry.gl_entry.rename_gle_sle_docs"


def emit(case, **fields):
	print(json.dumps(dict(case=case, **fields)), flush=True)


def sale(key, item, wh, lines=1, qty=1):
	return dict(client_voucher_id=key, warehouse=wh, customer="Verify Customer",
		price_list="Verify Selling", override_rate=True,
		items=[dict(item_code=item, qty=qty, rate=10, uom="Nos") for _ in range(lines)],
		displayed_terms=dict(rates=["10"] * lines, amounts=[str(10 * qty)] * lines, total=str(10 * qty * lines)))


def receive(item, wh, qty, rate, days_ago=0):
	doc = frappe.get_doc(dict(doctype="Stock Entry", company="Test Co", stock_entry_type="Material Receipt",
		purpose="Material Receipt", set_posting_time=1, posting_date=getdate(nowdate())-timedelta(days=days_ago),
		posting_time="00:00:01", items=[dict(item_code=item, qty=qty, basic_rate=rate,
			set_basic_rate_manually=1, t_warehouse=wh)])).insert().submit()
	frappe.db.commit()
	return doc.name


def item_invoices(item):
	return frappe.db.sql_list("""SELECT DISTINCT si.name FROM `tabSales Invoice` si
		JOIN `tabSales Invoice Item` line ON line.parent=si.name
		WHERE si.docstatus=1 AND line.item_code=%s""", item)


def sale_effects(name):
	sle = frappe.db.sql("""SELECT COUNT(*),SUM(actual_qty),SUM(stock_value_difference)
		FROM `tabStock Ledger Entry` WHERE voucher_type='Sales Invoice' AND voucher_no=%s
		AND is_cancelled=0""", name)[0]
	gl = frappe.db.sql("""SELECT SUM(debit),SUM(credit) FROM `tabGL Entry`
		WHERE voucher_type='Sales Invoice' AND voucher_no=%s AND is_cancelled=0""", name)[0]
	return (*sle, *gl)


def bin_qty(item, wh):
	return frappe.db.get_value("Bin", dict(item_code=item, warehouse=wh), "actual_qty")


def unknown_commit(step, wh):
	payload = sale("pilot-unknown-commit", "ITEM-D", wh, lines=100)
	key = payload["client_voucher_id"]
	if step == "accept":
		receive("ITEM-D", wh, 100, 4)
		reply = vouchers.submit_sale(**payload)
		assert reply["status"] == "pending" and frappe.local.response["http_status_code"] == 202
		frappe.db.commit()
		return
	req = vouchers.get_sale_status(client_voucher_id=key)
	if step == "die":
		assert req["status"] == "pending"
		commit = frappe.db.commit

		def lose_ack():
			finalizing = frappe.db.get_value(sale_posting.DOCTYPE, req["request_id"], "status") == "posted"
			commit()
			if finalizing:
				os._exit(86)

		with patch.object(frappe.db, "commit", lose_ack):
			sale_posting.post_next_sale(req["request_id"])
		raise AssertionError("did not interrupt the final commit")
	assert req["status"] == "posted"
	name = req["voucher_no"]
	sale_posting.post_next_sale(req["request_id"])
	replay = vouchers.submit_sale(**payload)
	frappe.db.commit()
	assert replay["voucher_no"] == name and req["receipt"] == replay["receipt"]
	assert item_invoices("ITEM-D") == [name] and bin_qty("ITEM-D", wh) == 0
	assert sale_effects(name) == (100, -100, -400, 1400, 1400)
	assert replay["attempts"] == 1
	emit("worker_died_after_commit", wake_redelivered=True, matching_receipt=True, invoices=1, attempts=1)


def competing_sale(site, wh, which):
	other = "b" if which == "a" else "a"
	ready_dir = Path(site) / "private"
	create = vouchers._create_sales_invoice

	def meet(*args, **kwargs):
		assert frappe.db.transaction_writes > 0
		(ready_dir / f"writer-{which}").touch()
		end = time.monotonic() + 30
		while not (ready_dir / f"writer-{other}").exists():
			if time.monotonic() >= end:
				raise AssertionError("second transaction never reached the barrier")
			time.sleep(0.02)
		return create(*args, **kwargs)

	with patch.object(vouchers, "_create_sales_invoice", meet):
		try:
			result = vouchers.submit_sale(**sale("race-" + which, "ITEM-B", wh))
			frappe.db.commit()
			outcome = result["voucher_no"]
		except NegativeStockError:
			frappe.db.rollback()
			outcome = "out_of_stock"
	(ready_dir / f"result-{which}").write_text(outcome)


def check_race(site, wh):
	receive("ITEM-B", wh, 1, 4)
	procs = [subprocess.Popen([sys.executable, __file__, site, "race-" + k]) for k in "ab"]
	try:
		for proc in procs:
			assert proc.wait(timeout=90) == 0
	finally:
		for proc in procs:
			if proc.poll() is None:
				proc.kill()
				proc.wait()
	frappe.db.rollback()
	names = item_invoices("ITEM-B")
	assert len(names) == 1 and bin_qty("ITEM-B", wh) == 0
	results = [(Path(site) / "private" / f"result-{k}").read_text() for k in "ab"]
	assert sorted(results) == sorted([names[0], "out_of_stock"]), results
	assert sale_effects(names[0]) == (1, -1, -4, 14, 14)
	emit("two_transactions_last_unit", posted=1, out_of_stock=1, final_qty=0)


def make_due(method):
	name = frappe.db.get_value("Scheduled Job Type", dict(method=method, stopped=0), "name")
	assert name, method
	frappe.db.set_value("Scheduled Job Type", name, "last_execution", now_datetime()-timedelta(days=1))
	frappe.db.commit()


def await_value(probe, predicate, label):
	end = time.monotonic() + 150
	while True:
		frappe.db.rollback()
		value = probe()
		if predicate(value):
			return value
		if time.monotonic() >= end:
			raise AssertionError(f"{label} timed out: {value!r}")
		time.sleep(0.3)


def ledger_rows(name):
	filters = dict(voucher_type="Sales Invoice", voucher_no=name, is_cancelled=0)
	return {dt: frappe.get_all(dt, filters=filters, fields=["name", "to_rename", *fields])
		for dt, fields in (("GL Entry", ["account", "debit", "credit"]),
			("Stock Ledger Entry", ["item_code", "warehouse", "actual_qty", "stock_value_difference"]))}


def scheduled_books(wh):
	for method in (REPOST, RENAME):
		assert frappe.db.get_value("Scheduled Job Type", dict(method=method), "stopped") == 0
		frappe.db.set_value("Scheduled Job Type", dict(method=method), "stopped", 1)
	frappe.db.commit()
	receive("ITEM-C", wh, 10, 2, days_ago=1)
	name = vouchers.submit_sale(**sale("revalue-sale", "ITEM-C", wh, qty=2))["voucher_no"]
	frappe.db.commit()
	assert sale_effects(name) == (1, -2, -4, 24, 24)
	prior = set(frappe.get_all("Repost Item Valuation", pluck="name"))
	backdated = receive("ITEM-C", wh, 10, 6, days_ago=2)
	records = frappe.get_all("Repost Item Valuation", filters=dict(docstatus=1, status="Queued"),
		fields=["name", "based_on", "voucher_type", "voucher_no", "item_code", "warehouse", "posting_date"])
	backdate = getdate(nowdate()) - timedelta(days=2)
	queued = [r.name for r in records if r.name not in prior and r.posting_date == backdate and (
		(r.based_on, r.item_code, r.warehouse) == ("Item and Warehouse", "ITEM-C", wh)
		or (r.based_on, r.voucher_type, r.voucher_no) == ("Transaction", "Stock Entry", backdated))]
	assert queued, "backdated receipt did not create a queued repost"
	frappe.db.set_value("Scheduled Job Type", dict(method=REPOST), "stopped", 0)
	make_due(REPOST)
	for job in queued:
		def status(job=job):
			return frappe.db.get_value("Repost Item Valuation", job, "status")
		assert await_value(status, lambda s: s in {"Completed", "Failed", "Skipped"}, "valuation repost") == "Completed"
	actual = sale_effects(name)
	assert actual == (1, -2, -8, 28, 28), actual
	assert frappe.db.get_value("Bin", dict(item_code="ITEM-C", warehouse=wh),
		["actual_qty", "stock_value"]) == (18, 72)
	emit("scheduled_revaluation", cost_before=4, cost_after=8, gl_debit=28, gl_credit=28, bin_qty=18, bin_value=72)
	before = ledger_rows(name)
	assert all(any(row.to_rename for row in rows) for rows in before.values()), before
	frappe.db.set_value("Scheduled Job Type", dict(method=RENAME), "stopped", 0)
	make_due(RENAME)
	after = await_value(lambda: ledger_rows(name),
		lambda books: all(rows and not any(row.to_rename for row in rows) for rows in books.values()), "ledger naming")
	for dt, prefix in (("GL Entry", "ACC-GLE"), ("Stock Ledger Entry", "MAT-SLE")):
		temp = {row.name for row in before[dt] if row.to_rename}
		assert all(row.name not in temp and re.fullmatch(prefix + r"-\d{4}-\d+", row.name) for row in after[dt])
		def entries(rows):
			return Counter(tuple((k, v) for k, v in row.items() if k not in {"name", "to_rename"}) for row in rows)
		assert entries(before[dt]) == entries(after[dt])
	emit("scheduled_ledger_rename", gl=len(after["GL Entry"]), sle=len(after["Stock Ledger Entry"]), economics_unchanged=True)


def cashier_http(site, wh):
	base = "/api/method/khitmee_ops.api.vouchers."
	clients = []
	for name in ("owner", "other"):
		user = f"{name}@pilot.example"
		password = secrets.token_urlsafe(30)
		roles = ["Accounts User", "Sales User"] if name == "owner" else ["Accounts User"]
		frappe.get_doc(dict(doctype="User", email=user, first_name=name, enabled=1,
			user_type="System User", send_welcome_email=0,
			roles=[dict(role=role) for role in roles])).insert()
		update_password(user, password)
		frappe.db.commit()
		client = FrappeHttpClient("http://frontend:8080", site, timeout=30)
		def ping():
			try:
				return client.get_json("/api/method/ping")["status_code"]
			except (OSError, urllib.error.URLError):
				return 0
		await_value(ping, lambda status: status == 200, "private ingress")
		client.login(user, password)
		assert client.get_json("/api/method/frappe.auth.get_logged_user")["body"]["message"] == user
		if not client.csrf_token:
			status, _, html, _ = client.request("GET", "/desk", extra_headers={"Accept": "text/html"})
			match = re.search(rb'''(?:frappe\.csrf_token\s*=|["']csrf_token["']\s*:)\s*["']([^"']+)["']''', html)
			if status == 200 and match:
				client.csrf_token = match[1].decode()
		assert client.csrf_token, "cashier login has no CSRF token"
		clients.append(client)
	owner, other = clients
	payload = sale("pilot-http-sale", "ITEM-A", wh, lines=100)
	initial = bin_qty("ITEM-A", wh)
	count = frappe.db.count("Sales Invoice")
	frappe.db.rollback()
	bad = owner.post_json(base + "submit_sale", payload, extra_headers={"X-Frappe-CSRF-Token": "deliberately-not-the-token"})
	assert bad["status_code"] in (400, 403) and bad["body"].get("exc_type") == "CSRFTokenError", bad["status_code"]
	denied = other.post_json(base + "submit_sale", payload)
	assert denied["status_code"] == 403 and denied["body"].get("exc_type") == "PermissionError"
	response = owner.post_json(base + "submit_sale", payload)
	assert response["status_code"] == 202, (response["status_code"], response["body"].get("exc_type"))
	accepted = response["body"]["message"]
	assert accepted["status"] == "pending" and accepted["request_id"] and "receipt" not in accepted
	status_path = accepted["status_url"]
	assert status_path == base + "get_sale_status?client_voucher_id=pilot-http-sale"
	forbidden = other.get_json(status_path)
	assert forbidden["status_code"] == 404 and forbidden["body"]["message"]["error"]["code"] == "not_found"
	def posted():
		poll = owner.get_json(status_path)
		assert poll["status_code"] == 200, poll["status_code"]
		return poll["body"]["message"]
	result = await_value(posted, lambda row: row["status"] not in {"pending", "posting"}, "cashier confirmation")
	assert result["status"] == "posted", result.get("error")
	name = result["voucher_no"]
	assert result["request_id"] == accepted["request_id"] and result["receipt"]["voucher_no"] == name
	again = owner.post_json(base + "submit_sale", payload)
	assert again["status_code"] == 200 and again["body"]["message"]["receipt"] == result["receipt"]
	frappe.db.rollback()
	assert frappe.db.count("Sales Invoice") == count + 1 and sale_effects(name) == (100, -100, -400, 1400, 1400)
	assert bin_qty("ITEM-A", wh) == initial - 100
	emit("cashier_http", login="cookie", actor_roles=["Accounts User", "Sales User"], accepted=202, posted=200,
		other_cashier=404, insufficient_roles=403, bad_csrf=bad["status_code"], receipt_replayed=True, stock_delta=-100)


def main():
	site, step = sys.argv[1:]
	if not re.fullmatch(r"verify-pilot-[a-z0-9]{8}\.localhost", site) or os.environ.get("PILOT_SITE") != site:
		raise RuntimeError("not a private pilot")
	frappe.init(site, sites_path=str(Path.cwd()))
	if (frappe.conf.db_name, frappe.conf.db_host, frappe.conf.bench_id) != ("verify_e1", "db", site):
		raise RuntimeError("not the private pilot database")
	frappe.connect()
	try:
		frappe.set_user("Administrator")
		frappe.local.response_headers = {}
		wh = frappe.db.get_value("Warehouse", dict(company="Test Co", warehouse_name="SHOP-A"), "name")
		if step in {"accept", "die", "check"}:
			unknown_commit(step, wh)
		elif step in {"race-a", "race-b"}:
			competing_sale(site, wh, step[-1])
		elif step == "race":
			check_race(site, wh)
		elif step == "books":
			scheduled_books(wh)
		elif step == "cashier":
			cashier_http(site, wh)
		else:
			raise ValueError(step)
	finally:
		frappe.destroy()


if __name__ == "__main__":
	main()
