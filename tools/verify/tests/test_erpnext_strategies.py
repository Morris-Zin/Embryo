from __future__ import annotations

import sys
import unittest
from datetime import time
from decimal import Decimal
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from hypothesis import HealthCheck, given, seed, settings
from hypothesis import strategies as st

from verify.packs.erpnext.protocol import Cancel, Operation, Receipt, Return, Sale
from verify.packs.erpnext.strategies import (
	BACKDATED,
	CANCEL,
	COVERAGE_CLASSES,
	DAY_BOUNDARY,
	FULL_RETURN,
	MULTI_LINE,
	PARTIAL_RETURN,
	PRECISION_EDGE,
	SALE,
	VALUATION_CHANGE,
	operations,
	receipt,
	return_of,
	sale,
)

ZERO = Decimal(0)
CENT = Decimal("0.01")
BOUNDARY_TIMES = (time(0, 0, 0), time(23, 59, 59))
EXPECTED_CONSTANTS = frozenset(
	{
		"sale",
		"multi_line",
		"partial_return",
		"full_return",
		"cancel",
		"backdated",
		"valuation_change",
		"day_boundary",
		"precision_edge",
	}
)


def _precision_edge(amount: Decimal) -> bool:
	return amount != amount.quantize(CENT)


def _line_quantities(lines) -> dict[str, Decimal]:
	quantities: dict[str, Decimal] = {}
	for line in lines:
		quantities[line.item_code] = quantities.get(line.item_code, ZERO) + line.qty
	return quantities


def assert_valid_sequence(case: unittest.TestCase, generated: tuple[tuple[Operation, ...], frozenset[str]]) -> None:
	ops, classes = generated
	case.assertIsInstance(ops, tuple)
	case.assertIsInstance(classes, frozenset)
	case.assertLessEqual(classes, COVERAGE_CLASSES)

	stock: dict[tuple[str, str], Decimal] = {}
	sales: dict[str, Sale] = {}
	receipts: dict[str, Receipt] = {}
	returns: dict[str, Return] = {}
	returned: dict[str, dict[str, Decimal]] = {}
	cancelled: set[str] = set()
	receipt_rates: dict[tuple[str, str], Decimal] = {}
	latest_posting = None
	observed = set()

	for op in ops:
		posting = getattr(op, "posting", None)
		if posting is not None:
			if posting.microsecond == 0 and posting.time() in BOUNDARY_TIMES:
				observed.add(DAY_BOUNDARY)
			if latest_posting is not None and posting < latest_posting:
				observed.add(BACKDATED)
			if latest_posting is None or posting > latest_posting:
				latest_posting = posting

		if isinstance(op, Receipt):
			case.assertNotIn(op.ref, receipts)
			case.assertIsInstance(op.qty, Decimal)
			case.assertIsInstance(op.rate, Decimal)
			case.assertGreater(op.qty, ZERO)
			case.assertGreater(op.rate, ZERO)
			if _precision_edge(op.rate):
				observed.add(PRECISION_EDGE)
			key = (op.item_code, op.warehouse)
			if key in receipt_rates and receipt_rates[key] != op.rate:
				observed.add(VALUATION_CHANGE)
			receipt_rates[key] = op.rate
			receipts[op.ref] = op
			stock[key] = stock.get(key, ZERO) + op.qty
			continue

		if isinstance(op, Sale):
			observed.add(SALE)
			if len(op.lines) > 1:
				observed.add(MULTI_LINE)
			case.assertNotIn(op.ref, sales)
			case.assertTrue(op.lines)
			line_items = set()
			for line in op.lines:
				case.assertNotIn((line.item_code, line.uom), line_items)
				line_items.add((line.item_code, line.uom))
				case.assertIsInstance(line.qty, Decimal)
				case.assertIsInstance(line.rate, Decimal)
				case.assertIsInstance(line.conversion_factor, Decimal)
				case.assertIsInstance(line.discount_amount, Decimal)
				case.assertGreater(line.qty, ZERO)
				case.assertGreater(line.rate, ZERO)
				case.assertGreater(line.conversion_factor, ZERO)
				case.assertGreaterEqual(line.discount_amount, ZERO)
				case.assertLessEqual(line.discount_amount, line.qty * line.rate)
				if _precision_edge(line.rate) or _precision_edge(line.discount_amount):
					observed.add(PRECISION_EDGE)
				key = (line.item_code, op.warehouse)
				required = line.qty * line.conversion_factor
				case.assertGreaterEqual(stock.get(key, ZERO), required)
				stock[key] = stock.get(key, ZERO) - required
			sales[op.ref] = op
			returned[op.ref] = {}
			continue

		if isinstance(op, Return):
			case.assertNotIn(op.ref, returns)
			case.assertIn(op.against_ref, sales)
			case.assertNotIn(op.against_ref, cancelled)
			case.assertTrue(op.lines)
			sale_op = sales[op.against_ref]
			sold = _line_quantities(sale_op.lines)
			returned_now: dict[str, Decimal] = {}
			for line in op.lines:
				case.assertIn(line.item_code, sold)
				case.assertIsInstance(line.qty, Decimal)
				case.assertIsInstance(line.rate, Decimal)
				case.assertIsInstance(line.conversion_factor, Decimal)
				case.assertIsInstance(line.discount_amount, Decimal)
				case.assertGreater(line.qty, ZERO)
				case.assertEqual(line.qty, line.qty.to_integral_value())
				if _precision_edge(line.rate) or _precision_edge(line.discount_amount):
					observed.add(PRECISION_EDGE)
				prior = returned[op.against_ref].get(line.item_code, ZERO)
				already_in_doc = returned_now.get(line.item_code, ZERO)
				case.assertLessEqual(prior + already_in_doc + line.qty, sold[line.item_code])
				returned_now[line.item_code] = already_in_doc + line.qty
				key = (line.item_code, sale_op.warehouse)
				stock[key] = stock.get(key, ZERO) + line.qty * line.conversion_factor
			for item_code, qty in returned_now.items():
				returned[op.against_ref][item_code] = returned[op.against_ref].get(item_code, ZERO) + qty
			full_document = returned_now == sold
			observed.add(FULL_RETURN if full_document else PARTIAL_RETURN)
			returns[op.ref] = op
			continue

		if isinstance(op, Cancel):
			observed.add(CANCEL)
			case.assertIn(op.ref, sales)
			case.assertNotIn(op.ref, cancelled)
			case.assertFalse(any(returned[op.ref].values()))
			cancelled.add(op.ref)
			sale_op = sales[op.ref]
			for line in sale_op.lines:
				key = (line.item_code, sale_op.warehouse)
				stock[key] = stock.get(key, ZERO) + line.qty * line.conversion_factor
			continue

		case.fail(f"unknown operation type: {type(op).__name__}")

	case.assertEqual(classes, frozenset(observed))


