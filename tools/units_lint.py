"""Prototype dimensional-analysis lint for ERPNext-style money and quantity fields.

This is intentionally standalone and heuristic. It infers dimensions from field and
variable names, propagates them through arithmetic, and reports suspicious additions,
assignments, comparisons, dictionary writes, returns, and precision choices. It is not
wired into fast-check.
"""

from __future__ import annotations

import argparse
import ast
import re
import sys
from dataclasses import dataclass
from pathlib import Path


@dataclass(frozen=True)
class Dim:
	"""A product-of-powers dimension. Factor exponents are integers."""

	factors: tuple[tuple[str, int], ...] = ()

	@staticmethod
	def make(parts: dict[str, int]) -> Dim:
		return Dim(tuple(sorted((factor, power) for factor, power in parts.items() if power)))

	def mul(self, other: Dim) -> Dim:
		parts = dict(self.factors)
		for factor, power in other.factors:
			parts[factor] = parts.get(factor, 0) + power
		return Dim.make(parts)

	def div(self, other: Dim) -> Dim:
		parts = dict(self.factors)
		for factor, power in other.factors:
			parts[factor] = parts.get(factor, 0) - power
		return Dim.make(parts)


DIMLESS = Dim()
MONEY_ANY = Dim.make({"money:any": 1})
MONEY_BASE = Dim.make({"money:base": 1})
MONEY_TXN = Dim.make({"money:txn": 1})
QTY = Dim.make({"qty": 1})
STOCK_QTY = Dim.make({"stockqty": 1})
PERCENTAGE = Dim.make({"percentage": 1})
UOM_CONVERSION_FACTOR = STOCK_QTY.div(QTY)
CURRENCY_CONVERSION_RATE = MONEY_BASE.div(MONEY_TXN)
RATE_ANY = MONEY_ANY.div(QTY)
BASE_RATE_PER_QTY = MONEY_BASE.div(QTY)
STOCK_RATE_BASE = MONEY_BASE.div(STOCK_QTY)

_FACTOR_LABELS = {
	"money:any": "Money[?]",
	"money:base": "Money[base]",
	"money:txn": "Money[txn]",
	"qty": "Qty",
	"stockqty": "StockQty",
	"percentage": "Percentage",
}


def format_dim(dim: Dim | None) -> str:
	if dim is None:
		return "<unknown>"
	if not dim.factors:
		return "1"
	numerator = []
	denominator = []
	for factor, power in dim.factors:
		label = _FACTOR_LABELS.get(factor, factor)
		if power > 0:
			numerator.append(label if power == 1 else f"{label}^{power}")
		else:
			denominator.append(label if power == -1 else f"{label}^{-power}")
	if not numerator:
		numerator.append("1")
	result = "*".join(numerator)
	if denominator:
		result += "/" + "*".join(denominator)
	return result


@dataclass(frozen=True)
class Value:
	dim: Dim | None
	flexible_constant: bool = False


UNKNOWN = Value(None)
DIMLESS_VALUE = Value(DIMLESS)


def _money_factors(dim: Dim) -> tuple[tuple[str, int], ...]:
	return tuple((factor, power) for factor, power in dim.factors if factor.startswith("money:"))


def _shape(dim: Dim) -> tuple[tuple[str, int], ...]:
	return tuple(
		("money" if factor.startswith("money:") else factor, power) for factor, power in dim.factors
	)


def _replace_money_factor(dim: Dim, old: str, new: str) -> Dim:
	return Dim.make({new if factor == old else factor: power for factor, power in dim.factors})


def unify_dimensions(left: Dim, right: Dim) -> Dim | None:
	"""Return a common dimension, treating unspecified money as a wildcard."""
	if left == right:
		return left
	if _shape(left) != _shape(right):
		return None
	left_money = _money_factors(left)
	right_money = _money_factors(right)
	if len(left_money) != 1 or len(right_money) != 1:
		return None
	(left_factor, left_power), = left_money
	(right_factor, right_power), = right_money
	if left_power != right_power:
		return None
	if left_factor == right_factor:
		return left
	if left_factor == "money:any":
		return _replace_money_factor(left, left_factor, right_factor)
	if right_factor == "money:any":
		return _replace_money_factor(right, right_factor, left_factor)
	return None


