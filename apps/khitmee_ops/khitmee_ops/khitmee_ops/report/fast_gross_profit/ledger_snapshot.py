"""Temporary index of exact ledger matches in a queued invoice export's read snapshot."""
# no-oracle-reason: retrieves ledger rows for the existing Gross Profit calculation and oracle tests.

import os
import sqlite3
from itertools import batched, groupby, pairwise

_KINDS = {"Sales Invoice": 1, "Delivery Note": 2}
_NAMES = {code: name for name, code in _KINDS.items()}
_COORDINATE_COLUMNS = """
	SELECT column_name, character_set_name, collation_name
	FROM information_schema.columns
	WHERE table_schema = DATABASE() AND table_name = 'tabStock Ledger Entry'
		AND column_name IN ('item_code', 'warehouse')
"""
_COLLATE = "CAST(%s AS CHAR CHARACTER SET utf8mb4) COLLATE utf8mb4_unicode_ci"
_SAME_COORDINATE = f"({_COLLATE} <=> {_COLLATE} AND {_COLLATE} <=> {_COLLATE})"
_SCAN = """
	SELECT item_code, warehouse, voucher_type, voucher_no, voucher_detail_no,
		CASE WHEN posting_datetime >= '1000-01-01' AND TO_DAYS(posting_datetime) IS NOT NULL
			THEN CAST(posting_datetime AS BINARY) END,
		CASE WHEN creation >= '1000-01-01' AND TO_DAYS(creation) IS NOT NULL
			THEN CAST(creation AS BINARY) END,
		stock_value, actual_qty
	FROM `tabStock Ledger Entry` FORCE INDEX (item_code_warehouse_posting_datetime_creation_index)
	WHERE company = %s AND is_cancelled = 0
	ORDER BY item_code, warehouse, posting_datetime, creation
"""
_INSERT = "INSERT OR REPLACE INTO movement VALUES (?, ?, ?, ?, ?, ?, ?)"
# A lookup chunk of 100 details at this bound fits the usual 2,000-row limit.
_DETAIL_ROWS_PER_GROUP = 20
_DETAIL_COLUMN = """
	SELECT character_set_name, collation_name
	FROM information_schema.columns
	WHERE table_schema = DATABASE() AND table_name = 'tabStock Ledger Entry'
		AND column_name = 'voucher_detail_no'
"""
_DETAIL_GROUP_OVERFLOW = """
	SELECT 1 FROM `tabStock Ledger Entry` FORCE INDEX (voucher_detail_no)
	WHERE voucher_detail_no IS NOT NULL
	GROUP BY voucher_detail_no HAVING COUNT(*) > %s LIMIT 1
"""


def _detail_rows_fit(db, details, row_limit):
	# The SQL match limit includes collation aliases. Its result is a subset of
	# all SLEs with these detail IDs, including other companies and cancellations.
	for chunk in batched(details, 100):
		placeholders = ", ".join(["%s"] * len(chunk))
		(count,) = db.sql(
			f"""
			SELECT COUNT(*) FROM (
				SELECT 1 FROM `tabStock Ledger Entry` FORCE INDEX (voucher_detail_no)
				WHERE voucher_detail_no IN ({placeholders})
				LIMIT %s
			) AS candidate_rows
			""",
			[*chunk, row_limit + 1],
		)[0]
		row_limit -= count
		if row_limit < 0:
			return False
	return True