class ErpnextStrategyTests(unittest.TestCase):
	def test_coverage_constants_have_expected_names(self):
		self.assertEqual(COVERAGE_CLASSES, EXPECTED_CONSTANTS)
		self.assertEqual(SALE, "sale")
		self.assertEqual(MULTI_LINE, "multi_line")
		self.assertEqual(PARTIAL_RETURN, "partial_return")
		self.assertEqual(FULL_RETURN, "full_return")
		self.assertEqual(CANCEL, "cancel")
		self.assertEqual(BACKDATED, "backdated")
		self.assertEqual(VALUATION_CHANGE, "valuation_change")
		self.assertEqual(DAY_BOUNDARY, "day_boundary")
		self.assertEqual(PRECISION_EDGE, "precision_edge")

	def test_helper_strategies_emit_operations_and_classes(self):
		def check(data):
			sale_op, sale_classes = data.draw(sale(min_lines=2, max_lines=2))
			self.assertIsInstance(sale_op, Sale)
			self.assertLessEqual({SALE, MULTI_LINE}, sale_classes)
			self.assertLessEqual(sale_classes, COVERAGE_CLASSES)

			receipt_op, receipt_classes = data.draw(receipt())
			self.assertIsInstance(receipt_op, Receipt)
			self.assertLessEqual(receipt_classes, COVERAGE_CLASSES)
			self.assertNotIn(VALUATION_CHANGE, receipt_classes)

			partial_op, partial_classes = data.draw(return_of(sale_op, full=False))
			self.assertIsInstance(partial_op, Return)
			self.assertEqual(partial_op.against_ref, sale_op.ref)
			self.assertIn(PARTIAL_RETURN, partial_classes)
			partial_qty = _line_quantities(partial_op.lines)
			sold_qty = _line_quantities(sale_op.lines)
			for item_code, qty in partial_qty.items():
				self.assertLessEqual(qty, sold_qty[item_code])
			self.assertNotEqual(partial_qty, sold_qty)

			full_op, full_classes = data.draw(return_of(sale_op, full=True))
			self.assertEqual(full_op.lines, sale_op.lines)
			self.assertIn(FULL_RETURN, full_classes)

		test = seed(20261201)(
			settings(max_examples=3, deadline=None, database=None, derandomize=False)(given(st.data())(check))
		)
		test()

	def test_generated_operations_are_valid_and_cover_every_class_over_50_examples(self):
		seen = set()
		examples = 0

		def check(generated):
			nonlocal examples
			examples += 1
			assert_valid_sequence(self, generated)
			seen.update(generated[1])

		test = seed(20261201)(
			settings(
				max_examples=50,
				deadline=None,
				database=None,
				derandomize=False,
				suppress_health_check=[HealthCheck.too_slow],
			)(given(operations())(check))
		)
		test()
		self.assertEqual(examples, 50)
		self.assertEqual(seen, COVERAGE_CLASSES)


if __name__ == "__main__":
	unittest.main()
