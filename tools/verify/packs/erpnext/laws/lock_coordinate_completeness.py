"""Stock ledger coordinates must be covered by the production bin planners.

The oracle emits the expected ledger movements of already resolved vouchers.
Native warehouse resolution, the SQL-backed counter-sale bundle lookup, and
physical lock acquisition still need a live bench.
"""

from __future__ import annotations

import ast
from decimal import Decimal
from functools import cache
from pathlib import Path

from hypothesis import strategies as st

from verify.kernel.context import LawContext
from verify.kernel.model import KernelError, LawKind
from verify.kernel.registry import Registry

LAW_ID = "erpnext.lock_coordinate_completeness"
_SOURCE = Path(__file__).resolve().parents[5] / "apps/khitmee_ops/khitmee_ops/api/stock_locks.py"
_PURE_FUNCTIONS = {"document_bin_pairs", "transfer_bin_pairs", "ordered_bin_pairs", "_doc_rows", "_field"}
_COVERAGE = {"converted_sale", "converted_return", "packed_components", "transfer_both_legs"}


@cache
def _coordinate_functions():
	# The module imports Frappe at its top level. Load the unmodified pure function
	# definitions in isolation, without running module initialization or faking DB calls.
	filename = str(_SOURCE)
	tree = ast.parse(_SOURCE.read_text(encoding="utf-8"), filename=filename)
	definitions = [node for node in tree.body if isinstance(node, ast.FunctionDef) and node.name in _PURE_FUNCTIONS]
	if len(definitions) != len(_PURE_FUNCTIONS):
		raise KernelError("stock lock coordinate functions changed; review the offline adapter")
	namespace = {}
	exec(compile(ast.Module(body=definitions, type_ignores=[]), filename, "exec"), namespace)
	return namespace


class StockCoordinateWorld:
	def reset(self) -> None:
		return None

	def snapshot(self) -> None:
		return None

	def document_pairs(self, doc):
		return _coordinate_functions()["document_bin_pairs"](doc)

	def transfer_pairs(self, source, target, rows):
		return _coordinate_functions()["transfer_bin_pairs"](source, target, rows)


class SourceOnlyTransferWorld(StockCoordinateWorld):
	"""Defect: the counter transfer planner omits its target leg."""

	def transfer_pairs(self, source, target, rows):
		return super().transfer_pairs(source, None, rows)


@st.composite
def _voucher_inputs(draw):
	return {
		"items": draw(st.lists(st.integers(1, 12), min_size=2, max_size=5, unique=True)),
		"warehouses": draw(st.lists(st.integers(1, 12), min_size=3, max_size=3, unique=True)),
		"qty": draw(st.integers(1, 20)),
		"conversion_factor": draw(st.integers(2, 24)),
		"use_header_defaults": draw(st.booleans()),
	}


def _check_cover(ctx, label, planned, movements):
	touched = {(item, warehouse) for item, warehouse, stock_qty in movements if stock_qty != 0}
	missing = sorted(touched - set(planned))
	ctx.check(not missing, f"{label} is missing stock ledger coordinates {missing!r}")


def lock_coordinate_completeness(ctx: LawContext) -> None:
	case = ctx.draw(_voucher_inputs())
	codes = [f"ITEM-{item}" for item in case["items"]]
	source, target, component_warehouse = (f"WH-{warehouse}" for warehouse in case["warehouses"])
	qty = Decimal(case["qty"])
	factor = Decimal(case["conversion_factor"])
	stock_qty = qty * factor
	defaults = case["use_header_defaults"]
	rows = [{"item_code": code, "qty": qty, "uom": "Box", "conversion_factor": factor} for code in codes]

	for label, direction in (("converted_sale", -1), ("converted_return", 1)):
		invoice = {
			"doctype": "Sales Invoice",
			"update_stock": 1,
			"is_return": int(direction == 1),
			"set_warehouse": source,
			"items": [dict(row, qty=-direction * qty, warehouse=None if defaults else source) for row in rows],
			"packed_items": [{"item_code": "COMPONENT", "warehouse": component_warehouse, "qty": -direction * qty}],
		}
		movements = [(code, source, direction * stock_qty) for code in codes]
		movements.append(("COMPONENT", component_warehouse, direction * qty))
		_check_cover(ctx, label, ctx.world.document_pairs(invoice), movements)
		ctx.cover(label)
		ctx.cover("packed_components")

	transfer = {
		"doctype": "Stock Entry",
		"from_warehouse": source,
		"to_warehouse": target,
		"items": [
			dict(row, s_warehouse=None if defaults else source, t_warehouse=None if defaults else target)
			for row in rows
		],
	}
	movements = [(code, source, -stock_qty) for code in codes] + [(code, target, stock_qty) for code in codes]
	_check_cover(ctx, "Stock Entry planner", ctx.world.document_pairs(transfer), movements)
	_check_cover(ctx, "counter transfer planner", ctx.world.transfer_pairs(source, target, rows), movements)
	ctx.cover("transfer_both_legs")


def register(registry: Registry) -> None:
	registry.register_world("erpnext.stock_coordinates.real", StockCoordinateWorld)
	registry.register_world("erpnext.stock_coordinates.source_only_transfer", SourceOnlyTransferWorld)
	registry.law(
		LAW_ID,
		LawKind.INVARIANT,
		world="erpnext.stock_coordinates.real",
		required_classes=_COVERAGE,
		description="production coordinate planners cover modeled stock ledger legs of resolved vouchers",
	)(lock_coordinate_completeness)
