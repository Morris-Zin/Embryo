import os
from contextlib import nullcontext
from pathlib import Path
from random import Random
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest import TestCase

from khitmee_ops.khitmee_ops.report.fast_gross_profit.ledger_snapshot import ExportLedgerSnapshot


class FixtureDB:
	transaction_writes = 0

	def __init__(self, rows, *, alias=False, active=True, count=0):
		self.rows = rows
		self.alias = alias
		self.active = active
		self.count = count
		self.scans = 0

	def sql(self, sql, args=None, **options):
		if "in_transaction" in sql:
			return [(self.active,)]
		if "information_schema" in sql:
			return [(name, "utf8mb4", "utf8mb4_unicode_ci") for name in ("item_code", "warehouse")]
		if "SELECT COUNT(*)" in sql:
			return [(self.count,)]
		if "SELECT 1 WHERE" in sql:
			return [(1,)] if self.alias else []
		self.scans += 1
		return iter(self.rows)

	def unbuffered_cursor(self):
		return nullcontext()


def generator(row_limit):
	return SimpleNamespace(
		filters=SimpleNamespace(company="Test"),
		_invoice_row_limit=row_limit,
		_matched_sles={},
		_sle_predecessors={},
		_sle_pair_exists={},
	)


class TestExportLedgerSnapshot(TestCase):
	def setUp(self):
		self.directory = self.enterContext(TemporaryDirectory())
		self.path = Path(self.directory, "ledger.sqlite")

	def snapshot(self, db):
		snapshot = ExportLedgerSnapshot(db, "Test", self.path)
		self.addCleanup(snapshot.close)
		return snapshot

	def test_latest_exact_match_uses_immediately_older_row_for_generated_histories(self):
		random = Random(41)
		rows = []
		expected = {}
		for index in range(70):
			item = f"I{index:02}"
			previous = None
			for order in range(1, random.randrange(5, 20)):
				kind = random.choice(("Sales Invoice", "Delivery Note", "Stock Entry", "Sales invoice"))
				detail = f"D{random.randrange(4)}"
				value = str(random.randrange(10000))
				row = (item, "WH", kind, "V", detail, order, order, value, -1)
				rows.append(row)
				if kind in {"Sales Invoice", "Delivery Note"}:
					expected[row[:5]] = (value, previous)
				previous = value
		db = FixtureDB(rows)
		snapshot = self.snapshot(db)
		report = generator(None)
		snapshot.fetch(report, expected, lambda keys: self.assertFalse(keys))
		self.assertEqual(db.scans, 1)
		self.assertEqual(set(report._matched_sles), set(expected))
		for key, (value, previous) in expected.items():
			self.assertEqual(report._matched_sles[key], {"stock_value": value, "qty": "-1"})
			self.assertEqual(report._sle_predecessors[key], None if previous is None else {"stock_value": previous})
		if os.name != "nt":  # Windows has no POSIX permission bits to assert
			self.assertEqual(self.path.stat().st_mode & 0o777, 0o600)
		snapshot.close()
		self.assertFalse(self.path.exists())

	def test_tied_coordinate_stays_native(self):
		key = ("I", "WH", "Sales Invoice", "V", "D")
		snapshot = self.snapshot(FixtureDB([(*key, 1, 1, 90, -1), (*key, 1, 1, 80, -1)]))
		report = generator(10)
		snapshot.fetch(report, [key], lambda keys: self.assertEqual(keys, (key,)))
		self.assertFalse(report._matched_sles)
		self.assertEqual((snapshot.hits, snapshot.native_keys), (0, 1))

	def test_binary_timestamps_preserve_microseconds_and_reject_incomplete_history(self):
		posted = b"2026-01-01 10:00:00.000000"
		later = b"2026-01-01 10:00:00.000001"
		key = ("I", "WH", "Sales Invoice", "V", "D")
		for creation, hits in ((later, 1), (posted, 0), (None, 0)):
			with self.subTest(creation=creation):
				rows = [(*key, posted, posted, 90, -1), (*key, posted, creation, 80, -1)]
				snapshot = self.snapshot(FixtureDB(rows))
				report = generator(10)
				native = []
				snapshot.fetch(report, [key], native.extend)
				self.assertEqual(native, [] if hits else [key])
				self.assertEqual(snapshot.hits, hits)
				if hits:
					self.assertEqual(report._sle_predecessors[key], {"stock_value": "90"})
				snapshot.close()

	def test_sql_row_limit_can_force_full_native_fetch(self):
		key = ("I", "WH", "Sales Invoice", "V", "D")
		snapshot = self.snapshot(FixtureDB([(*key, 1, 1, 90, -1)], count=2))
		report = generator(1)

		def fetch_native(keys):
			self.assertEqual(keys, (key,))
			raise OverflowError

		with self.assertRaises(OverflowError):
			snapshot.fetch(report, [key], fetch_native)
		self.assertFalse(report._matched_sles)
		self.assertEqual((snapshot.hits, snapshot.native_keys), (0, 1))

	def test_alias_across_nonreport_coordinate_leaves_no_snapshot(self):
		key = ("I", "WH", "Sales Invoice", "V", "D")
		receipt = ("i", "WH", "Purchase Receipt", "R", "P")
		snapshot = self.snapshot(FixtureDB([(*receipt, 1, 1, 90, 2), (*key, 2, 2, 80, -1)], alias=True))
		snapshot.fetch(generator(10), [key], lambda keys: self.assertEqual(keys, (key,)))
		self.assertFalse(self.path.exists())

	def test_without_active_snapshot_native_runs_without_scanning(self):
		key = ("I", "WH", "Sales Invoice", "V", "D")
		db = FixtureDB([], active=False)
		snapshot = self.snapshot(db)
		snapshot.fetch(generator(10), [key], lambda keys: self.assertEqual(keys, (key,)))
		self.assertEqual(db.scans, 0)
		self.assertFalse(self.path.exists())