def _is_flexible_dimensionless(value: Value) -> bool:
	return value.flexible_constant and value.dim == DIMLESS


def merge_additive(left: Value, right: Value) -> tuple[Value, bool]:
	"""Merge operands of + or -. The boolean is true for a hard mismatch."""
	if _is_flexible_dimensionless(left):
		return right, False
	if _is_flexible_dimensionless(right):
		return left, False
	if left.dim is None:
		return Value(right.dim), False
	if right.dim is None:
		return Value(left.dim), False
	unified = unify_dimensions(left.dim, right.dim)
	if unified is not None:
		return Value(unified), False
	return UNKNOWN, True


def coerce_to_expected(expected: Dim, value: Value) -> tuple[Value, bool]:
	"""Coerce an inferred value to a target dimension, if dimensionally compatible."""
	if value.dim is None:
		return Value(expected), False
	if _is_flexible_dimensionless(value):
		return Value(expected), False
	unified = unify_dimensions(expected, value.dim)
	if unified is not None:
		return Value(unified), False
	return Value(expected), True


def _normalize_key(raw: object) -> str:
	return re.sub(r"_+", "_", re.sub(r"[^0-9a-zA-Z]+", "_", str(raw or "").lower())).strip("_")


_BASE_MONEY_EXACT = {
	"base_amount",
	"base_net_amount",
	"selling_amount",
	"buying_amount",
	"gross_profit",
	"stock_value",
	"stock_value_difference",
	"total_incoming_value",
	"incoming_amount",
	"base_paid_amount",
	"base_rounded_total",
	"base_grand_total",
	"base_change_amount",
	"total_base_amount",
	"total_buying_amount",
	"previous_stock_value",
}
_TXN_MONEY_EXACT = {
	"paid_amount",
	"payment_amount",
	"payment_total",
	"payable_total",
	"grand_total",
	"rounded_total",
	"outstanding_amount",
	"change_amount",
	"write_off_amount",
	"loyalty_amount",
	"total_advance",
	"net_amount",
}
_STOCK_QTY_EXACT = {
	"stock_qty",
	"actual_qty",
	"transfer_qty",
	"reserved_qty",
	"delivered_qty",
	"allocated_stock_qty",
	"total_qty",
	"normal_qty",
	"unlinked_return_qty",
	"abs_qty_sum",
	"normal_abs_qty_sum",
	"unlinked_return_abs_qty_sum",
}
_STOCK_RATE_EXACT = {
	"valuation_rate",
	"incoming_rate",
	"buying_rate",
	"average_rate",
	"avg_selling_rate",
	"average_buying_rate",
	"last_purchase_rate",
	"standard_rate",
}


def dimension_for_name(raw: object) -> Dim | None:
	"""Infer a dimension from an ERPNext-style field or variable name."""
	text = str(raw or "").strip().strip("`")
	key = _normalize_key(text)
	if not key:
		return None
	if "%" in text or key.endswith("percent") or key.endswith("_pct"):
		return PERCENTAGE
	if key == "conversion_rate" or key.endswith("_conversion_rate"):
		return CURRENCY_CONVERSION_RATE
	if key == "conversion_factor" or key.endswith("_conversion_factor"):
		return UOM_CONVERSION_FACTOR
	if key in _STOCK_QTY_EXACT or key.endswith("_stock_qty"):
		return STOCK_QTY
	if key == "qty":
		return QTY
	if key in _BASE_MONEY_EXACT:
		return MONEY_BASE
	if key.startswith("base_") and ("amount" in key or key.endswith("total")):
		return MONEY_BASE
	if key.endswith(("_base_amount", "_buying_amount", "_selling_amount", "_stock_value")):
		return MONEY_BASE
	if key in _TXN_MONEY_EXACT:
		return MONEY_TXN
	if key == "amount" or key.endswith("_amount"):
		return MONEY_ANY
	if key in _STOCK_RATE_EXACT or key.endswith(
		("_valuation_rate", "_incoming_rate", "_buying_rate", "_average_rate", "_last_purchase_rate")
	):
		return STOCK_RATE_BASE
	if key == "base_rate":
		return BASE_RATE_PER_QTY
	if key == "rate" or key.endswith("_rate"):
		return RATE_ANY
	return None


