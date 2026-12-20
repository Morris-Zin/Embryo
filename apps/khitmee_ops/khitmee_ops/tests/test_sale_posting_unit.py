import importlib.util
import json
import math
import random
import shutil
import subprocess
import tempfile
import unittest
from contextlib import ExitStack, nullcontext
from datetime import datetime, timedelta
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch

from khitmee_ops.tests import test_vouchers_unit  # Install the bench doubles first.

from khitmee_ops.api import invoice_series, sale_posting, vouchers


class TestSalePosting(unittest.TestCase):
	def test_sale_fingerprint_binds_order_and_only_authorized_rate_inputs(self):
		first = {"item_code": "SKU", "qty": 1, "rate": 10}
		second = dict(first, qty=2)
		def digest(rows, override=True):
			return vouchers.sale_fingerprint(customer="C", warehouse="W", price_list="PL",
				payment_mode="Cash", items=rows, override_rate=override)

		changed = [dict(first, rate=12), second]
		self.assertNotEqual(digest([first, second]), digest(changed))
		self.assertNotEqual(digest([first, second]), digest([second, first]))
		self.assertNotEqual(digest([first, second]), digest([first, second], False))
		self.assertEqual(digest([first, second], False), digest(changed, False))

	def test_sale_fingerprint_treats_equivalent_zero_rates_as_equal(self):
		def digest(rate):
			return vouchers.sale_fingerprint(customer="C", warehouse="W", price_list="PL",
				payment_mode="Cash", items=[{"item_code": "SKU", "qty": 1, "rate": rate}], override_rate=True)

		self.assertEqual(digest("-0.00"), digest(0))
		self.assertEqual(digest(-0.0), digest("0"))
		self.assertNotEqual(digest(0), digest(None))

	def test_validator_accepts_sum_of_erpnext_rounded_rows(self):
		items = [{"item_code": "SKU", "qty": 0.1, "uom": "Nos", "rate": 1.24} for _ in range(100)]
		lines = [
			SimpleNamespace(item_code="SKU", qty=0.1, uom="Nos", rate=1.24, amount=0.12)
			for _ in range(100)
		]
		doc = SimpleNamespace(currency="MMK", items=lines, rounded_total=0, grand_total=12.0, payments=[])
		payload = {
			"currency": "MMK",
			"items": items,
			"payment_mode": None,
			"displayed_terms": {
				"rates": ["1.24"] * 100,
				"amounts": ["0.12"] * 100,
				"total": "12.00",
			},
		}

		sale_posting._validate_terms(doc, payload)

		doc.items[0].amount = 0.13
		with self.assertRaises(sale_posting.PostingFailed) as failure:
			sale_posting._validate_terms(doc, payload)
		self.assertEqual(failure.exception.code, "terms_changed")

	def test_validator_accepts_erpnext_rounded_payable_total(self):
		items = [{"item_code": "SKU", "qty": 0.5, "uom": "Nos", "rate": 333} for _ in range(101)]
		lines = [
			SimpleNamespace(item_code="SKU", qty=0.5, uom="Nos", rate=333, amount=166.50)
			for _ in range(101)
		]
		doc = SimpleNamespace(currency="MMK", items=lines, rounded_total=16816.0, grand_total=16816.5, payments=[])
		payload = {
			"currency": "MMK",
			"items": items,
			"payment_mode": None,
			"displayed_terms": {
				"rates": ["333.00"] * 101,
				"amounts": ["166.50"] * 101,
				"total": "16816.00",
			},
		}

		sale_posting._validate_terms(doc, payload)

		payload["displayed_terms"] = dict(payload["displayed_terms"], total="16816.50")
		with self.assertRaises(sale_posting.PostingFailed) as failure:
			sale_posting._validate_terms(doc, payload)
		self.assertEqual(failure.exception.code, "terms_changed")

	def test_legacy_pending_retry_still_requires_original_payload(self):
		sale = {"items": [{"item_code": "SKU", "qty": 1, "rate": 10}], "override_rate": True}
		terms = {"rates": [10], "amounts": [10], "total": 10}
		row = SimpleNamespace(request_fingerprint="legacy",
			payload_fingerprint=sale_posting._payload_fingerprint(sale_posting._request_payload(sale, terms, None)))
		with (
			patch.object(sale_posting, "_verify_actor"),
			patch.object(sale_posting, "_status", return_value="pending"),
			patch.object(sale_posting, "_conflict", return_value="conflict"),
		):
			self.assertEqual(sale_posting.replay(row, "new", sale, terms, None, "legacy"), "pending")
			sale["items"][0]["rate"] = 12
			self.assertEqual(sale_posting.replay(row, "changed", sale, terms, None, "legacy"), "conflict")

	def test_historical_sync_replay_does_not_require_new_displayed_terms(self):
		binding = SimpleNamespace(
			request_fingerprint="same", reference_doctype="Sales Invoice", reference_name="old"
		)
		with (
			patch.object(sale_posting, "_verify_actor"),
			patch.object(vouchers, "_lookup_idempotency", return_value=binding),
			patch.object(vouchers, "_load_idempotent_document", return_value=object()),
			patch.object(vouchers, "_sale_response", return_value={"voucher_no": "old"}),
			patch.object(vouchers, "_prepare_sale_metadata") as prepare,
		):
			self.assertEqual(
				sale_posting.accept("key", "same", {"printer_type": "voucher"}, None, None),
				{"voucher_no": "old"},
			)
		prepare.assert_not_called()

	def test_historical_receipt_rejects_cancelled_invoice(self):
		doc = SimpleNamespace(doctype="Sales Invoice", name="SI-CANCELLED", docstatus=2)
		binding = SimpleNamespace(
			request_fingerprint="same", reference_doctype="Sales Invoice", reference_name=doc.name
		)
		with (
			patch.object(sale_posting, "_response") as set_status,
			patch.object(vouchers, "_load_idempotent_document", return_value=doc),
			patch.object(vouchers, "_sale_response") as receipt,
		):
			result = sale_posting._historical_receipt(binding, "same", {"printer_type": "voucher"})
		set_status.assert_called_once_with(409)
		self.assertEqual(result["error"]["code"], "cancelled")
		receipt.assert_not_called()

	def test_record_failure_persists_stock_lock_restart_retry_items(self):
		row = SimpleNamespace(
			name="REQ-1",
			status="posting",
			claim_token="tok-1",
			attempts=1,
			idempotency_key="k1",
			request_fingerprint="fp1",
			payload=json.dumps({"items": [{"item_code": "ITEM-1", "qty": 1}]}),
			audit="[]",
			cashier="cashier@example.com",
		)
		binding = SimpleNamespace(request_fingerprint="fp1", reference_name=None)
		updated = {}

		def capture_update(r, status_value, **fields):
			updated["status"] = status_value
			updated.update(fields)

		with (
			patch.object(sale_posting, "_locked", return_value=row),
			patch.object(sale_posting, "_binding", return_value=binding),
			patch.object(sale_posting, "_update", side_effect=capture_update),
			patch.object(sale_posting, "now_datetime", return_value=datetime(2026, 11, 29, 12, 0)),
			patch.object(sale_posting.frappe.db, "commit", create=True),
		):
			delay = sale_posting._record_failure("REQ-1", "tok-1", None, retry_items=frozenset({"ITEM-1"}))
		self.assertGreater(delay, 0)
		self.assertEqual(updated["status"], "pending")
		self.assertEqual(json.loads(updated["payload"])["stock_retry_items"], ["ITEM-1"])

	def test_post_installs_stock_retry_items_before_prepare_sale_metadata(self):
		from khitmee_ops.api import stock_locks

		observed = []

		def capture_prepare(*args, **kwargs):
			observed.append(stock_locks.stock_retry_items())
			return {}

		request = SimpleNamespace(name="REQ-1", cashier="cashier@example.com")
		payload = {
			"warehouse": "Shop 1 - KMD",
			"customer": "Cust",
			"price_list": "Standard Selling",
			"payment_mode": None,
			"items": [{"item_code": "ITEM-1", "qty": 1}],
			"stock_retry_items": ["ITEM-1"],
		}
		stock_locks.set_stock_retry_items(frozenset())
		with (
			patch.object(vouchers, "_prepare_sale_metadata", side_effect=capture_prepare),
			patch.object(sale_posting.frappe.db, "rollback", create=True),
			patch.object(vouchers, "clear_transaction_stock_locks"),
			patch.object(sale_posting.frappe, "set_user", create=True),
			patch.object(sale_posting, "_locked", return_value=None),
		):
			sale_posting._post(request, "tok-1", payload)
		self.assertEqual(observed, [frozenset({"ITEM-1"})])
		self.assertEqual(stock_locks.stock_retry_items(), frozenset())

	def test_sync_status_reports_a_cancelled_invoice_without_a_receipt(self):
		doc = SimpleNamespace(doctype="Sales Invoice", name="SI-CANCELLED", docstatus=2)
		binding = test_vouchers_unit.AttrDict(
			reference_doctype="Sales Invoice", reference_name=doc.name
		)
		local = SimpleNamespace(response_headers={}, site="site1")
		with (
			patch.object(sale_posting, "_verify_actor"),
			patch.object(sale_posting, "request_for_key", return_value=None),
			patch.object(sale_posting.frappe, "local", local, create=True),
			patch.object(vouchers, "_lookup_idempotency", return_value=binding),
			patch.object(vouchers, "_load_idempotent_document", return_value=doc),
			patch.object(vouchers, "_sale_response") as receipt,
		):
			result = sale_posting.status("CLIENT-CANCELLED")

		self.assertEqual(result["status"], "needs_review")
		self.assertEqual(result["error"]["code"], "cancelled")
		self.assertIn("cancelled", result["error"]["message"])
		self.assertNotIn("voucher_no", result)
		self.assertNotIn("receipt", result)
		receipt.assert_not_called()

	def test_posted_queue_status_reports_cancellation_instead_of_a_receipt(self):
		now = datetime(2026, 11, 29, 12, 0)
		doc = SimpleNamespace(doctype="Sales Invoice", name="SI-CANCELLED", docstatus=2)
		row = SimpleNamespace(
			cashier=vouchers.frappe.session.user,
			site="site1",
			client_voucher_id="CLIENT-CANCELLED",
			name="REQ-CANCELLED",
			status="posted",
			accepted_at=now,
			attempts=1,
			invoice=doc.name,
			error_code=None,
			payload=json.dumps({"printer_type": "a4"}),
		)
		local = SimpleNamespace(response_headers={}, site="site1")
		with (
			patch.object(sale_posting.frappe, "local", local, create=True),
			patch.object(sale_posting.frappe, "get_doc", return_value=doc),
			patch.object(sale_posting, "get_datetime", side_effect=lambda value: value),
			patch.object(sale_posting, "now_datetime", return_value=now),
			patch.object(vouchers, "_check_voucher_read_permission"),
			patch.object(vouchers, "_sale_response") as receipt,
		):
			result = sale_posting._status(row)

		self.assertEqual(result["status"], "needs_review")
		self.assertEqual(result["error"]["code"], "cancelled")
		self.assertNotIn("voucher_no", result)
		self.assertNotIn("receipt", result)
		receipt.assert_not_called()

	def test_historical_sale_binding_replays_only_matching_invoice_lines(self):
		first = {"item_code": "A", "qty": 0.005, "uom": "Kg", "rate": 10.1234}
		second = {"item_code": "B", "qty": 2, "uom": None, "rate": None}
		for route in ("sync", "sync after contention", "background"):
			background = route == "background"
			contended = route == "sync after contention"
			tail = [second] * 98 if background else []
			original = [first, second, *tail]
			invoice = SimpleNamespace(
				doctype="Sales Invoice", name="SI-ORIGINAL", currency="KWD",
				items=[SimpleNamespace(**dict(first, rate=10.123))]
				+ [SimpleNamespace(**dict(row, uom="Nos", rate=5)) for row in [second, *tail]],
			)
			parts = dict(customer="C", warehouse="W", price_list="PL", payment_mode=None, items=original)
			legacy = vouchers.request_fingerprint(**parts)
			current = vouchers.sale_fingerprint(**parts, override_rate=True)
			for digest, rows, matches in (
				(legacy, original, True),
				(legacy, [second, first, *tail], False),
				(legacy, [dict(first, rate=10.124), second, *tail], False),
				(current, original, True),
				(current, [second, first, *tail], False),
				(current, [dict(first, rate=10.123), second, *tail], False),
			):
				binding = test_vouchers_unit.AttrDict(
					request_fingerprint=digest, reference_doctype=invoice.doctype, reference_name=invoice.name,
				)
				with (
					self.subTest(route=route, legacy=digest == legacy, first_row=rows[0]),
					patch.object(sale_posting, "_verify_actor"),
					patch.object(sale_posting, "request_for_key", return_value=None),
					patch.object(sale_posting, "enabled", return_value=background),
					patch.object(sale_posting, "_response") as response,
					patch.object(vouchers, "_check_sale_permissions"),
					patch.object(vouchers, "_check_voucher_read_permission"),
					patch.object(vouchers, "_prepare_sale_metadata"),
					patch.object(vouchers, "stock_attempt_pending", return_value=True),
					patch.object(vouchers, "_acquire_idempotency_lock", return_value=None),
					patch.object(vouchers, "_lookup_idempotency", return_value=binding,
						side_effect=[None, binding] if contended else None),
					patch.object(vouchers, "_load_idempotent_document", return_value=invoice) as load,
					patch.object(vouchers, "_sales_invoice_rate_precision", return_value=3) as precision,
					patch.object(vouchers, "_sale_response", return_value={"voucher_no": invoice.name}) as receipt,
				):
					def submit():
						return vouchers.submit_sale("same", "W", "C", "PL", json.dumps(rows), override_rate=True)

					if matches:
						self.assertEqual(submit(), {"voucher_no": invoice.name})
						receipt.assert_called_once_with(invoice, "voucher")
						response.assert_not_called()
					elif background:
						self.assertEqual(submit()["error"]["code"], "idempotency_conflict")
						response.assert_called_once_with(409)
					else:
						with self.assertRaisesRegex(vouchers.frappe.ValidationError, "different request payload"):
							submit()
					if not matches:
						receipt.assert_not_called()
					if digest == legacy or matches:
						load.assert_called_once()
						self.assertEqual(load.call_args.kwargs.get("for_update", False), contended)
					else:
						load.assert_not_called()
					if digest == current:
						precision.assert_not_called()

	def test_conflicting_queue_replay_without_original_terms_is_rejected(self):
		row = SimpleNamespace(request_fingerprint="same", payload_fingerprint="original")
		sale = {"items": [{"item_code": "SKU"}], "override_rate": False}
		with (
			patch.object(sale_posting, "_verify_actor"),
			patch.object(sale_posting, "_conflict", return_value={"conflict": True}) as conflict,
		):
			self.assertEqual(sale_posting.replay(row, "same", sale, None, None), {"conflict": True})
		conflict.assert_called_once()

	def test_threshold_applies_to_validated_rows_including_duplicate_codes(self):
		line = {"item_code": "SKU", "qty": 1, "uom": "Nos"}
		with (
			patch.object(sale_posting, "enabled", return_value=True),
			patch.object(sale_posting, "request_for_key", return_value=None),
			patch.object(sale_posting, "accept", return_value={"status": "pending"}) as accept,
			patch.object(vouchers, "_check_sale_permissions"),
			patch.object(vouchers, "_validate_items", side_effect=lambda rows: rows),
			patch.object(vouchers, "_execute_with_deadlock_retry", return_value=(object(), True)),
			patch.object(vouchers, "_check_voucher_read_permission"),
			patch.object(vouchers, "_sale_response", return_value={"voucher_no": "sync"}),
		):
			self.assertEqual(
				vouchers.submit_sale("small", "W", "C", "PL", json.dumps([line] * 99)), {"voucher_no": "sync"}
			)
			accept.assert_not_called()
			self.assertEqual(
				vouchers.submit_sale("large", "W", "C", "PL", json.dumps([line] * 100)), {"status": "pending"}
			)
			self.assertEqual(len(accept.call_args.args[2]["items"]), 100)

	def test_queued_replay_remains_available_when_routing_is_off(self):
		row = SimpleNamespace(name="request")
		with (
			patch.object(sale_posting, "request_for_key", return_value=row),
			patch.object(sale_posting, "enabled", return_value=False),
			patch.object(sale_posting, "replay", return_value={"status": "posting"}) as replay,
			patch.object(vouchers, "_validate_items", return_value=[{"item_code": "SKU", "qty": 1}]),
			patch.object(vouchers, "_check_sale_permissions") as permission,
		):
			self.assertEqual(
				vouchers.submit_sale("same", "W", "C", "PL", '[{"item_code":"SKU","qty":1}]'),
				{"status": "posting"},
			)
			replay.assert_called_once()
			permission.assert_not_called()

	def test_sync_conflicts_replay_without_rolling_back_outer_writes_when_routing_is_off(self):
		doc = SimpleNamespace(doctype="Sales Invoice", name="SI-ORIGINAL")
		line = {"item_code": "SKU", "qty": 1, "uom": "Nos", "rate": None}
		binding = SimpleNamespace(reference_doctype="Sales Invoice", reference_name=doc.name)
		for acquire in (None, Mock()):
			with (
				self.subTest(redis_contention=acquire is None),
				patch.object(sale_posting, "enabled", return_value=False),
				patch.object(sale_posting, "request_for_key", return_value=None) as queued,
				patch.object(vouchers, "_check_sale_permissions"),
				patch.object(vouchers, "_check_voucher_read_permission"),
				patch.object(vouchers, "_validate_items", return_value=[line]),
				patch.object(vouchers, "_prepare_sale_metadata"),
				patch.object(vouchers, "_lookup_idempotency", side_effect=[None, binding]),
				patch.object(vouchers, "_acquire_idempotency_lock", return_value=acquire),
				patch.object(vouchers, "_reserve_idempotency_key", return_value=False),
				patch.object(vouchers, "_verify_replay", return_value=False),
				patch.object(vouchers, "_load_idempotent_document", return_value=doc) as load,
				patch.object(vouchers, "_create_sales_invoice") as create,
				patch.object(vouchers, "_sale_response", return_value={"voucher_no": doc.name}),
				patch.object(vouchers.frappe.db, "transaction_writes", 1, create=True),
				patch.object(vouchers.frappe.db, "rollback", create=True) as rollback,
			):
				self.assertEqual(
					vouchers.submit_sale("same", "W", "C", "PL", json.dumps([line])), {"voucher_no": doc.name}
				)
				load.assert_called_once_with(binding, for_update=True)
				queued.assert_called_once()
				create.assert_not_called()
				rollback.assert_not_called()

	def test_queue_wake_references_only_the_committed_request(self):
		with patch.object(sale_posting.frappe, "enqueue", create=True) as enqueue:
			sale_posting._wake("request")
		enqueue.assert_called_once_with(
			sale_posting.post_next_sale,
			queue="sale-posting",
			timeout=120,
			enqueue_after_commit=True,
			request_id="request",
		)

	def test_claim_expiry_and_retry_deadline(self):
		now = datetime(2026, 11, 29, 11, 0)
		with (
			patch.object(sale_posting, "now_datetime", return_value=now),
			patch.object(sale_posting, "get_datetime", side_effect=lambda x: x),
		):
			self.assertFalse(
				sale_posting._ready(SimpleNamespace(status="posting", claim_until=now + timedelta(seconds=1)))
			)
			self.assertTrue(sale_posting._ready(SimpleNamespace(status="posting", claim_until=now)))
			self.assertFalse(
				sale_posting._ready(
					SimpleNamespace(status="pending", next_attempt_at=now + timedelta(seconds=1))
				)
			)
			self.assertTrue(sale_posting._ready(SimpleNamespace(status="pending", next_attempt_at=None)))
			self.assertFalse(sale_posting._ready(SimpleNamespace(status="posted")))

	def test_stale_failure_cannot_change_a_posted_request(self):
		with (
			patch.object(sale_posting, "_locked", return_value=SimpleNamespace(status="posted")),
			patch.object(sale_posting, "_update") as update,
			patch.object(sale_posting.frappe.db, "rollback", create=True) as rollback,
		):
			self.assertEqual(sale_posting._record_failure("id", "expired", "validation_failed"), 0)
			rollback.assert_called_once()
			update.assert_not_called()

	def test_worker_checks_current_scope_and_terms_before_committing_a_queued_sale(self):
		payload = {
			"client_voucher_id": "sale-key", "warehouse": "W", "customer": "C", "price_list": "PL",
			"company": "Company", "currency": "MMK",
			"items": [{"item_code": "SKU", "qty": 1, "uom": "Nos"}], "payment_mode": None,
			"override_rate": False,
			"displayed_terms": {"rates": ["10"], "amounts": ["10"], "total": "10"},
		}
		request = SimpleNamespace(name="request", site="test", cashier="cashier", payload=json.dumps(payload))
		business_date = datetime(2026, 11, 29)
		row = SimpleNamespace(
			status="posting", claim_token="token", idempotency_key="key", cashier="cashier",
			business_date=business_date,
		)
		doc = test_vouchers_unit.FakeSalesInvoice(payable_total=10)
		meta = dict(company="Company", company_currency="MMK", customer_currency=None,
			price_list_currency="MMK", stock_pairs=())
		session = SimpleNamespace(user="worker")
		pending, committed, inserted = {}, {"series": 41}, []
		commit_batches = []
		actor_contexts = []
		transaction_ends = 0
		fault = None
		request_locked = False
		stock_locked = False

		def end_transaction():
			nonlocal transaction_ends, request_locked, stock_locked
			transaction_ends += 1
			pending.clear()
			request_locked = False
			stock_locked = False

		def commit():
			commit_batches.append(pending.copy())
			committed.update(pending)
			end_transaction()

		def set_user(user):
			actor_contexts.append((user, transaction_ends, request_locked, stock_locked))
			session.user = user

		def invoke_worker():
			start = len(actor_contexts)
			preflight = transaction_ends
			sale_posting.post_next_sale("request")
			# The worker reinstalls the cashier in the new transaction before locked reads.
			self.assertEqual(actor_contexts[start:], [
				("cashier", preflight, False, False),
				("cashier", preflight + 1, False, False),
				("worker", transaction_ends, False, False),
			], "cashier context must be reinstalled after preflight and released after posting")

		def lock_request(name):
			nonlocal request_locked
			self.assertEqual(name, request.name)
			request_locked = True
			return row

		def lock_stock(_pairs):
			nonlocal stock_locked
			self.assertTrue(request_locked)
			self.assertFalse(stock_locked)
			stock_locked = True
			return {"pairs": (), "bins": ()}

		def posting_date():
			self.assertTrue(stock_locked, "the business date must be resolved after stock locking")
			current_date = business_date + timedelta(days=1) if fault == "day_changed" else business_date
			return str(current_date.date())

		def user_enabled(doctype, user, field):
			self.assertTrue(stock_locked, "cashier status must be resolved after stock locking")
			self.assertEqual((doctype, user, field, session.user), ("User", "cashier", "enabled", "cashier"))
			return int(fault != "actor_disabled")

		def has_permission(doctype, *, ptype, throw):
			self.assertTrue(stock_locked, "posting permissions must be resolved after stock locking")
			self.assertEqual((doctype, throw, session.user), ("Sales Invoice", True, "cashier"))
			if fault == "submit_revoked" and ptype == "submit":
				raise vouchers.frappe.PermissionError("submit revoked after acceptance")
			return True

		def insert():
			self.assertTrue(stock_locked)
			self.assertEqual(session.user, "cashier")
			pending["series"] = committed["series"] + 1
			doc.name = inserted_name = f"ACC-SINV-2026-{pending['series']:05d}"
			pending["invoice"] = inserted_name
			inserted.append(inserted_name)
			doc.currency = "USD" if fault == "currency_changed" else "MMK"
			doc.items = [SimpleNamespace(
				item_code="SKU", qty=1, uom="Nos", rate=11 if fault == "rate_changed" else 10, amount=10,
			)]

		def update_request(_row, status, **fields):
			pending["request"] = {"status": status, **fields}

		record_failure = Mock(wraps=sale_posting._record_failure)
		reserve = Mock(wraps=invoice_series.counter_series_reservation)
		bind = Mock(side_effect=lambda key, doctype, name: pending.update(binding=name))
		update = Mock(side_effect=update_request)
		doubles = (
			patch.object(vouchers.frappe, "conf", {invoice_series.FLAG: True}, create=True),
			patch.object(vouchers.frappe, "local", SimpleNamespace(site="test"), create=True),
			patch.object(vouchers.frappe, "session", session),
			patch.object(vouchers.frappe, "set_user", side_effect=set_user, create=True),
			patch.object(vouchers.frappe, "logger", create=True),
			patch.object(vouchers.frappe, "has_permission", side_effect=has_permission),
			patch.object(vouchers.frappe.db, "db_type", "mariadb", create=True),
			patch.object(vouchers.frappe.db, "get_value", side_effect=user_enabled, create=True),
			patch.object(vouchers.frappe.db, "rollback", side_effect=end_transaction, create=True),
			patch.object(vouchers.frappe.db, "commit", side_effect=commit, create=True),
			# Each scenario begins with a separate, already-durable worker claim.
			patch.object(sale_posting, "_claim", return_value=(request, "token")),
			patch.object(sale_posting, "_locked", side_effect=lock_request),
			patch.object(sale_posting, "_ready", return_value=False),
			patch.object(sale_posting, "_binding", return_value=None),
			patch.object(sale_posting, "_unbound", return_value=True),
			patch.object(sale_posting, "_record_failure", record_failure),
			patch.object(sale_posting, "_update", update),
			patch.object(sale_posting, "dispatch_pending_sales"),
			patch.object(sale_posting, "get_datetime", side_effect=lambda value: value),
			patch.object(vouchers, "nowdate", side_effect=posting_date),
			patch.object(vouchers, "_validate_items"),
			patch.object(vouchers, "_validate_warehouse", return_value=SimpleNamespace(company="Company")),
			patch.object(vouchers, "_validate_sale_inputs"),
			patch.object(vouchers, "_prepare_sale_metadata", return_value=meta),
			patch.object(vouchers, "lock_stock_coordinates", side_effect=lock_stock),
			patch.object(vouchers, "cache_locked_item_links", return_value=nullcontext()),
			patch.object(vouchers, "voucher_transaction_read_cache", return_value=nullcontext()),
			patch.object(vouchers, "proven_empty_future_sle_fastpath", return_value=nullcontext()),
			patch.object(vouchers, "counter_series_reservation", reserve),
			patch.object(invoice_series, "install_series_dispatchers"),
			patch.object(vouchers.frappe, "get_doc", return_value=doc),
			patch.object(doc, "insert", side_effect=insert),
			patch.object(vouchers, "_bind_reservation", bind),
		)
		with ExitStack() as stack:
			for double in doubles:
				stack.enter_context(double)
			for fault, expected_error, should_insert in (
				("actor_disabled", "access_denied", False),
				("submit_revoked", "access_denied", False),
				("day_changed", "period_closed", False),
				("currency_changed", "terms_changed", True),
				("rate_changed", "terms_changed", True),
			):
				with self.subTest(fault=fault):
					previous_inserts = len(inserted)
					previous_commits = len(commit_batches)
					record_failure.reset_mock()
					invoke_worker()
					record_failure.assert_called_once_with("request", "token", expected_error)
					failure = {"status": "failed", "error_code": expected_error, "claim_token": None, "claim_until": None}
					self.assertEqual(commit_batches[previous_commits:], [{"request": failure}])
					self.assertEqual(len(inserted) - previous_inserts, int(should_insert))
					self.assertEqual(pending, {})
					self.assertEqual(committed, {"series": 41, "request": failure})
					self.assertEqual(session.user, "worker")
					bind.assert_not_called()

			fault = None
			record_failure.reset_mock()
			update.reset_mock()
			previous_commits = len(commit_batches)
			with self.subTest(fault="accepted"):
				invoke_worker()
				record_failure.assert_not_called()
				reserve.assert_not_called()
				invoice = "ACC-SINV-2026-00042"
				self.assertEqual(inserted, [invoice] * 3)
				posted = {"status": "posted", "invoice": invoice, "claim_token": None, "claim_until": None}
				sale = {"series": 42, "invoice": invoice, "binding": invoice, "request": posted}
				self.assertEqual(committed, sale)
				self.assertEqual(commit_batches[previous_commits:], [sale], "invoice and posted request must commit together")
				self.assertEqual(pending, {})
				self.assertEqual(session.user, "worker")
				bind.assert_called_once_with("key", "Sales Invoice", invoice)
				update.assert_called_once_with(row, "posted", invoice=invoice, claim_token=None, claim_until=None)

	def test_terms_fingerprint_preserves_row_order_and_normalizes_decimal_display(self):
		sale = {
			"items": [{"item_code": "A"}, {"item_code": "B"}],
			"override_rate": False,
			"printer_type": "voucher",
		}
		terms = {"rates": ["10.00", "20.0"], "amounts": [10, 20], "total": 30}
		original = sale_posting._request_payload(sale, terms, None)
		self.assertEqual(original["displayed_terms"]["rates"], ["10", "20"])
		changed = sale_posting._request_payload(dict(sale, items=list(reversed(sale["items"]))), terms, None)
		self.assertNotEqual(
			sale_posting._payload_fingerprint(original), sale_posting._payload_fingerprint(changed)
		)
		self.assertEqual(
			sale_posting._payload_fingerprint(original),
			sale_posting._payload_fingerprint(dict(original, printer_type="a4")),
		)

