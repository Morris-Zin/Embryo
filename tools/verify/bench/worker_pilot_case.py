import json
import os
import sys
import time
from decimal import Decimal
from pathlib import Path
from unittest.mock import patch

import frappe
from frappe.utils import now_datetime, nowdate
from khitmee_ops.api import vouchers


def main():
	site, step = sys.argv[1:]
	if not site.startswith("verify-pilot-") or os.environ.get("PILOT_SITE") != site:
		raise RuntimeError("requires a fresh private pilot")
	frappe.init(site, sites_path=str(Path.cwd()))
	if frappe.conf.db_name != "verify_e1" or frappe.conf.bench_id != site or frappe.conf.db_host != "db":
		raise RuntimeError("not the isolated pilot database")
	frappe.connect()
	frappe.set_user("Administrator")
	frappe.local.response_headers = {}
	wh = frappe.db.get_value("Warehouse", {"company": "Test Co", "warehouse_name": "SHOP-A"}, "name")
	client_id = "pilot-wake-loss" if step in {"lost", "pending", "recover"} else "pilot-normal"
	payload = dict(client_voucher_id=client_id, warehouse=wh, customer="Verify Customer",
		price_list="Verify Selling", override_rate=True,
		items=[dict(item_code="ITEM-A", qty=1, rate=10, uom="Nos") for _ in range(100)],
		displayed_terms=dict(rates=["10"] * 100, amounts=["10"] * 100, total="1000"))
	if step == "seed":
		assert frappe.db.count("Sales Invoice") == 0
		frappe.db.set_single_value("System Settings", "enable_scheduler", 1)
		frappe.db.sql("UPDATE `tabScheduled Job Type` SET last_execution=%s WHERE stopped=0", now_datetime())
		frappe.get_doc(dict(doctype="Stock Entry", company="Test Co", stock_entry_type="Material Receipt",
			purpose="Material Receipt", posting_date=nowdate(), items=[dict(item_code="ITEM-A",
				qty=300, basic_rate=4, set_basic_rate_manually=1, t_warehouse=wh)])).insert().submit()
		frappe.db.commit()
	elif step in {"lost", "normal"}:
		if step == "lost":
			with patch.object(frappe, "enqueue", side_effect=ConnectionError("pilot wake loss")) as wake:
				reply = vouchers.submit_sale(**payload)
			wake.assert_called_once()
		else:
			reply = vouchers.submit_sale(**payload)
		assert reply["status"] == "pending" and frappe.local.response["http_status_code"] == 202, reply
		frappe.db.commit()
	elif step == "pending":
		assert vouchers.get_sale_status(client_voucher_id=client_id)["status"] == "pending"
		assert frappe.db.count("Sales Invoice") == 1
	elif step in {"recover", "confirm"}:
		deadline = time.monotonic() + 180
		while True:
			reply = vouchers.get_sale_status(client_voucher_id=client_id)
			if reply["status"] not in {"pending", "posting"}:
				break
			if time.monotonic() > deadline:
				raise RuntimeError(f"{step}: still {reply['status']} after 180s")
			frappe.db.rollback()
			time.sleep(0.25)
		assert reply["status"] == "posted", reply.get("error")
		name = reply["voucher_no"]
		assert vouchers.submit_sale(**payload)["voucher_no"] == name
		frappe.db.commit()
		expected_invoices = 1 if step == "recover" else 2
		assert frappe.db.count("Sales Invoice") == 1 + expected_invoices
		invoice = frappe.get_doc("Sales Invoice", name)
		assert invoice.docstatus == 1 and len(invoice.items) == 100 and invoice.grand_total == 1000
		assert frappe.db.sql("""SELECT COUNT(*), SUM(actual_qty), SUM(stock_value_difference)
			FROM `tabStock Ledger Entry` WHERE voucher_type='Sales Invoice' AND voucher_no=%s
			AND is_cancelled=0""", (name,))[0] == (100, Decimal("-100"), Decimal("-400"))
		gl = frappe.db.sql("""SELECT SUM(debit), SUM(credit) FROM `tabGL Entry`
			WHERE voucher_type='Sales Invoice' AND voucher_no=%s AND is_cancelled=0""", (name,))[0]
		assert gl == (Decimal("1400"), Decimal("1400")), gl
		assert frappe.db.get_value("Bin", {"warehouse": wh, "item_code": "ITEM-A"}, "actual_qty") == 300 - 100 * expected_invoices
		print(json.dumps(dict(case=step, accepted_lines=100, status="posted", replay_same_invoice=True,
			sle_qty=-100, stock_value_change=-400, gl_debit=1400, gl_credit=1400)), flush=True)
	else:
		raise ValueError(step)
	frappe.destroy()


if __name__ == "__main__":
	main()
