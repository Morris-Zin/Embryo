import json
import unittest
from datetime import datetime, timedelta
from types import SimpleNamespace
from unittest.mock import patch

from khitmee_ops.tests import test_vouchers_unit  # Install the bench doubles first.

from khitmee_ops.api import sale_posting, vouchers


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