def dimension_for_function_return(name: str) -> Dim | None:
	key = _normalize_key(name)
	if "buying_amount" in key:
		return MONEY_BASE
	if key.endswith("valuation_rate") or "average_buying_rate" in key:
		return STOCK_RATE_BASE
	return None


@dataclass(frozen=True)
class UnitViolation:
	path: str
	line: int
	rule: str
	message: str

	def format(self) -> str:
		return f"{self.path}:{self.line}: {self.rule}: {self.message}"


class _Scope:
	def __init__(self) -> None:
		self.values: dict[str, Value] = {}
		self.containers: dict[str, Value] = {}


class UnitAnalyzer(ast.NodeVisitor):
	def __init__(self, path: str) -> None:
		self.path = path
		self.violations: list[UnitViolation] = []
		self._seen: set[tuple[int, str, str]] = set()
		self._scopes = [_Scope()]
		self._return_expectations: list[Dim | None] = []

	def add_violation(self, node: ast.AST, rule: str, message: str) -> None:
		line = getattr(node, "lineno", 0)
		key = (line, rule, message)
		if key in self._seen:
			return
		self._seen.add(key)
		self.violations.append(UnitViolation(self.path, line, rule, message))

	@property
	def scope(self) -> _Scope:
		return self._scopes[-1]

	def lookup(self, key: str) -> Value:
		for scope in reversed(self._scopes):
			if key in scope.values:
				return scope.values[key]
		return UNKNOWN

	def lookup_container(self, key: str) -> Value:
		for scope in reversed(self._scopes):
			if key in scope.containers:
				return scope.containers[key]
		return UNKNOWN

	def expr_key(self, node: ast.AST) -> str | None:
		if isinstance(node, ast.Name):
			return node.id
		if isinstance(node, ast.Attribute):
			parent = self.expr_key(node.value)
			return f"{parent}.{node.attr}" if parent else node.attr
		if isinstance(node, ast.Subscript):
			parent = self.expr_key(node.value)
			return f"{parent}[]" if parent else None
		return None

	def root_name(self, node: ast.AST) -> str | None:
		while isinstance(node, (ast.Attribute, ast.Subscript)):
			node = node.value
		return node.id if isinstance(node, ast.Name) else None

	def static_subscript_key(self, node: ast.Subscript) -> str | None:
		slice_node = node.slice
		if isinstance(slice_node, ast.Constant) and isinstance(slice_node.value, str):
			return slice_node.value
		return None

	def target_dimension(self, target: ast.AST) -> Dim | None:
		if isinstance(target, ast.Name):
			return dimension_for_name(target.id)
		if isinstance(target, ast.Attribute):
			return dimension_for_name(target.attr)
		if isinstance(target, ast.Subscript):
			key = self.static_subscript_key(target)
			return dimension_for_name(key) if key is not None else None
		return None

	def numeric_constant(self, node: ast.AST) -> float | None:
		if isinstance(node, ast.Constant) and isinstance(node.value, int | float) and not isinstance(node.value, bool):
			return float(node.value)
		return None

	def infer(self, node: ast.AST | None) -> Value:
		if node is None:
			return UNKNOWN
		if isinstance(node, ast.Constant):
			if isinstance(node.value, int | float) and not isinstance(node.value, bool):
				return Value(DIMLESS, flexible_constant=True)
			return UNKNOWN
		if isinstance(node, ast.Name):
			return self.lookup(node.id) if self.lookup(node.id).dim is not None else Value(dimension_for_name(node.id))
		if isinstance(node, ast.Attribute):
			key = self.expr_key(node)
			if key:
				existing = self.lookup(key)
				if existing.dim is not None:
					return existing
			return Value(dimension_for_name(node.attr))
		if isinstance(node, ast.Subscript):
			key = self.static_subscript_key(node)
			if key is not None:
				return Value(dimension_for_name(key))
			root = self.root_name(node.value)
			if root:
				container_value = self.lookup_container(root)
				if container_value.dim is not None:
					return container_value
			expr_key = self.expr_key(node)
			return self.lookup(expr_key) if expr_key else UNKNOWN
		if isinstance(node, ast.BinOp):
			return self.infer_binop(node)
		if isinstance(node, ast.BoolOp):
			return self.infer_boolop(node)
		if isinstance(node, ast.UnaryOp):
			operand = self.infer(node.operand)
			return operand if isinstance(node.op, (ast.UAdd, ast.USub)) else UNKNOWN
		if isinstance(node, ast.Compare):
			return self.infer_compare(node)
		if isinstance(node, ast.IfExp):
			body = self.infer(node.body)
			orelse = self.infer(node.orelse)
			merged, _mismatch = merge_additive(body, orelse)
			return merged
		if isinstance(node, ast.Call):
			return self.infer_call(node)
		if isinstance(node, ast.Dict):
			return self.infer_dict(node)
		if isinstance(node, (ast.ListComp, ast.SetComp, ast.GeneratorExp)):
			return self.infer(node.elt)
		if isinstance(node, (ast.List, ast.Tuple, ast.Set)):
			values = [self.infer(elt) for elt in node.elts]
			known = next((value for value in values if value.dim is not None), UNKNOWN)
			return known
		if isinstance(node, ast.JoinedStr):
			for part in node.values:
				if isinstance(part, ast.FormattedValue):
					self.infer(part.value)
			return UNKNOWN
		if isinstance(node, ast.FormattedValue):
			return self.infer(node.value)
		if isinstance(node, ast.Await):
			return self.infer(node.value)
		if isinstance(node, ast.Starred):
			return self.infer(node.value)
		return UNKNOWN

	def infer_binop(self, node: ast.BinOp) -> Value:
		left = self.infer(node.left)
		right = self.infer(node.right)
		if isinstance(node.op, (ast.Add, ast.Sub)):
			merged, mismatch = merge_additive(left, right)
			if mismatch:
				self.add_violation(
					node,
					"unit-add-mismatch",
					f"cannot add/subtract {format_dim(left.dim)} and {format_dim(right.dim)}",
				)
			return merged
		if isinstance(node.op, ast.Mult):
			hundred_left = self.numeric_constant(node.left) == 100.0
			hundred_right = self.numeric_constant(node.right) == 100.0
			if (hundred_left and right.dim == DIMLESS) or (hundred_right and left.dim == DIMLESS):
				return Value(PERCENTAGE)
			if left.dim is None or right.dim is None:
				return UNKNOWN
			return Value(left.dim.mul(right.dim))
		if isinstance(node.op, ast.Div):
			if left.dim is None or right.dim is None:
				return UNKNOWN
			return Value(left.dim.div(right.dim))
		if isinstance(node.op, ast.Mod):
			return left
		if isinstance(node.op, ast.Pow):
			exponent = self.numeric_constant(node.right)
			if left.dim is not None and exponent is not None and exponent.is_integer():
				return Value(Dim.make({factor: power * int(exponent) for factor, power in left.dim.factors}))
		return UNKNOWN

	def infer_boolop(self, node: ast.BoolOp) -> Value:
		values = [self.infer(value) for value in node.values]
		if isinstance(node.op, ast.And):
			return DIMLESS_VALUE
		result = UNKNOWN
		for value in values:
			if _is_flexible_dimensionless(value) and result.dim is not None:
				continue
			if result.dim is None:
				result = value
				continue
			if value.dim is None or _is_flexible_dimensionless(value):
				continue
			unified = unify_dimensions(result.dim, value.dim)
			if unified is None:
				self.add_violation(
					node,
					"unit-merge-mismatch",
					f"conditional operands have incompatible units {format_dim(result.dim)} and {format_dim(value.dim)}",
				)
				return UNKNOWN
			result = Value(unified)
		return result

	def infer_compare(self, node: ast.Compare) -> Value:
		values = [self.infer(node.left), *(self.infer(comparator) for comparator in node.comparators)]
		for index, op in enumerate(node.ops):
			if isinstance(op, (ast.In, ast.NotIn, ast.Is, ast.IsNot)):
				continue
			left, right = values[index], values[index + 1]
			if left.dim is None or right.dim is None:
				continue
			if _is_flexible_dimensionless(left) or _is_flexible_dimensionless(right):
				continue
			if unify_dimensions(left.dim, right.dim) is None:
				self.add_violation(
					node,
					"unit-compare-mismatch",
					f"cannot compare {format_dim(left.dim)} with {format_dim(right.dim)}",
				)
		return DIMLESS_VALUE

	def _call_name(self, func: ast.AST) -> str:
		parts = []
		while isinstance(func, ast.Attribute):
			parts.append(func.attr)
			func = func.value
		if isinstance(func, ast.Name):
			parts.append(func.id)
		return ".".join(reversed(parts))

	def infer_call(self, node: ast.Call) -> Value:
		name = self._call_name(node.func)
		short_name = name.rsplit(".", 1)[-1]

		if isinstance(node.func, ast.Attribute) and node.func.attr in {"as_", "as"} and node.args:
			return self.infer(node.func.value)

		if isinstance(node.func, ast.Attribute) and node.func.attr == "get" and node.args:
			first = node.args[0]
			value = UNKNOWN
			if isinstance(first, ast.Constant) and isinstance(first.value, str):
				value = Value(dimension_for_name(first.value))
			else:
				root = self.root_name(node.func.value)
				if root:
					value = self.lookup_container(root)
			if len(node.args) > 1:
				default = self.infer(node.args[1])
				if value.dim is None:
					value = default
				elif not _is_flexible_dimensionless(default) and default.dim is not None:
					unified = unify_dimensions(value.dim, default.dim)
					value = Value(unified) if unified is not None else value
			return value

		if short_name == "getattr" and len(node.args) >= 2:
			if isinstance(node.args[1], ast.Constant) and isinstance(node.args[1].value, str):
				return Value(dimension_for_name(node.args[1].value))

		if short_name in {"flt", "float", "abs", "round", "int", "cint", "_decimal", "_dec", "_flt_value"}:
			value = self.infer(node.args[0]) if node.args else UNKNOWN
			if short_name == "flt" and len(node.args) > 1:
				self.check_rounding_precision(node, value, node.args[1])
			return value

		if short_name == "Decimal":
			if node.args and isinstance(node.args[0], ast.Constant) and isinstance(node.args[0].value, int | float):
				return Value(DIMLESS, flexible_constant=True)
			if node.args and isinstance(node.args[0], ast.Constant) and isinstance(node.args[0].value, str):
				try:
					float(node.args[0].value)
				except ValueError:
					return UNKNOWN
				return Value(DIMLESS, flexible_constant=True)
			return self.infer(node.args[0]) if node.args else UNKNOWN

		if short_name == "sum":
			return self.infer(node.args[0]) if node.args else UNKNOWN

		if short_name in {"min", "max"} and node.args:
			values = [self.infer(arg) for arg in node.args]
			result = values[0]
			for value in values[1:]:
				merged, mismatch = merge_additive(result, value)
				if mismatch:
					self.add_violation(
						node,
						"unit-add-mismatch",
						f"{short_name} arguments have incompatible units {format_dim(result.dim)} and {format_dim(value.dim)}",
					)
				result = merged
			return result

		if short_name == "len":
			return DIMLESS_VALUE

		for arg in node.args:
			self.infer(arg)
		for keyword in node.keywords:
			self.infer(keyword.value)
		return UNKNOWN

	def infer_dict(self, node: ast.Dict) -> Value:
		for key_node, value_node in zip(node.keys, node.values, strict=False):
			value = self.infer(value_node)
			if not isinstance(key_node, ast.Constant) or not isinstance(key_node.value, str):
				continue
			expected = dimension_for_name(key_node.value)
			if expected is None:
				continue
			_coerced, mismatch = coerce_to_expected(expected, value)
			if mismatch:
				self.add_violation(
					value_node,
					"unit-dict-mismatch",
					f"field {key_node.value!r} expects {format_dim(expected)} but value is {format_dim(value.dim)}",
				)
		return UNKNOWN

	def check_rounding_precision(self, node: ast.Call, value: Value, precision_node: ast.AST) -> None:
		precision_key = self.expr_key(precision_node)
		if precision_key is None and isinstance(precision_node, ast.Name):
			precision_key = precision_node.id
		precision = _normalize_key(precision_key)
		if value.dim is None:
			return
		is_money = len(value.dim.factors) == 1 and value.dim.factors[0][0].startswith("money:") and value.dim.factors[0][1] == 1
		is_quantity_like = any(factor in {"qty", "stockqty"} for factor, _power in value.dim.factors)
		is_percentage = value.dim == PERCENTAGE
		if "currency_precision" in precision and not is_money:
			self.add_violation(
				node,
				"unit-rounding-mismatch",
				f"currency_precision rounds {format_dim(value.dim)}",
			)
		elif "float_precision" in precision and is_money:
			self.add_violation(
				node,
				"unit-rounding-mismatch",
				f"float_precision rounds {format_dim(value.dim)}",
			)
		elif "currency_precision" in precision and (is_quantity_like or is_percentage):
			self.add_violation(
				node,
				"unit-rounding-mismatch",
				f"currency_precision rounds {format_dim(value.dim)}",
			)

	def assign_target(self, target: ast.AST, value: Value, node: ast.AST) -> None:
		if isinstance(target, (ast.Tuple, ast.List)):
			if isinstance(value, tuple):
				return
			for element in target.elts:
				self.assign_target(element, UNKNOWN, node)
			return
		expected = self.target_dimension(target)
		stored = value
		if expected is not None:
			stored, mismatch = coerce_to_expected(expected, value)
			if mismatch:
				self.add_violation(
					node,
					"unit-assign-mismatch",
					f"target expects {format_dim(expected)} but expression is {format_dim(value.dim)}",
				)
		key = self.expr_key(target)
		if key:
			self.scope.values[key] = stored
		if isinstance(target, ast.Subscript):
			root = self.root_name(target.value)
			if root and self.static_subscript_key(target) is None:
				self.scope.containers[root] = stored

	def visit_Assign(self, node: ast.Assign) -> None:
		value = self.infer(node.value)
		for target in node.targets:
			self.assign_target(target, value, node)

	def visit_AnnAssign(self, node: ast.AnnAssign) -> None:
		value = self.infer(node.value) if node.value is not None else UNKNOWN
		self.assign_target(node.target, value, node)

	def visit_AugAssign(self, node: ast.AugAssign) -> None:
		left = self.infer(node.target)
		right = self.infer(node.value)
		if isinstance(node.op, (ast.Add, ast.Sub)):
			merged, mismatch = merge_additive(left, right)
			if mismatch:
				self.add_violation(
					node,
					"unit-add-mismatch",
					f"cannot add/subtract {format_dim(left.dim)} and {format_dim(right.dim)}",
				)
			self.assign_target(node.target, merged, node)
		elif isinstance(node.op, ast.Mult):
			if left.dim is not None and right.dim is not None:
				self.assign_target(node.target, Value(left.dim.mul(right.dim)), node)
		else:
			self.infer(node.value)

	def visit_FunctionDef(self, node: ast.FunctionDef) -> None:
		self._visit_function(node)

	def visit_AsyncFunctionDef(self, node: ast.AsyncFunctionDef) -> None:
		self._visit_function(node)

	def _visit_function(self, node: ast.FunctionDef | ast.AsyncFunctionDef) -> None:
		self._scopes.append(_Scope())
		self._return_expectations.append(dimension_for_function_return(node.name))
		try:
			arguments = [*node.args.posonlyargs, *node.args.args, *node.args.kwonlyargs]
			if node.args.vararg:
				arguments.append(node.args.vararg)
			if node.args.kwarg:
				arguments.append(node.args.kwarg)
			for argument in arguments:
				dim = dimension_for_name(argument.arg)
				if dim is not None:
					self.scope.values[argument.arg] = Value(dim)
			for statement in node.body:
				self.visit(statement)
		finally:
			self._return_expectations.pop()
			self._scopes.pop()

	def visit_Return(self, node: ast.Return) -> None:
		value = self.infer(node.value)
		if not self._return_expectations:
			return
		expected = self._return_expectations[-1]
		if expected is None:
			return
		_coerced, mismatch = coerce_to_expected(expected, value)
		if mismatch:
			self.add_violation(
				node,
				"unit-return-mismatch",
				f"function should return {format_dim(expected)} but expression is {format_dim(value.dim)}",
			)

	def visit_Expr(self, node: ast.Expr) -> None:
		self.infer(node.value)

	def visit_If(self, node: ast.If) -> None:
		self.infer(node.test)
		for statement in node.body:
			self.visit(statement)
		for statement in node.orelse:
			self.visit(statement)

	def visit_While(self, node: ast.While) -> None:
		self.infer(node.test)
		for statement in node.body:
			self.visit(statement)
		for statement in node.orelse:
			self.visit(statement)

	def visit_For(self, node: ast.For) -> None:
		self.infer(node.iter)
		self.assign_target(node.target, UNKNOWN, node)
		for statement in node.body:
			self.visit(statement)
		for statement in node.orelse:
			self.visit(statement)

	def visit_With(self, node: ast.With) -> None:
		for item in node.items:
			self.infer(item.context_expr)
		for statement in node.body:
			self.visit(statement)

	def visit_Assert(self, node: ast.Assert) -> None:
		self.infer(node.test)
		self.infer(node.msg)

	def visit_Raise(self, node: ast.Raise) -> None:
		self.infer(node.exc)
		self.infer(node.cause)


