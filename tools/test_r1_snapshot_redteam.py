#!/usr/bin/env python3
"""Offline regression contracts for the R1 Stock Balance snapshot findings."""

from __future__ import annotations

import unittest
import zlib
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
STOCK_BALANCE_RS = REPO_ROOT / "backend-rust" / "crates" / "khitmee-profit" / "src" / "stock_balance.rs"
STOCK_SNAPSHOT_RS = REPO_ROOT / "backend-rust" / "crates" / "khitmee-profit" / "src" / "stock_snapshot.rs"
STOCK_BALANCE_SOURCE = STOCK_BALANCE_RS.read_text(encoding="utf-8")
STOCK_SNAPSHOT_SOURCE = STOCK_SNAPSHOT_RS.read_text(encoding="utf-8")


def legacy_sle_pk_digest(rows: list[tuple[str, str, str]]) -> int:
	acc = 0
	for warehouse, posting_date, name in rows:
		payload = f"{warehouse}|{posting_date}|{name}".encode()
		acc ^= zlib.crc32(payload) & 0xFFFFFFFF
	return acc


def find_xor_zero_quartet(warehouse: str = "Shop 1 - KMD", posting_date: str = "2026-10-20") -> list[tuple[str, str, str]]:
	pair_xor: dict[int, tuple[int, int]] = {}
	limit = 2000
	hashes = [
		zlib.crc32(f"{warehouse}|{posting_date}|MAT-SLE-COLLIDE-{i:05d}".encode()) & 0xFFFFFFFF
		for i in range(limit)
	]
	for i in range(limit):
		for j in range(i + 1, min(limit, i + 250)):
			x = hashes[i] ^ hashes[j]
			if x in pair_xor:
				a, b = pair_xor[x]
				if len({a, b, i, j}) == 4:
					return [
						(warehouse, posting_date, f"MAT-SLE-COLLIDE-{a:05d}"),
						(warehouse, posting_date, f"MAT-SLE-COLLIDE-{b:05d}"),
						(warehouse, posting_date, f"MAT-SLE-COLLIDE-{i:05d}"),
						(warehouse, posting_date, f"MAT-SLE-COLLIDE-{j:05d}"),
					]
			else:
				pair_xor[x] = (i, j)
	raise RuntimeError("failed to find 4-way CRC32 XOR collision")


class TestSnapshotDigestRedteam(unittest.TestCase):
	stock_balance = STOCK_BALANCE_SOURCE
	stock_snapshot = STOCK_SNAPSHOT_SOURCE

	def test_crc32_xor_collision_motivates_multilane_digest(self):
		q1 = find_xor_zero_quartet("Shop 1 - KMD", "2026-10-20")
		q2 = find_xor_zero_quartet("Shop 1 - KMD", "2026-10-21")
		self.assertEqual(legacy_sle_pk_digest(q1), 0)
		self.assertEqual(legacy_sle_pk_digest(q2), 0)
		self.assertNotEqual(q1, q2)

	def test_covering_prefix_digest_uses_four_lanes_and_docstatus_when_covered(self):
		fn_start = self.stock_balance.index("fn covering_prefix_digest_raw_sql(")
		fn_end = self.stock_balance.index("\n}\n", fn_start)
		fn = self.stock_balance[fn_start:fn_end]
		self.assertIn("CONCAT_WS(0x1f, `warehouse`, `posting_date`, `docstatus`, `name`)", fn)
		self.assertIn(" AND `docstatus` < 2", fn)
		for lane in ("BIT_XOR(CRC32(", "BIT_XOR(CRC32C(", "SUM(CRC32(", "SUM(CRC32C("):
			self.assertIn(lane, fn)

	def test_repost_digest_uses_microsecond_timestamp_and_four_lanes(self):
		for expected in (
			"DATE_FORMAT(`modified`, '%Y-%m-%d %H:%i:%s.%f')",
			"riv_xor32",
			"riv_xor32c",
			"riv_sum32",
			"riv_sum32c",
		):
			self.assertIn(expected, self.stock_balance)
		stamp_start = self.stock_balance.index("async fn compute_live_snapshot_stamp(")
		stamp_end = self.stock_balance.index("\n}\n\nconst SB_NATIVE", stamp_start)
		stamp_fn = self.stock_balance[stamp_start:stamp_end]
		self.assertNotIn("UNIX_TIMESTAMP(`modified`)", stamp_fn)

	def test_day_state_digest_uses_four_lanes(self):
		for expected in ("ds_xor32", "ds_xor32c", "ds_sum32", "ds_sum32c"):
			self.assertIn(expected, self.stock_balance)

	def test_item_catalog_digest_covers_output_affecting_columns(self):
		for expected in (
			"item_xor32",
			"item_xor32c",
			"item_sum32",
			"item_sum32c",
			"`item_name`",
			"`item_group`",
			"`stock_uom`",
			"`has_serial_no`",
		):
			self.assertIn(expected, self.stock_balance)

	def test_metadata_reads_are_inside_repeatable_read_transaction(self):
		fn_start = self.stock_balance.index("async fn execute_stock_balance(")
		fn_body = self.stock_balance[fn_start:]
		pos_tx = fn_body.index("let mut tx = begin_repeatable_read_ro(pool).await?")
		for call in (
			"company_currency_on_conn(&mut *tx",
			"load_numeric_settings_on_conn(&mut *tx",
			"warehouse_range_on_conn(&mut *tx",
			"warehouse_descendants_on_conn(&mut *tx",
			"site_now_on_conn(&mut *tx",
			"closing_entry_on_conn(&mut *tx",
		):
			self.assertGreater(fn_body.index(call), pos_tx)

	def test_ksb2_format_has_header_payload_and_lz4_integrity(self):
		for expected in (
			"pub const STOCK_SNAPSHOT_SCHEMA_VERSION: u32 = 2",
			"compute_header_sha256",
			"payload_sha256",
			"content_checksum(true)",
			"block_checksums(true)",
			"if compute_header_sha256(&magic, &len_bytes, &header_bytes) != stored_header_sha256",
			"if actual_payload_sha256 != header.payload_sha256",
		):
			self.assertIn(expected, self.stock_snapshot)


if __name__ == "__main__":
	unittest.main()