COUNTER_CORE_REGRESSION_JS = r""""use strict";

const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");

const sourcePath = process.argv[2];
const scenario = process.argv[3];
const source = fs.readFileSync(sourcePath, "utf8");
const storageKey = "khitmee.counter.sale.cashier@example.test";
const endpoint = "khitmee_ops.api.vouchers.submit_sale";
const voucherNo = "ACC-SINV-2026-00042";
const receipt = { voucher_no: voucherNo, receipt_payload: { voucher_no: voucherNo } };
const original = { client_voucher_id: "original-sale-id", items: [{ item_code: "A", qty: 1 }] };
const fixedMs = Date.parse("2026-11-29T09:00:00.000Z");

async function flush(turns = 8) {
	for (let index = 0; index < turns; index += 1) await new Promise(setImmediate);
}

class FakeEvent {
	constructor(type, options = {}) {
		this.type = type;
		this.cancelable = Boolean(options.cancelable);
		this.defaultPrevented = false;
		this.target = null;
	}
	preventDefault() {
		if (this.cancelable) this.defaultPrevented = true;
	}
}

class FakeElement {
	constructor(document, tagName) {
		this.ownerDocument = document;
		this.tagName = tagName.toUpperCase();
		this.parentNode = null;
		this.children = [];
		this.childNodes = this.children;
		this.attributes = {};
		this.dataset = {};
		this.listeners = {};
		this.selectorNodes = {};
		this.disabled = false;
		this.hidden = false;
		this.required = false;
		this.value = "";
		this.textContent = "";
		this.id = "";
	}
	appendChild(node) {
		if (node.parentNode) node.remove();
		node.parentNode = this;
		this.children.push(node);
		return node;
	}
	insertBefore(node, reference) {
		if (node.parentNode) node.remove();
		node.parentNode = this;
		const index = this.children.indexOf(reference);
		if (index < 0) this.children.push(node);
		else this.children.splice(index, 0, node);
		return node;
	}
	remove() {
		if (!this.parentNode) return;
		const siblings = this.parentNode.children;
		const index = siblings.indexOf(this);
		if (index >= 0) siblings.splice(index, 1);
		this.parentNode = null;
	}
	replaceChildren(...nodes) {
		for (const child of this.children) child.parentNode = null;
		this.children.length = 0;
		for (const node of nodes) this.appendChild(node);
	}
	get firstChild() {
		return this.children[0] || null;
	}
	get lastElementChild() {
		return this.children[this.children.length - 1] || null;
	}
	setAttribute(name, value) {
		this.attributes[name] = String(value);
	}
	getAttribute(name) {
		return Object.prototype.hasOwnProperty.call(this.attributes, name) ? this.attributes[name] : null;
	}
	hasAttribute(name) {
		return Object.prototype.hasOwnProperty.call(this.attributes, name);
	}
	removeAttribute(name) {
		delete this.attributes[name];
	}
	addEventListener(type, listener) {
		(this.listeners[type] ||= []).push(listener);
	}
	dispatchEvent(event) {
		event.target ||= this;
		for (const listener of this.listeners[event.type] || []) listener.call(this, event);
		return !event.defaultPrevented;
	}
	get options() {
		return this.children;
	}
	get selectedOptions() {
		return this.children.filter(child => child.value === this.value);
	}
	toggleAttribute(name, force) {
		const next = force === undefined ? !this.hasAttribute(name) : Boolean(force);
		if (next) this.setAttribute(name, "");
		else this.removeAttribute(name);
		if (name === "disabled") this.disabled = next;
		if (name === "hidden") this.hidden = next;
		return next;
	}
	matches(selector) {
		if (selector === 'input[data-action="qty"]') {
			return this.tagName === "INPUT" && this.dataset.action === "qty";
		}
		return false;
	}
	closest(selector) {
		let node = this;
		while (node) {
			if (node.tagName === selector.toUpperCase()) return node;
			node = node.parentNode;
		}
		return null;
	}
	reportValidity() {
		return true;
	}
	querySelector(selector) {
		return this.selectorNodes[selector] || null;
	}
	querySelectorAll(selector) {
		if (this.id === "counter-form" && selector === "input, select, button") {
			const controls = ["warehouse", "customer", "payment-mode", "item-search", "clear-lines", "submit-print"]
				.map(id => this.ownerDocument.getElementById(id))
				.filter(Boolean);
			controls.push(...this.ownerDocument.radios);
			const linesBody = this.ownerDocument.getElementById("lines-body");
			for (const row of linesBody ? linesBody.children : []) {
				for (const key of ["dec", "input", "inc", "remove"]) {
					if (row.selectorNodes[key]) controls.push(row.selectorNodes[key]);
				}
			}
			return controls;
		}
		return [];
	}
	focus() {}
	select() {}
	set innerHTML(html) {
		this.replaceChildren();
		this.selectorNodes = {};
		if (!html || !html.includes("line-item")) return;
		const make = (tag, action) => {
			const node = new FakeElement(this.ownerDocument, tag);
			node.parentNode = this;
			if (action) node.dataset.action = action;
			return node;
		};
		this.selectorNodes = {
			strong: make("strong"),
			".line-item span": make("span"),
			dec: make("button", "dec"),
			input: make("input", "qty"),
			inc: make("button", "inc"),
			remove: make("button", "remove"),
			".line-uom": make("td"),
			".line-rate": make("td"),
			".line-amount": make("td"),
		};
	}
	get innerHTML() {
		return "";
	}
}

class FakeDocument {
	constructor({ salesControls = false } = {}) {
		this.elements = new Map();
		this.listeners = {};
		this.activeElement = null;
		this.radios = [];
		const ids = [
			["counter-form", "form"], ["warehouse", "select"], ["item-search", "input"],
			["clear-lines", "button"], ["search-results", "div"], ["lines-body", "tbody"],
			["subtotal", "span"], ["total-qty", "span"], ["status", "span"], ["submit-print", "button"],
		];
		if (salesControls) {
			ids.push(
				["customer", "select"], ["customer-reset-hint", "small"],
				["payment-mode", "select"], ["price-list", "output"], ["line-count", "strong"]
			);
			for (const [value, checked] of [["voucher", true], ["a4", false]]) {
				const radio = this.createElement("input");
				radio.name = "printer_type";
				radio.value = value;
				radio.checked = checked;
				this.radios.push(radio);
			}
		}
		for (const [id, tag] of ids) {
			const element = this.createElement(tag);
			element.id = id;
			this.elements.set(id, element);
		}
	}
	createElement(tag) {
		return new FakeElement(this, tag);
	}
	createDocumentFragment() {
		return new FakeElement(this, "#fragment");
	}
	getElementById(id) {
		return this.elements.get(id) || null;
	}
	querySelector(selector) {
		if (selector === 'input[name="printer_type"]:checked') {
			return this.radios.find(radio => radio.checked) || null;
		}
		return null;
	}
	querySelectorAll(selector) {
		if (selector === 'input[name="printer_type"]') return this.radios;
		return [];
	}
	addEventListener(type, listener) {
		(this.listeners[type] ||= []).push(listener);
	}
}

function response(status, message, retryAfter, extra = {}) {
	return {
		status,
		ok: status >= 200 && status < 300,
		json: async () => ({ message, ...extra }),
		headers: { get: name => name.toLowerCase() === "retry-after" ? retryAfter || null : null },
		statusText: "HTTP " + status,
	};
}

function posted(id = original.client_voucher_id) {
	return response(200, { status: "posted", client_voucher_id: id, voucher_no: voucherNo, receipt });
}

function createCounter({
	stored = null,
	background = true,
	showRates = true,
	salesControls = false,
	context = {},
	idPrefix = "generated-",
	manualTimers = false,
	searchItem,
	lookup,
	submit,
	print,
}) {
	const document = new FakeDocument({ salesControls });
	const storageMap = new Map(stored ? [[storageKey, JSON.stringify(stored)]] : []);
	const sessionStorage = {
		getItem: key => storageMap.get(key) ?? null,
		setItem: (key, value) => storageMap.set(key, String(value)),
		removeItem: key => storageMap.delete(key),
	};
	const fetches = [];
	const delays = [];
	let idCount = 0;
	const fetch = async (relative, options) => {
		const url = new URL(relative, "https://cashier.example.test");
		if (url.pathname.endsWith(".get_counter_context")) {
			return response(200, {
				cashier_user: "cashier@example.test", background_sales_enabled: background,
				warehouses: [], customers: [], modes_of_payment: [], print_token: null, print_endpoint: null,
				...context,
			});
		}
		if (url.pathname.endsWith(".search_items")) {
			const code = url.searchParams.get("q");
			const item = searchItem ? searchItem(code) : { item_code: code, item_name: code, stock_uom: "Nos", rate: 10 };
			return response(200, { items: [item] });
		}
		const payload = options.body ? JSON.parse(options.body) : null;
		const id = payload?.client_voucher_id ?? url.searchParams.get("client_voucher_id");
		fetches.push({ method: options.method, id });
		if (options.method === "GET") return lookup(id, storageMap.get(storageKey));
		return submit(payload, storageMap.get(storageKey));
	};
	const window = {
		crypto: { randomUUID: () => idPrefix + (++idCount) },
		clearTimeout() {},
		setTimeout(fn, delay) {
			delays.push(delay);
			if (!manualTimers) queueMicrotask(fn);
		},
		KhitmeePrintBridge: { printReceipt: print || (async () => ({ transport: "companion" })) },
	};
	class Clock extends Date { static now() { return fixedMs; } }
	vm.runInNewContext(source, { window, document, sessionStorage, fetch, URLSearchParams, Date: Clock }, { filename: sourcePath });
	const counterConfig = salesControls
		? {
			mode: "sales", showRates, submitEndpoint: endpoint,
			searchWarehouse: els => els.warehouse.value,
			validate: els => {
				if (!els.warehouse.value) throw new Error("Choose a shop warehouse.");
				if (!els.customer.value) throw new Error("Choose a customer.");
				if (!els.priceList.value) throw new Error("Price list is not configured.");
				return {
					warehouse: els.warehouse.value,
					customer: els.customer.value,
					price_list: els.priceList.value,
					payment_mode: els.paymentMode.value || null,
				};
			},
		}
		: {
			mode: "sales", showRates, submitEndpoint: endpoint,
			searchWarehouse: () => "WH", validate: () => ({ warehouse: "WH", customer: "CUST", price_list: "PL" }),
		};
	window.KhitmeeCounterCore.createCounter(counterConfig);
	return {
		fetches,
		delays,
		get idCount() { return idCount; },
		get stored() { return storageMap.has(storageKey) ? JSON.parse(storageMap.get(storageKey)) : null; },
		get status() { return document.getElementById("status").textContent; },
		get rowCount() { return document.getElementById("lines-body").children.length; },
		get lineCountText() { return document.getElementById("line-count")?.textContent; },
		get subtotalText() { return document.getElementById("subtotal").textContent; },
		get clearDisabled() { return document.getElementById("clear-lines").disabled; },
		get searchDisabled() { return document.getElementById("item-search").disabled; },
		get warehouseDisabled() { return document.getElementById("warehouse").disabled; },
		get customerDisabled() { return document.getElementById("customer")?.disabled; },
		get paymentModeDisabled() { return document.getElementById("payment-mode")?.disabled; },
		get submitDisabled() { return document.getElementById("submit-print").disabled; },
		get warehouseValue() { return document.getElementById("warehouse").value; },
		get customerValue() { return document.getElementById("customer")?.value; },
		get customerLabel() { return document.getElementById("customer")?.selectedOptions?.[0]?.textContent || ""; },
		get customerCurrency() { return document.getElementById("customer")?.selectedOptions?.[0]?.dataset?.defaultCurrency || ""; },
		get paymentModeValue() { return document.getElementById("payment-mode")?.value; },
		get priceListValue() { return document.getElementById("price-list")?.value; },
		get printerTypeValue() { return document.querySelector('input[name="printer_type"]:checked')?.value || null; },
		setWarehouse(value) { document.getElementById("warehouse").value = value; },
		setCustomer(value, { label, defaultCurrency } = {}) {
			const select = document.getElementById("customer");
			if (!select.options.some(opt => opt.value === value)) {
				const opt = document.createElement("option");
				opt.value = value;
				opt.textContent = label || value;
				opt.dataset.defaultCurrency = defaultCurrency || "";
				select.appendChild(opt);
			}
			select.value = value;
		},
		setPaymentMode(value) { document.getElementById("payment-mode").value = value; },
		setPrinterType(value) {
			for (const radio of document.querySelectorAll('input[name="printer_type"]')) {
				radio.checked = radio.value === value;
			}
		},
		rowName(index) {
			return document.getElementById("lines-body").children[index]?.querySelector(".line-item span")?.textContent || "";
		},
		rowRateText(index) {
			return document.getElementById("lines-body").children[index]?.querySelector(".line-rate")?.textContent || "";
		},
		rowQtyDisabled(index) {
			const row = document.getElementById("lines-body").children[index];
			return row?.querySelector("input")?.disabled;
		},
		setRowQty(index, qty) {
			const input = document.getElementById("lines-body").children[index].querySelector("input");
			input.value = String(qty);
			const event = new FakeEvent("change", { cancelable: true });
			event.target = input;
			document.getElementById("lines-body").dispatchEvent(event);
		},
		submitForm() { document.getElementById("counter-form").dispatchEvent(new FakeEvent("submit", { cancelable: true })); },
		async scan(code) {
			const search = document.getElementById("item-search");
			search.value = code;
			const event = new FakeEvent("keydown", { cancelable: true });
			event.key = "Enter";
			search.dispatchEvent(event);
			await flush();
		},
	};
}

async function recoveryScenario() {
	const lookups = [];
	const screen = createCounter({
		stored: { payload: original, accepted: false },
		lookup: id => {
			lookups.push(id);
			return lookups.length === 1 ? response(429, null, "3") : response(400, "controlled stop");
		},
		submit: () => { throw new Error("the recovered sale must not post a new request"); },
	});
	await flush();
	assert.deepEqual(lookups, [original.client_voucher_id, original.client_voucher_id]);
	assert.deepEqual(screen.stored, { payload: original, accepted: false });
	assert.deepEqual(screen.delays, [3000]);
	assert.equal(screen.idCount, 0);
	assert.equal(screen.status, "controlled stop");
	assert.equal(screen.clearDisabled, true);
}


async function rejectedRecoveryScenario() {
	const posts = [];
	const screen = createCounter({
		stored: { payload: original, accepted: false },
		lookup: () => response(404, { error: { code: "not_found", message: "No sale was found for this request." } }),
		submit: payload => {
			posts.push(payload);
			return response(403, { error: { message: "Warehouse access was revoked." } }, null, { exc_type: "PermissionError" });
		},
	});
	await flush();
	assert.deepEqual(posts.map(payload => payload.client_voucher_id), [original.client_voucher_id]);
	assert.equal(screen.stored, null);
	assert.equal(screen.clearDisabled, false);
	assert.equal(screen.status, "Warehouse access was revoked.");
	assert.deepEqual(screen.fetches.map(call => call.method), ["GET", "POST"]);
}

async function syncPrintScenario() {
	const posts = [];
	let attempts = 0;
	const screen = createCounter({
		background: false,
		lookup: () => { throw new Error("synchronous sale must use its existing replay endpoint"); },
		submit: payload => { posts.push(payload); return response(200, receipt); },
		print: async () => {
			attempts += 1;
			if (attempts === 1) throw new Error("companion rejected");
			return { transport: "companion" };
		},
	});
	await flush();
	await screen.scan("SKU");
	assert.equal(screen.rowCount, 1);
	screen.submitForm();
	await flush();
	assert.match(screen.status, /posted\. Printing failed\. Press Submit to retry printing/);
	assert.equal(screen.rowCount, 1);
	screen.submitForm();
	await flush();
	assert.equal(attempts, 2);
	assert.deepEqual(posts.map(payload => payload.client_voucher_id), ["generated-1", "generated-1"]);
	assert.equal(screen.idCount, 1);
	assert.equal(screen.rowCount, 0);
}

async function queuedPrintScenario() {
	const pending = { payload: original, accepted: true };
	let attempts = 0;
	const screen = createCounter({
		stored: pending,
		lookup: () => posted(),
		submit: () => { throw new Error("confirmed background sale must not post again"); },
		print: async () => {
			attempts += 1;
			if (attempts === 1) throw new Error("companion rejected");
			return { transport: "companion" };
		},
	});
	await flush();
	assert.match(screen.status, /posted\. Printing failed\. Press Submit to retry printing/);
	assert.deepEqual(screen.stored, pending);
	assert.equal(screen.clearDisabled, true);
	screen.submitForm();
	await flush();
	assert.equal(attempts, 2);
	assert.deepEqual(screen.fetches, [
		{ method: "GET", id: original.client_voucher_id },
		{ method: "GET", id: original.client_voucher_id },
	]);
	assert.equal(screen.idCount, 0);
	assert.equal(screen.stored, null);
}

async function queuedPrinterRecoveryScenario() {
	const a4Sale = { ...original, printer_type: "a4" };
	let printed;
	const screen = createCounter({
		stored: { payload: a4Sale, accepted: true },
		lookup: () => response(200, {
			status: "posted",
			client_voucher_id: a4Sale.client_voucher_id,
			voucher_no: voucherNo,
			receipt: {
				voucher_no: voucherNo,
				receipt_payload: { voucher_no: voucherNo, printer_type: "voucher" },
			},
		}),
		submit: () => { throw new Error("confirmed background sale must not post again"); },
		print: async payload => {
			printed = payload;
			return { transport: "companion" };
		},
	});
	await flush();
	assert.equal(printed.printer_type, "a4");
	assert.equal(screen.stored, null);
}

async function needsReview409Scenario() {
	let phase = "review";
	const reconciliationMessage = "Ask a supervisor to reconcile this request before accepting payment or releasing goods.";
	const screen = createCounter({
		stored: { payload: original, accepted: false },
		lookup: () => phase === "posted"
			? posted()
			: response(404, { error: { code: "not_found", message: "No sale was found for this request." } }),
		submit: payload => {
			assert.equal(payload.client_voucher_id, original.client_voucher_id);
			return response(409, { error: { code: "needs_review", message: reconciliationMessage } });
		},
	});
	await flush();
	assert.deepEqual(screen.stored, { payload: original, accepted: false });
	assert.equal(screen.clearDisabled, true);
	assert.equal(screen.searchDisabled, true);
	assert.equal(screen.warehouseDisabled, true);
	assert.equal(screen.submitDisabled, false);
	assert.equal(screen.idCount, 0);
	assert.equal(screen.status, reconciliationMessage);

	screen.submitForm();
	await flush();
	assert.deepEqual(screen.stored, { payload: original, accepted: false });
	assert.equal(screen.clearDisabled, true);
	assert.equal(screen.idCount, 0);

	phase = "posted";
	screen.submitForm();
	await flush();
	assert.equal(screen.stored, null);
	assert.equal(screen.clearDisabled, false);
	assert.equal(screen.searchDisabled, false);
	assert.match(screen.status, new RegExp("^Submitted " + voucherNo));
}

async function idempotencyConflict409Scenario() {
	const posts = [];
	const conflictMessage = "Use a new client voucher ID for a different sale.";
	const screen = createCounter({
		stored: { payload: original, accepted: false },
		lookup: () => response(404, { error: { code: "not_found", message: "No sale was found for this request." } }),
		submit: payload => {
			posts.push(payload.client_voucher_id);
			if (posts.length === 1) {
				return response(409, { error: { code: "idempotency_conflict", message: conflictMessage } });
			}
			return response(200, receipt);
		},
	});
	await flush();
	assert.equal(screen.stored, null);
	assert.equal(screen.clearDisabled, false);
	assert.equal(screen.searchDisabled, false);
	assert.equal(screen.status, conflictMessage);

	await screen.scan("SKU");
	screen.submitForm();
	await flush();
	assert.deepEqual(posts, [original.client_voucher_id, "generated-1"]);
	assert.equal(screen.stored, null);
	assert.match(screen.status, new RegExp("^Submitted " + voucherNo));
}

async function unstructured4xxScenario() {
	for (const reply of [
		response(403, { error: { message: "Proxy blocked request." } }),
		response(409, { error: { code: "unexpected_conflict", message: "Unexpected 409 state." } }),
	]) {
		const screen = createCounter({
			stored: { payload: original, accepted: false },
			lookup: () => response(404, { error: { code: "not_found", message: "No sale was found for this request." } }),
			submit: () => reply,
		});
		await flush();
		assert.deepEqual(screen.stored, { payload: original, accepted: false });
		assert.equal(screen.clearDisabled, true);
		assert.equal(screen.searchDisabled, true);
		assert.equal(screen.idCount, 0);
	}
}

function roundMoneyBatch() {
	const document = new FakeDocument();
	const window = {
		crypto: { randomUUID: () => "generated-1" },
		clearTimeout() {},
		setTimeout() {},
	};
	vm.runInNewContext(source, { window, document, sessionStorage: {}, fetch: async () => response(200, {}), URLSearchParams, Date }, { filename: sourcePath });
	const cases = JSON.parse(fs.readFileSync(0, "utf8"));
	const results = cases.map(([value, precision, method]) => window.KhitmeeCounterCore.roundMoney(value, precision, method));
	process.stdout.write(JSON.stringify(results));
}

async function reloadPendingFailedScenario() {
	const context = {
		default_warehouse: "WH-DEFAULT",
		default_price_list: "PL-DEFAULT",
		warehouses: [
			{ name: "WH-DEFAULT", warehouse_name: "Default", company: "Company" },
			{ name: "WH-ALT", warehouse_name: "Alt", company: "Company" },
		],
		customers: [{ name: "CUST-1", customer_name: "Customer 1", default_currency: "MMK" }],
		modes_of_payment: [{ name: "Cash" }, { name: "Card" }],
		sale_terms: {
			rounding_method: "Banker's Rounding",
			rounded_total_enabled: false,
			default_currency: "MMK",
			company_currencies: { Company: "MMK" },
			currencies: {
				MMK: { rate_precision: 2, amount_precision: 2, total_precision: 2, rounded_total_precision: 2 },
				KWD: { rate_precision: 3, amount_precision: 3, total_precision: 3, rounded_total_precision: 3 },
			},
		},
	};
	const searchItem = code => code === "ITEM-001"
		? {
			item_code: code,
			item_name: "Packed Item 001",
			stock_uom: "Nos",
			rate: 10,
			actual_qty: 25,
			packing_rates: [{ packing_unit: 2, rate: 8 }, { packing_unit: 0, rate: 10 }],
		}
		: {
			item_code: code,
			item_name: "Name " + code,
			stock_uom: "Nos",
			rate: 10,
			actual_qty: 12,
		};
	let initialPost;
	const beforeReload = createCounter({
		salesControls: true,
		context,
		idPrefix: "orig-",
		manualTimers: true,
		searchItem,
		lookup: () => { throw new Error("initial submit should not poll before reload"); },
		submit: payload => {
			initialPost = payload;
			return response(202, {
				status: "pending",
				client_voucher_id: payload.client_voucher_id,
				pending_age_seconds: 0,
			});
		},
	});
	await flush();
	beforeReload.setWarehouse("WH-ALT");
	beforeReload.setCustomer("CUST-2", { label: "Customer Two", defaultCurrency: "KWD" });
	beforeReload.setPaymentMode("Card");
	beforeReload.setPrinterType("a4");
	for (let index = 1; index <= 100; index += 1) {
		await beforeReload.scan("ITEM-" + String(index).padStart(3, "0"));
	}
	assert.equal(beforeReload.rowCount, 100);
	beforeReload.submitForm();
	await flush();
	const savedPending = beforeReload.stored;
	assert.equal(savedPending.accepted, true);
	assert.equal(savedPending.payload.client_voucher_id, "orig-1");
	assert.equal(Object.prototype.hasOwnProperty.call(initialPost, "snapshot"), false);
	assert.equal(Object.prototype.hasOwnProperty.call(initialPost.items[0], "packing_rates"), false);
	assert.equal(Object.prototype.hasOwnProperty.call(initialPost.items[0], "item_name"), false);
	assert.equal(Object.prototype.hasOwnProperty.call(initialPost.items[0], "actual_qty"), false);
	assert.equal(savedPending.snapshot.customer.default_currency, "KWD");
	assert.equal(savedPending.snapshot.lines.length, 100);
	assert.equal(savedPending.snapshot.lines[0].actual_qty, 25);
	assert.deepEqual(savedPending.snapshot.lines[0].packing_rates, [
		{ packing_unit: 2, rate: 8 },
		{ packing_unit: 0, rate: 10 },
	]);

	let lookupCount = 0;
	const resubmissions = [];
	let printedPayload = null;
	const afterReload = createCounter({
		stored: savedPending,
		salesControls: true,
		context,
		idPrefix: "retry-",
		lookup: id => {
			lookupCount += 1;
			assert.equal(id, lookupCount <= 2 ? "orig-1" : "retry-1");
			if (lookupCount === 1) {
				assert.equal(afterReload.rowCount, 100);
				assert.equal(afterReload.warehouseValue, "WH-ALT");
				assert.equal(afterReload.customerValue, "CUST-2");
				assert.equal(afterReload.customerLabel, "Customer Two");
				assert.equal(afterReload.customerCurrency, "KWD");
				assert.equal(afterReload.rowName(0), "Packed Item 001");
				assert.equal(afterReload.rowRateText(0), "10.000");
				assert.equal(afterReload.paymentModeValue, "Card");
				assert.equal(afterReload.priceListValue, "PL-DEFAULT");
				assert.equal(afterReload.printerTypeValue, "a4");
				assert.equal(afterReload.clearDisabled, true);
				assert.equal(afterReload.searchDisabled, true);
				assert.equal(afterReload.warehouseDisabled, true);
				assert.equal(afterReload.paymentModeDisabled, true);
				assert.equal(afterReload.rowQtyDisabled(0), true);
				return response(200, { status: "pending", client_voucher_id: "orig-1", pending_age_seconds: 2 });
			}
			if (lookupCount === 2) {
				return response(200, {
					status: "failed",
					client_voucher_id: "orig-1",
					error: { message: "Insufficient stock for ITEM-001." },
				});
			}
			return posted("retry-1");
		},
		submit: payload => {
			resubmissions.push(payload);
			return response(202, {
				status: "pending",
				client_voucher_id: payload.client_voucher_id,
				pending_age_seconds: 0,
			});
		},
		print: async payload => {
			printedPayload = payload;
			return { transport: "companion" };
		},
	});
	await flush();
	assert.equal(lookupCount, 2);
	assert.equal(afterReload.stored, null);
	assert.equal(afterReload.status, "Insufficient stock for ITEM-001.");
	assert.equal(afterReload.rowCount, 100);
	assert.equal(afterReload.lineCountText, "100");
	assert.equal(afterReload.warehouseValue, "WH-ALT");
	assert.equal(afterReload.customerValue, "CUST-2");
	assert.equal(afterReload.customerLabel, "Customer Two");
	assert.equal(afterReload.customerCurrency, "KWD");
	assert.equal(afterReload.rowName(0), "Packed Item 001");
	assert.equal(afterReload.rowRateText(0), "10.000");
	assert.equal(afterReload.paymentModeValue, "Card");
	assert.equal(afterReload.priceListValue, "PL-DEFAULT");
	assert.equal(afterReload.printerTypeValue, "a4");
	assert.equal(afterReload.clearDisabled, false);
	assert.equal(afterReload.searchDisabled, false);
	assert.equal(afterReload.warehouseDisabled, false);
	assert.equal(afterReload.paymentModeDisabled, false);
	assert.equal(afterReload.customerDisabled, true);
	assert.equal(afterReload.submitDisabled, false);
	assert.equal(afterReload.rowQtyDisabled(0), false);

	afterReload.setRowQty(0, 2);
	assert.equal(afterReload.rowRateText(0), "8.000");
	afterReload.setPaymentMode("Cash");
	afterReload.submitForm();
	await flush();
	assert.equal(resubmissions.length, 1);
	assert.equal(resubmissions[0].client_voucher_id, "retry-1");
	assert.equal(resubmissions[0].corrects_client_voucher_id, "orig-1");
	assert.equal(resubmissions[0].warehouse, "WH-ALT");
	assert.equal(resubmissions[0].customer, "CUST-2");
	assert.equal(resubmissions[0].payment_mode, "Cash");
	assert.equal(resubmissions[0].price_list, "PL-DEFAULT");
	assert.equal(resubmissions[0].printer_type, "a4");
	assert.equal(resubmissions[0].items.length, 100);
	assert.deepEqual(resubmissions[0].items[0], { item_code: "ITEM-001", qty: 2, uom: "Nos", rate: 8 });
	assert.equal(resubmissions[0].displayed_terms.rates[0], "8.000");
	assert.equal(resubmissions[0].displayed_terms.amounts[0], "16.000");
	assert.equal(resubmissions[0].displayed_terms.total, "1006.000");
	assert.equal(Object.prototype.hasOwnProperty.call(resubmissions[0], "snapshot"), false);
	assert.equal(printedPayload.printer_type, "a4");
	assert.equal(afterReload.stored, null);
	assert.equal(afterReload.rowCount, 0);
	assert.match(afterReload.status, new RegExp("^Submitted " + voucherNo));
}

async function reloadHiddenRatesSnapshotScenario() {
	const context = {
		default_warehouse: "WH-DEFAULT",
		default_price_list: "PL-DEFAULT",
		warehouses: [{ name: "WH-DEFAULT", warehouse_name: "Default" }],
		customers: [{ name: "CUST-1", customer_name: "Customer 1" }],
		modes_of_payment: [{ name: "Cash" }],
	};
	const beforeReload = createCounter({
		showRates: false,
		salesControls: true,
		context,
		idPrefix: "hidden-",
		manualTimers: true,
		searchItem: code => ({
			item_code: code,
			item_name: "Hidden Rate " + code,
			stock_uom: "Nos",
			rate: 12.5,
			actual_qty: 9,
		}),
		lookup: () => { throw new Error("initial submit should not poll before reload"); },
		submit: payload => {
			assert.equal(Object.prototype.hasOwnProperty.call(payload.items[0], "rate"), false);
			return response(202, { status: "pending", client_voucher_id: payload.client_voucher_id, pending_age_seconds: 0 });
		},
	});
	await flush();
	beforeReload.setCustomer("CUST-1");
	for (let index = 1; index <= 100; index += 1) {
		await beforeReload.scan("ITEM-" + String(index).padStart(3, "0"));
	}
	beforeReload.submitForm();
	await flush();
	const savedPending = beforeReload.stored;
	assert.equal(savedPending.snapshot.lines[0].item_name, "Hidden Rate ITEM-001");
	assert.equal(savedPending.snapshot.lines[0].actual_qty, 9);
	assert.equal(savedPending.snapshot.lines[0].rate, 12.5);

	const afterReload = createCounter({
		stored: savedPending,
		showRates: false,
		salesControls: true,
		context,
		lookup: () => response(200, {
			status: "failed",
			client_voucher_id: "hidden-1",
			error: { message: "Stopped on hidden-rate basket." },
		}),
		submit: () => { throw new Error("should not resubmit automatically"); },
	});
	await flush();
	assert.equal(afterReload.rowCount, 100);
	assert.equal(afterReload.rowName(0), "Hidden Rate ITEM-001");
	assert.equal(afterReload.stored, null);
	assert.equal(afterReload.status, "Stopped on hidden-rate basket.");
}

async function reloadPendingNeedsReviewScenario() {
	const context = {
		default_warehouse: "WH-DEFAULT",
		default_price_list: "PL-DEFAULT",
		warehouses: [{ name: "WH-DEFAULT", warehouse_name: "Default" }, { name: "WH-ALT", warehouse_name: "Alt" }],
		customers: [{ name: "CUST-1", customer_name: "Customer 1" }],
		modes_of_payment: [{ name: "Cash" }, { name: "Card" }],
	};
	const items = Array.from({ length: 100 }, (_, index) => ({
		item_code: "ITEM-" + String(index + 1).padStart(3, "0"),
		qty: 1,
		uom: "Nos",
		rate: 10,
	}));
	const pending = {
		payload: {
			client_voucher_id: "review-sale-1",
			warehouse: "WH-ALT",
			customer: "CUST-2",
			price_list: "PL-DEFAULT",
			payment_mode: "Card",
			printer_type: "a4",
			items,
		},
		accepted: true,
	};
	let lookupCount = 0;
	const screen = createCounter({
		stored: pending,
		salesControls: true,
		context,
		lookup: () => {
			lookupCount += 1;
			if (lookupCount === 1) {
				return response(200, { status: "pending", client_voucher_id: "review-sale-1", pending_age_seconds: 1 });
			}
			return response(200, {
				status: "needs_review",
				client_voucher_id: "review-sale-1",
				error: { message: "Needs supervisor review." },
			});
		},
		submit: () => { throw new Error("needs_review recovery must not repost"); },
	});
	await flush();
	assert.equal(lookupCount, 2);
	assert.equal(screen.status, "Needs supervisor review.");
	assert.deepEqual(screen.stored, pending);
	assert.equal(screen.rowCount, 100);
	assert.equal(screen.warehouseValue, "WH-ALT");
	assert.equal(screen.customerValue, "CUST-2");
	assert.equal(screen.paymentModeValue, "Card");
	assert.equal(screen.printerTypeValue, "a4");
	assert.equal(screen.clearDisabled, true);
	assert.equal(screen.searchDisabled, true);
	assert.equal(screen.warehouseDisabled, true);
	assert.equal(screen.paymentModeDisabled, true);
	assert.equal(screen.rowQtyDisabled(0), true);
	assert.equal(screen.submitDisabled, false);
}

async function main() {
	if (scenario === "recovery") await recoveryScenario();
	else if (scenario === "reload-pending-failed") await reloadPendingFailedScenario();
	else if (scenario === "reload-hidden-rates") await reloadHiddenRatesSnapshotScenario();
	else if (scenario === "reload-pending-needs-review") await reloadPendingNeedsReviewScenario();
	else if (scenario === "rejected-recovery") await rejectedRecoveryScenario();
	else if (scenario === "needs-review-409") await needsReview409Scenario();
	else if (scenario === "idempotency-conflict-409") await idempotencyConflict409Scenario();
	else if (scenario === "unstructured-4xx") await unstructured4xxScenario();
	else if (scenario === "round-money") roundMoneyBatch();
	else if (scenario === "sync-print") await syncPrintScenario();
	else if (scenario === "queued-print") await queuedPrintScenario();
	else if (scenario === "queued-printer-recovery") await queuedPrinterRecoveryScenario();
	else throw new Error("unknown scenario: " + scenario);
	console.log("PASS " + scenario);
}

main().catch(error => {
	console.error(error && error.stack || error);
	process.exit(1);
});
"""


