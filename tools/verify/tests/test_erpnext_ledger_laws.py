from __future__ import annotations

import sys
import unittest
from dataclasses import replace
from datetime import datetime
from decimal import Decimal
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from verify.kernel.model import LawKind
from verify.kernel.registry import Registry
from verify.packs.erpnext import strategies
from verify.packs.erpnext.laws import cancel_inverse, double_entry, stock_conservation, stock_gl_match
from verify.packs.erpnext.protocol import Cancel, Receipt, Return, Sale, SaleLine
from verify.packs.erpnext.world_ledger_faults import MissingReceiptStockWorld, MissingSaleGLWorld
from verify.packs.erpnext.world_model import FloatValuationWorld, ModelWorld, StockLeakOnReturnWorld, UnbalancedGLWorld


def _posting(day: int) -> datetime:
	return datetime(2026, 1, day, 10)


_PAIR = SaleLine("A", Decimal(2), Decimal("5.005"), uom="Pair", conversion_factor=Decimal(2))
_SINGLE = SaleLine("B", Decimal(1), Decimal(5))
_OPS = (
	Receipt("R1", "W1", _posting(1), "A", Decimal(8), Decimal("2.005")),
	Receipt("R2", "W1", _posting(2), "A", Decimal(8), Decimal("3.005")),
	Receipt("R3", "W1", _posting(2), "B", Decimal(4), Decimal(2)),
	Receipt("R4", "W2", _posting(2), "A", Decimal(8), Decimal(4)),
	Sale("S1", "W1", _posting(3), (_PAIR, _SINGLE)),
	Sale("S2", "W1", _posting(3), (_PAIR,)),
	Return("RET1", "S1", _posting(4), (_PAIR, _SINGLE)),
	Return("RET2", "S2", _posting(4), (replace(_PAIR, qty=Decimal(1)),)),
	Sale("S3", "W2", _posting(5), (_PAIR,)),
	Receipt("R5", "W2", _posting(6), "B", Decimal(2), Decimal(3)),
	Cancel("S3"),
)
_CLASSES = frozenset(
	{
		strategies.SALE,
		strategies.MULTI_LINE,
		strategies.PARTIAL_RETURN,
		strategies.FULL_RETURN,
		strategies.CANCEL,
		strategies.PRECISION_EDGE,
		strategies.VALUATION_CHANGE,
	}
)
_REGISTRATIONS = (
	(double_entry, "double_entry", LawKind.INVARIANT, {strategies.SALE, strategies.MULTI_LINE}),
	(
		stock_conservation,
		"stock_conservation",
		LawKind.INVARIANT,
		{strategies.SALE, strategies.PARTIAL_RETURN, strategies.FULL_RETURN},
	),
	(
		stock_gl_match,
		"stock_gl_match",
		LawKind.INVARIANT,
		{strategies.PARTIAL_RETURN, strategies.FULL_RETURN, strategies.PRECISION_EDGE, strategies.VALUATION_CHANGE},
	),
	(cancel_inverse, "cancel_inverse", LawKind.INVERSE, {strategies.SALE, strategies.CANCEL}),
)


class _FixedContext:
	def __init__(self, test: unittest.TestCase, world: ModelWorld, operations=_OPS) -> None:
		self.test = test
		self.world = world
		self.operations = operations
		self.covered: set[str] = set()

	def draw(self, _strategy):
		return self.operations, _CLASSES

	def cover(self, cls: str) -> None:
		self.covered.add(cls)

	def check_equal(self, actual, expected, message: str) -> None:
		self.test.assertEqual(actual, expected, message)


class _IgnoresCancelWorld(ModelWorld):
	def apply(self, op):
		if isinstance(op, Cancel):
			return op.ref
		return super().apply(op)


class _RenamedVouchersWorld(ModelWorld):
	def apply(self, op):
		return f"DOC-{super().apply(op)}"

	def gl_entries(self):
		return tuple(replace(entry, voucher_ref=f"DOC-{entry.voucher_ref}") for entry in super().gl_entries())

	def stock_entries(self):
		return tuple(replace(entry, voucher_ref=f"DOC-{entry.voucher_ref}") for entry in super().stock_entries())


class ErpnextLedgerLawTests(unittest.TestCase):
	def test_registers_one_law_per_module(self):
		for module, name, kind, classes in _REGISTRATIONS:
			with self.subTest(law=name):
				registry = Registry()
				module.register(registry)
				(spec,) = registry.laws()
				self.assertEqual(spec.id, f"erpnext.{name}")
				self.assertIs(spec.kind, kind)
				self.assertEqual(spec.world, "erpnext.model")
				self.assertEqual(spec.required_classes, classes)
				self.assertIs(spec.func, getattr(module, name))

	def test_laws_pass_and_record_coverage_on_model_world(self):
		for module, name, _, classes in _REGISTRATIONS:
			with self.subTest(law=name):
				ctx = _FixedContext(self, ModelWorld())
				getattr(module, name)(ctx)
				self.assertEqual(ctx.covered, classes)
				self.assertEqual(ctx.world.stock_on_hand("B", "W2"), Decimal(2))

	def test_double_entry_detects_unbalanced_gl(self):
		with self.assertRaisesRegex(AssertionError, "voucher S1 debits must equal credits"):
			double_entry.double_entry(_FixedContext(self, UnbalancedGLWorld()))

	def test_double_entry_requires_observed_gl_for_posted_sales(self):
		with self.assertRaisesRegex(AssertionError, "active GL voucher references"):
			double_entry.double_entry(_FixedContext(self, MissingSaleGLWorld()))

	def test_completion_checks_use_document_names_returned_by_posting(self):
		double_entry.double_entry(_FixedContext(self, _RenamedVouchersWorld()))
		stock_conservation.stock_conservation(_FixedContext(self, _RenamedVouchersWorld()))

	def test_generated_labels_do_not_claim_coverage_of_unobserved_active_sales_or_returns(self):
		operations = tuple(op for op in _OPS if op.ref in {"R4", "S3"})
		for law in (double_entry.double_entry, stock_conservation.stock_conservation):
			with self.subTest(law=law.__name__):
				ctx = _FixedContext(self, ModelWorld(), operations=operations)
				law(ctx)
				self.assertEqual(ctx.covered, set())

	def test_stock_conservation_detects_return_leak(self):
		with self.assertRaisesRegex(AssertionError, "stock movements"):
			stock_conservation.stock_conservation(_FixedContext(self, StockLeakOnReturnWorld()))

	def test_stock_conservation_uses_submitted_movements_as_an_independent_expected_result(self):
		with self.assertRaisesRegex(AssertionError, "stock movements"):
			stock_conservation.stock_conservation(_FixedContext(self, MissingReceiptStockWorld()))

	def test_stock_gl_match_detects_return_leak(self):
		with self.assertRaisesRegex(AssertionError, "stock quantities for return RET1"):
			stock_gl_match.stock_gl_match(_FixedContext(self, StockLeakOnReturnWorld()))

	def test_stock_gl_match_detects_float_valuation(self):
		with self.assertRaisesRegex(AssertionError, "stock value for W1"):
			stock_gl_match.stock_gl_match(_FixedContext(self, FloatValuationWorld()))

	def test_cancel_inverse_detects_sale_left_posted(self):
		with self.assertRaisesRegex(AssertionError, "cancel S3 restores"):
			cancel_inverse.cancel_inverse(_FixedContext(self, _IgnoresCancelWorld()))