class ExportLedgerSnapshot:
	def __init__(self, db, company, path, heartbeat=None, *, certify_detail_row_limit=False):
		self.db = db
		self.company = company
		self.path = path
		self.heartbeat = heartbeat
		self.connection = None
		self.ready = False
		self.attempted = False
		self.owns_path = False
		self.hits = 0
		self.native_keys = 0
		self.certify_detail_row_limit = certify_detail_row_limit
		self.detail_certificate_status = "unchecked" if certify_detail_row_limit else "disabled"
		self.certified_detail_chunks = 0
		self.counted_detail_chunks = 0
		self.unmatched_ledger_chunks = 0

	def close(self):
		try:
			if self.connection is not None:
				self.connection.close()
		finally:
			self.connection = None
			self.ready = False
			if self.owns_path:
				try:
					os.unlink(self.path)
				except FileNotFoundError:
					pass
				self.owns_path = False

	def _prepare(self):
		self.attempted = True
		active, = self.db.sql("SELECT @@in_transaction")[0]
		if not active or self.db.transaction_writes:
			return
		if set(self.db.sql(_COORDINATE_COLUMNS)) != {
			(name, "utf8mb4", "utf8mb4_unicode_ci") for name in ("item_code", "warehouse")
		}:
			return

		fd = os.open(self.path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
		self.owns_path = True
		os.close(fd)
		self.connection = sqlite3.connect(self.path)
		self.connection.executescript("""
			PRAGMA journal_mode = OFF;
			PRAGMA synchronous = OFF;
			PRAGMA cache_size = -4096;
			CREATE TABLE coordinate (item TEXT, warehouse TEXT, usable INTEGER);
			CREATE TABLE movement (
				coordinate INTEGER, kind INTEGER, voucher TEXT, detail TEXT,
				value TEXT, quantity TEXT, predecessor TEXT,
				PRIMARY KEY (coordinate, kind, voucher, detail)
			) WITHOUT ROWID;
		""")
		with self.db.unbuffered_cursor():
			rows = self.db.sql(_SCAN, (self.company,), as_list=True, as_iterator=True)
			self._build(rows)
		boundaries = pairwise(self.connection.execute("SELECT item, warehouse FROM coordinate ORDER BY rowid"))
		for chunk in batched(boundaries, 128):
			sql = "SELECT 1 WHERE " + " OR ".join(_SAME_COORDINATE for _ in chunk)
			args = [v for (item, wh), (next_item, next_wh) in chunk for v in (item, next_item, wh, next_wh)]
			if self.db.sql(sql, args):
				self.close()
				return
		self.connection.execute("CREATE UNIQUE INDEX coordinate_lookup ON coordinate (item, warehouse)")
		self.connection.commit()
		self.ready = True

	def _build(self, ledger):
		scanned = 0
		for pair, rows in groupby(ledger, lambda row: tuple(row[:2])):
			coordinate = self.connection.execute("INSERT INTO coordinate VALUES (?, ?, 1)", pair).lastrowid
			previous_order = previous_value = None
			usable = True
			inserts = []
			for row in rows:
				scanned += 1
				if self.heartbeat is not None and scanned % 8192 == 0:
					self.heartbeat.raise_if_failed()
				item, warehouse, voucher_type, voucher, detail, posted, created, value, quantity = row
				order = (posted, created)
				if None in order or order == previous_order:
					usable = False
				previous_order = order
				value = None if value is None else str(value)
				kind = _KINDS.get(voucher_type)
				if usable and kind is not None and all((item, warehouse, voucher, detail)):
					inserts.append((coordinate, kind, voucher, detail, value, str(quantity), previous_value))
					if len(inserts) == 512:
						self.connection.executemany(_INSERT, inserts)
						inserts.clear()
				previous_value = value
			self.connection.executemany(_INSERT, inserts)
			if not usable:
				self.connection.execute("UPDATE coordinate SET usable = 0 WHERE rowid = ?", (coordinate,))

	def _find(self, keys):
		for chunk in batched(keys, 100):
			values = ", ".join(["(?, ?, ?, ?, ?)"] * len(chunk))
			args = [v for item, wh, kind, voucher, detail in chunk for v in (item, wh, _KINDS.get(kind), voucher, detail)]
			yield from self.connection.execute(
				f"""
				WITH wanted(item, warehouse, kind, voucher, detail) AS (VALUES {values})
				SELECT w.*, m.value, m.quantity, m.predecessor
				FROM wanted w
				JOIN coordinate c USING (item, warehouse)
				JOIN movement m ON m.coordinate = c.rowid AND m.kind = w.kind
					AND m.voucher = w.voucher AND m.detail = w.detail
				WHERE c.usable
				""",
				args,
			)

	def _matches_fit_row_limit(self, keys, row_limit):
		details = tuple(dict.fromkeys(key[4] for key in keys))
		# GROUP BY uses the same column collation as the original IN predicate.
		# Even if different inputs match one group, counting each input separately
		# is an upper bound. Include cancelled rows and rows from every company.
		if (
			self.certify_detail_row_limit and not self.db.transaction_writes
			and len(details) * _DETAIL_ROWS_PER_GROUP <= row_limit
			and all(isinstance(detail, str) for detail in details)
		):
			if self.detail_certificate_status == "unchecked":
				collations = set(self.db.sql(_DETAIL_COLUMN))
				if collations != {("utf8mb4", "utf8mb4_unicode_ci")}:
					self.detail_certificate_status = "unsupported_collation"
				elif self.db.sql(_DETAIL_GROUP_OVERFLOW, (_DETAIL_ROWS_PER_GROUP,)):
					self.detail_certificate_status = "overflow"
				else:
					self.detail_certificate_status = "active"
			if self.detail_certificate_status == "active":
				self.certified_detail_chunks += 1
				return True
		self.counted_detail_chunks += 1
		return _detail_rows_fit(self.db, details, row_limit)

	def fetch(self, generator, keys, fetch_native):
		keys = tuple(dict.fromkeys(keys))
		if not keys:
			return
		if generator.filters.company != self.company:
			raise ValueError("Ledger snapshot cannot be reused for another company")
		try:
			if not self.attempted:
				self._prepare()
			matches = list(self._find(keys)) if self.ready else []
		except (OSError, sqlite3.Error):
			self.close()
			matches = []
		if not matches:
			self.unmatched_ledger_chunks += 1
		row_limit = generator._invoice_row_limit
		if not matches or (row_limit is not None and not self._matches_fit_row_limit(keys, row_limit)):
			self.native_keys += len(keys)
			fetch_native(keys)
			return
		remaining = dict.fromkeys(keys)
		for item, warehouse, kind, voucher, detail, *_ in matches:
			del remaining[item, warehouse, _NAMES[kind], voucher, detail]
		self.native_keys += len(remaining)
		fetch_native(remaining)
		self.hits += len(matches)
		for item, warehouse, kind, voucher, detail, value, quantity, predecessor in matches:
			key = (item, warehouse, _NAMES[kind], voucher, detail)
			generator._matched_sles[key] = {"stock_value": value, "qty": quantity}
			generator._sle_predecessors[key] = None if predecessor is None else {"stock_value": predecessor}
			generator._sle_pair_exists[key[:2]] = True