def scan_source(source: str, path: str = "<memory>") -> list[UnitViolation]:
	tree = ast.parse(source, filename=path)
	analyzer = UnitAnalyzer(path)
	analyzer.visit(tree)
	return analyzer.violations


def scan_file(path: Path, display_path: str | None = None) -> list[UnitViolation]:
	return scan_source(path.read_text(encoding="utf-8"), display_path or path.as_posix())


def iter_python_files(paths: list[Path]) -> list[Path]:
	files: set[Path] = set()
	for path in paths:
		if path.is_file() and path.suffix == ".py":
			files.add(path)
		elif path.is_dir():
			for child in path.rglob("*.py"):
				if "__pycache__" not in child.parts:
					files.add(child)
	return sorted(files)


def default_scan_roots(root: Path) -> list[Path]:
	app = root / "apps/khitmee_ops/khitmee_ops"
	return [
		app / "api",
		app / "profit_summary",
		app / "khitmee_ops/report/fast_gross_profit",
	]


def main(argv: list[str] | None = None) -> int:
	parser = argparse.ArgumentParser(description=__doc__)
	parser.add_argument("paths", nargs="*", type=Path, help="Python files or directories; defaults to Khitmee money/quantity paths")
	args = parser.parse_args(argv)
	roots = args.paths or [path for path in default_scan_roots(Path.cwd()) if path.exists()]
	files = iter_python_files(roots)
	violations: list[UnitViolation] = []
	cwd = Path.cwd()
	for path in files:
		try:
			display_path = path.relative_to(cwd).as_posix()
		except ValueError:
			display_path = path.as_posix()
		violations.extend(scan_file(path, display_path))
	for violation in violations:
		print(violation.format())
	print(f"units-lint: {len(violations)} finding(s) in {len(files)} file(s)")
	return 1 if violations else 0


if __name__ == "__main__":
	sys.exit(main())