class TestCounterCoreRegression(unittest.TestCase):
	def run_counter_scenario(self, scenario):
		node = shutil.which("node")
		self.assertIsNotNone(node, "Node.js is required to execute the counter core regression harness")
		source = Path(__file__).resolve().parents[1] / "public" / "js" / "counter_core.js"
		with tempfile.TemporaryDirectory() as directory:
			harness = Path(directory) / "counter_core_regression.cjs"
			harness.write_text(COUNTER_CORE_REGRESSION_JS, encoding="utf-8")
			result = subprocess.run(
				[node, str(harness), str(source), scenario],
				capture_output=True,
				text=True,
				timeout=10,
				check=False,
			)
		if result.returncode:
			self.fail(
				f"counter core scenario {scenario} failed with exit {result.returncode}\n"
				f"stdout:\n{result.stdout}\nstderr:\n{result.stderr}"
			)

	def test_recovery_status_throttle_keeps_original_sale_identity(self):
		self.run_counter_scenario("recovery")

	def test_reload_pending_failed_rehydrates_basket_and_resubmits(self):
		self.run_counter_scenario("reload-pending-failed")

	def test_reload_hidden_rates_restores_snapshot_metadata(self):
		self.run_counter_scenario("reload-hidden-rates")

	def test_reload_pending_needs_review_keeps_basket_and_selections(self):
		self.run_counter_scenario("reload-pending-needs-review")

	def test_definitively_rejected_recovery_post_unfreezes_the_sale(self):
		self.run_counter_scenario("rejected-recovery")

	def test_sync_print_rejection_keeps_basket_and_replays_sale_id(self):
		self.run_counter_scenario("sync-print")

	def test_queued_print_rejection_keeps_recovery_entry_and_replays_sale_id(self):
		self.run_counter_scenario("queued-print")

	def test_recovered_receipt_uses_the_pending_sale_printer_type(self):
		self.run_counter_scenario("queued-printer-recovery")

	def test_needs_review_409_keeps_recovery_record_and_frozen_basket(self):
		self.run_counter_scenario("needs-review-409")

	def test_idempotency_conflict_409_unfreezes_and_rotates_voucher_id(self):
		self.run_counter_scenario("idempotency-conflict-409")

	def test_unstructured_4xx_and_unknown_409_preserve_pending_state(self):
		self.run_counter_scenario("unstructured-4xx")

	def test_round_money_matches_pinned_frappe_reference_across_methods(self):
		node = shutil.which("node")
		self.assertIsNotNone(node, "Node.js is required to execute the counter core regression harness")
		gap_defects_path = Path(__file__).resolve().parents[4] / "tools" / "verify" / "packs" / "erpnext" / "gap_defects.py"
		spec = importlib.util.spec_from_file_location("gap_defects_ref", gap_defects_path)
		gap_defects = importlib.util.module_from_spec(spec)
		spec.loader.exec_module(gap_defects)

		values = [
			76054837.835, -76054837.835,
			76054837.845, -76054837.845,
			1.005, -1.005, 2.675, -2.675, 1.00499999999, -1.00499999999,
			1.0049999999999, 2.6749999999999, 0.005, -0.005, 0.015, -0.015,
			0.0, 2.5, 3.5, -2.5, -3.5,
			10000000.005, 10000000.015, 999999999999.995, 45035996273704.96,
			1e13 + 0.125, 1e13 + 0.375, 2e13 + 0.125, 2e13 + 0.375,
			1e14 + 0.5, 1e14 + 1.5, 9007199254740991.0,
		]
		rng = random.Random(42)
		for exp in range(0, 14):
			base = 10 ** exp
			for _ in range(10):
				offset = rng.choice([0.005, 0.015, 0.025, 0.035, 0.125, 0.375, 0.5, 0.00499999999, 0.0049999999999])
				val = base + rng.randint(0, 999) + offset
				values.extend([val, -val])

		cases = [
			[value, precision, method]
			for value in values
			for precision in (0, 1, 2, 3, 4)
			for method in gap_defects.ROUNDING_METHODS
		]
		source = Path(__file__).resolve().parents[1] / "public" / "js" / "counter_core.js"
		with tempfile.TemporaryDirectory() as directory:
			harness = Path(directory) / "counter_core_regression.cjs"
			harness.write_text(COUNTER_CORE_REGRESSION_JS, encoding="utf-8")
			result = subprocess.run(
				[node, str(harness), str(source), "round-money"],
				input=json.dumps(cases),
				capture_output=True,
				text=True,
				timeout=15,
				check=False,
			)
		if result.returncode:
			self.fail(f"round-money harness failed: {result.stderr}\n{result.stdout}")
		stdout_lines = result.stdout.splitlines()
		got = json.loads(stdout_lines[0].removesuffix("PASS round-money"))
		for (value, precision, method), actual in zip(cases, got, strict=True):
			expected = gap_defects.pinned_flt(value, precision, rounding_method=method)
			if expected == 0.0:
				self.assertEqual(actual, 0.0, f"{method}({value!r}, {precision})")
			else:
				self.assertEqual(
					(actual, math.copysign(1.0, actual)),
					(expected, math.copysign(1.0, expected)),
					f"{method}({value!r}, {precision})",
				)
		idx = cases.index([76054837.835, 2, gap_defects.BANKERS_ROUNDING])
		self.assertEqual(got[idx], 76054837.84)
