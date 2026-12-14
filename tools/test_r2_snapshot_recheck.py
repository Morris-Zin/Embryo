#!/usr/bin/env python3
"""Offline contract tests for the R2 adversarial snapshot recheck harness."""

from __future__ import annotations

import inspect
import math
from fractions import Fraction
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import r2_snapshot_recheck as r2


class TestR2SnapshotRecheckHarness(unittest.TestCase):
	def test_shop1_scope_prefix_matches_live_snapshot_naming(self):
		self.assertEqual(
			r2.scope_prefix("Khit Me Distribution", ["Shop 1 - KMD"]),
			"42c7f300ce6f_a10353ed1806",
		)


	def test_commercial_boundary_seed_is_two_ulp_below_the_tie(self):
		rate = float(r2.GP_SALE_RATE)
		cost = float(r2.GP_ROUNDING_RATE)
		gross = round(rate - cost, 3)
		value = (gross / abs(rate)) * 100.0
		exact = Fraction(*value.as_integer_ratio()) * 1000
		floor = exact.numerator // exact.denominator
		boundary = Fraction(floor, 1) + Fraction(1, 2)
		ulp = Fraction(*math.ulp(value).as_integer_ratio()) * 1000
		distance = float((boundary - exact) / ulp)
		self.assertGreater(distance, 1.9)
		self.assertLess(distance, 2.1)
		self.assertEqual(round(value + math.ulp(value), 3), r2.GP_BOUNDARY_PCT)

	def test_cross_company_scope_prefix_is_distinct(self):
		self.assertNotEqual(
			r2.scope_prefix("R2 Cross Company", ["R2 Cross Store - RCX"]),
			r2.scope_prefix("Khit Me Distribution", ["Shop 1 - KMD"]),
		)
		self.assertEqual(
			r2.snapshot_file_for(
				r2.Path("/tmp/snapshots"),
				"R2 Cross Company",
				["R2 Cross Store - RCX"],
				"2026-11-25",
			).name,
			"6d9b615d230a_58287fe75628_2026-11-25.ksb",
		)

	def test_commercial_gross_profit_matrix_covers_grouping_and_returns(self):
		shapes = r2.gp_shapes()
		self.assertEqual(len(shapes), 4)
		self.assertEqual(
			{(shape[2]["group_by"], shape[2]["include_returned_invoices"]) for shape in shapes},
			{("Warehouse", 0), ("Warehouse", 1), ("Monthly", 0), ("Monthly", 1)},
		)
		self.assertTrue(all(shape[1] == "Fast Gross Profit" for shape in shapes))
		self.assertTrue(all(shape[2]["warehouse"] == r2.GP_ROUNDING_WAREHOUSE for shape in shapes))

	def test_extracts_gross_profit_percentages_from_query_report_payload(self):
		payload = (
			b'{"message":{"columns":[{"fieldname":"warehouse"},{"fieldname":"gross_profit_%"}],'
			b'"result":[["R2 Rounding Store - KMD",67.102],["Total",67.102]]}}'
		)
		self.assertEqual(r2.extract_gp_percentages(payload), [67.102, 67.102])


	def test_boundary_attack_advances_time_before_backdating_with_iana_zone(self):
		source = inspect.getsource(r2.attack_boundary_d_plus_one)
		self.assertLess(source.index("advance_timezone_past"), source.index("insert_boundary_entry"))
		advance_source = inspect.getsource(r2.advance_timezone_past)
		self.assertIn("Pacific/Kiritimati", advance_source)
		self.assertIn("ZoneInfo", advance_source)
		self.assertNotIn('"+14:00"', advance_source)

	def test_summary_flags_rust_mismatch_as_failure(self):
		summary = r2.summarize_comparison_rows(
			{
				"case": {
					"comparisons": [
						{"shape": "rust_bad", "handler": "rust", "byte_identical_masked": False},
						{"shape": "fallback_bad", "handler": "fallback", "byte_identical_masked": False},
					]
				}
			}
		)
		self.assertEqual(summary["rust_mismatches"], ["rust_bad"])
		self.assertEqual(summary["byte_identical"], 0)


if __name__ == "__main__":
	unittest.main()
