import json
import unittest
from contextlib import ExitStack, nullcontext
from datetime import datetime, timedelta
from types import SimpleNamespace
from unittest.mock import Mock, patch

from khitmee_ops.tests import test_vouchers_unit  # Install the bench doubles first.

from khitmee_ops.api import invoice_series, sale_posting, vouchers


class TestSalePosting(unittest.TestCase):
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
				patch.object(vouchers, "_verify_replay"),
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

	def test_terms_failure_rolls_back_native_number_even_with_independent_series_enabled(self):
		payload = {
			"client_voucher_id": "sale-key", "warehouse": "W", "customer": "C", "price_list": "PL",
			"company": "Company",
			"items": [{"item_code": "SKU", "qty": 1, "uom": "Nos"}], "payment_mode": None,
			"override_rate": False,
		}
		request = SimpleNamespace(name="request", site="test", cashier="cashier", payload=json.dumps(payload))
		business_date = datetime(2026, 11, 29)
		row = SimpleNamespace(
			status="posting", claim_token="token", idempotency_key="key", cashier="cashier",
			business_date=business_date,
		)
		doc = test_vouchers_unit.FakeSalesInvoice()
		meta = dict(company="Company", company_currency=None, customer_currency=None,
		            price_list_currency=None, stock_pairs=())
		pending, committed, inserted = {}, {"series": 41}, []

		def insert():
			pending["series"] = committed["series"] + 1
			doc.name = inserted_name = f"ACC-SINV-2026-{pending['series']:05d}"
			pending["invoice"] = inserted_name
			inserted.append(inserted_name)

		record_failure = Mock(return_value=0)
		reserve = Mock(wraps=invoice_series.counter_series_reservation)
		doubles = (
			patch.object(vouchers.frappe, "conf", {invoice_series.FLAG: True}, create=True),
			patch.object(vouchers.frappe, "local", SimpleNamespace(site="test"), create=True),
			patch.object(vouchers.frappe, "set_user", create=True),
			patch.object(vouchers.frappe, "logger", create=True),
			patch.object(vouchers.frappe.db, "db_type", "mariadb", create=True),
			patch.object(vouchers.frappe.db, "rollback", side_effect=pending.clear, create=True),
			patch.object(vouchers.frappe.db, "commit", side_effect=lambda: committed.update(pending), create=True),
			patch.object(sale_posting, "_claim", return_value=(request, "token")),
			patch.object(sale_posting, "_locked", return_value=row),
			patch.object(sale_posting, "_ready", return_value=False),
			patch.object(sale_posting, "_binding", return_value=None),
			patch.object(sale_posting, "_unbound", return_value=True),
			patch.object(sale_posting, "_record_failure", record_failure),
			patch.object(sale_posting, "_update"),
			patch.object(sale_posting, "dispatch_pending_sales"),
			patch.object(sale_posting, "_verify_actor"),
			patch.object(sale_posting, "get_datetime", side_effect=lambda value: value),
			patch.object(vouchers, "nowdate", return_value=str(business_date.date())),
			patch.object(vouchers, "_check_sale_permissions"),
			patch.object(vouchers, "_validate_items"),
			patch.object(vouchers, "_validate_warehouse", return_value=SimpleNamespace(company="Company")),
			patch.object(vouchers, "_validate_sale_inputs"),
			patch.object(vouchers, "_prepare_sale_metadata", return_value=meta),
			patch.object(vouchers, "lock_stock_coordinates", return_value={"pairs": (), "bins": ()}),
			patch.object(vouchers, "cache_locked_item_links", return_value=nullcontext()),
			patch.object(vouchers, "voucher_transaction_read_cache", return_value=nullcontext()),
			patch.object(vouchers, "proven_empty_future_sle_fastpath", return_value=nullcontext()),
			patch.object(vouchers, "counter_series_reservation", reserve),
			patch.object(invoice_series, "install_series_dispatchers"),
			patch.object(vouchers.frappe, "get_doc", return_value=doc),
			patch.object(doc, "insert", side_effect=insert),
			patch.object(vouchers, "_bind_reservation"),
			patch.object(sale_posting, "_validate_terms", side_effect=[sale_posting.PostingFailed("terms_changed"), None]),
		)
		with ExitStack() as stack:
			for double in doubles:
				stack.enter_context(double)
			sale_posting.post_next_sale("request")
			reserve.assert_not_called()
			record_failure.assert_called_once_with("request", "token", "terms_changed")
			self.assertEqual(pending, {})
			self.assertEqual(committed, {"series": 41})
			sale_posting.post_next_sale("request")

		self.assertEqual(inserted, ["ACC-SINV-2026-00042"] * 2)
		self.assertEqual(committed, {"series": 42, "invoice": inserted[-1]})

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
