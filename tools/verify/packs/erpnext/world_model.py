"""Offline in-memory reference world for the ERPNext/Khitmee pack.

The model is deliberately small, but keeps the load-bearing accounting semantics:
exact ``Decimal`` money, double-entry GL rows, moving-average stock valuation by
item and warehouse, immutable-ledger style cancellations, Clean Set A summary
storage, whole-invoice Set B replay, and recomputation of valuation-dirty days.
It has no Frappe dependency.
"""

from __future__ import annotations

from dataclasses import dataclass, replace
from datetime import datetime
from decimal import Decimal, InvalidOperation
from typing import Any

from verify.packs.erpnext.protocol import (
	Cancel,
	GLEntry,
	ProfitFilters,
	Receipt,
	Return,
	Sale,
	SaleLine,
	StockEntry,
)

ZERO = Decimal(0)
CURRENCY_PRECISION = Decimal("0.01")
ONE_HUNDRED = Decimal(100)
DEBTORS_ACCOUNT = "Debtors"
INCOME_ACCOUNT = "Income"
COGS_ACCOUNT = "Cost of Goods Sold"
CREDITORS_ACCOUNT = "Creditors"
STOCK_ACCOUNT_PREFIX = "Stock - "
MONTH_ABBREVIATIONS = ("Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec")


def stock_account(warehouse: str) -> str:
	return f"{STOCK_ACCOUNT_PREFIX}{warehouse}"


def _decimal(value: Any, field: str) -> Decimal:
	if isinstance(value, (bool, float)):
		raise TypeError(f"{field} must be exact decimal money or quantity, not {type(value).__name__}")
	try:
		amount = value if isinstance(value, Decimal) else Decimal(str(value))
	except (InvalidOperation, TypeError, ValueError) as exc:
		raise ValueError(f"{field} is not a valid decimal") from exc
	if not amount.is_finite():
		raise ValueError(f"{field} must be finite")
	return amount


def _positive_decimal(value: Any, field: str) -> Decimal:
	amount = _decimal(value, field)
	if amount <= ZERO:
		raise ValueError(f"{field} must be positive")
	return amount


def _non_negative_decimal(value: Any, field: str) -> Decimal:
	amount = _decimal(value, field)
	if amount < ZERO:
		raise ValueError(f"{field} must not be negative")
	return amount


def _posting_day(posting: datetime) -> str:
	return posting.date().isoformat()


def _stock_qty(line: SaleLine) -> Decimal:
	return line.qty * line.conversion_factor


def _line_amount(line: SaleLine) -> Decimal:
	return line.qty * line.rate - line.discount_amount


def _coerce_line(line: SaleLine, index: int) -> SaleLine:
	if not isinstance(line, SaleLine):
		raise TypeError(f"line {index} must be a SaleLine")
	if not isinstance(line.item_code, str) or not line.item_code:
		raise ValueError(f"line {index} item_code must be non-empty")
	if not isinstance(line.uom, str) or not line.uom:
		raise ValueError(f"line {index} uom must be non-empty")
	coerced = replace(
		line,
		qty=_positive_decimal(line.qty, f"line {index} qty"),
		rate=_non_negative_decimal(line.rate, f"line {index} rate"),
		conversion_factor=_positive_decimal(line.conversion_factor, f"line {index} conversion_factor"),
		discount_amount=_non_negative_decimal(line.discount_amount, f"line {index} discount_amount"),
	)
	if coerced.discount_amount > coerced.qty * coerced.rate:
		raise ValueError(f"line {index} discount exceeds its gross amount")
	return coerced


def _coerce_lines(lines: tuple[SaleLine, ...]) -> tuple[SaleLine, ...]:
	if not lines:
		raise ValueError("a sales voucher must contain at least one line")
	return tuple(_coerce_line(line, index) for index, line in enumerate(lines))


def _coerce_posting(posting: datetime) -> datetime:
	if not isinstance(posting, datetime):
		raise TypeError("posting must be a datetime")
	return posting


def _coerce_sale(op: Sale) -> Sale:
	return Sale(
		ref=_coerce_ref(op.ref),
		warehouse=_coerce_warehouse(op.warehouse),
		posting=_coerce_posting(op.posting),
		lines=_coerce_lines(op.lines),
	)


def _coerce_return(op: Return) -> Return:
	return Return(
		ref=_coerce_ref(op.ref),
		against_ref=_coerce_ref(op.against_ref),
		posting=_coerce_posting(op.posting),
		lines=_coerce_lines(op.lines),
	)


def _coerce_receipt(op: Receipt) -> Receipt:
	return Receipt(
		ref=_coerce_ref(op.ref),
		warehouse=_coerce_warehouse(op.warehouse),
		posting=_coerce_posting(op.posting),
		item_code=op.item_code,
		qty=_positive_decimal(op.qty, "receipt qty"),
		rate=_non_negative_decimal(op.rate, "receipt rate"),
	)


def _coerce_ref(ref: Any) -> str:
	if not isinstance(ref, str) or not ref:
		raise ValueError("voucher ref must be a non-empty string")
	return ref


def _coerce_warehouse(warehouse: Any) -> str:
	if not isinstance(warehouse, str) or not warehouse:
		raise ValueError("warehouse must be a non-empty string")
	return warehouse


def _new_stock_state() -> dict[str, Decimal]:
	return {"qty": ZERO, "value": ZERO, "rate": ZERO}


def _first_seen_key(is_return: int, return_against: str | None, posting: datetime) -> str:
	phase = 0 if is_return and return_against else 1
	time_text = posting.strftime("%H%M%S%f")[:12].ljust(12, "0")
	return f"{phase}|{_posting_day(posting)}|{time_text}"


def _month_label(posting_date: str) -> str:
	parsed = datetime.fromisoformat(posting_date).date()
	return f"{MONTH_ABBREVIATIONS[parsed.month - 1]} {parsed.year:04d}"


def _safe_divide(numerator: Decimal, denominator: Decimal) -> Decimal:
	return numerator / denominator if denominator else ZERO


@dataclass(frozen=True)
class _Voucher:
	kind: str
	ref: str
	warehouse: str
	posting: datetime
	lines: tuple[SaleLine, ...]
	sequence: int
	against_ref: str | None = None


class ModelWorld:
	"""In-memory implementation of the ERPNext world protocol.

	Simplifications are intentional and local to the model: one warehouse per
	invoice, no warehouse hierarchy, no taxes or payment terms, cancellation
	reversals use the original posting timestamp because ``Cancel`` carries no
	posting time, and dirty ranges are represented as the invoice days already
	known when a valuation-changing receipt arrives or is cancelled.
	"""

	def __init__(self, company: str = "Test Co") -> None:
		if not isinstance(company, str) or not company:
			raise ValueError("company must be a non-empty string")
		self.company = company
		self.reset()

	def reset(self) -> None:
		self._vouchers: dict[str, _Voucher] = {}
		self._cancelled: set[str] = set()
		self._cancelled_order: list[str] = []
		self._cancelled_gl: dict[str, tuple[GLEntry, ...]] = {}
		self._cancelled_stock: dict[str, tuple[StockEntry, ...]] = {}
		self._sequence = 0
		self._gl_entries: tuple[GLEntry, ...] = ()
		self._stock_entries: tuple[StockEntry, ...] = ()
		self._stock_states: dict[tuple[str, str], dict[str, Decimal]] = {}
		self._stock_account_balances: dict[str, Decimal] = {}
		self._line_costs: dict[tuple[str, int], Decimal] = {}
		self._contributions: tuple[dict[str, Any], ...] = ()
		self._summary_rows: tuple[dict[str, Any], ...] = ()
		self._direct_clean_rows: tuple[dict[str, Any], ...] = ()
		self._replay_candidates: dict[tuple[str, str], str] = {}
		self._dirty_days: set[str] = set()

	def snapshot(self) -> dict[str, Any]:
		return {
			"company": self.company,
			"vouchers": tuple(self._vouchers.values()),
			"cancelled": frozenset(self._cancelled),
			"gl_entries": self._gl_entries,
			"stock_entries": self._stock_entries,
			"stock_states": {key: dict(value) for key, value in self._stock_states.items()},
			"stock_account_balances": dict(self._stock_account_balances),
			"summary_rows": self._summary_rows,
			"replay_candidates": dict(self._replay_candidates),
			"dirty_days": frozenset(self._dirty_days),
		}

	def apply(self, op: Sale | Return | Cancel | Receipt) -> str:
		if isinstance(op, Sale):
			return self._apply_sale(_coerce_sale(op))
		if isinstance(op, Return):
			return self._apply_return(_coerce_return(op))
		if isinstance(op, Receipt):
			return self._apply_receipt(_coerce_receipt(op))
		if isinstance(op, Cancel):
			return self._apply_cancel(op)
		raise TypeError(f"unsupported operation {type(op).__name__}")

	def gl_entries(self) -> tuple[GLEntry, ...]:
		return self._gl_entries

	def stock_entries(self) -> tuple[StockEntry, ...]:
		return self._stock_entries

	def stock_on_hand(self, item_code: str, warehouse: str) -> Decimal:
		return self._stock_states.get((item_code, warehouse), _new_stock_state())["qty"]

	def stock_account_balance(self, warehouse: str) -> Decimal:
		return self._stock_account_balances.get(warehouse, ZERO)

	def summary_rows(self, from_date: str, to_date: str) -> tuple[dict[str, Any], ...]:
		return tuple(dict(row) for row in self._summary_rows if from_date <= row["posting_date"] <= to_date)

	def clean_set_a_contributions(self, from_date: str, to_date: str) -> tuple[dict[str, Any], ...]:
		return tuple(dict(row) for row in self._direct_clean_rows if from_date <= row["posting_date"] <= to_date)

	def profit_query(self, filters: ProfitFilters) -> tuple[dict[str, Any], ...]:
		if filters.company != self.company:
			return ()
		if filters.group_by not in {"Warehouse", "Monthly"}:
			return self._format_contributions(self._contributions_in_scope(filters), filters)

		groups: dict[str, dict[str, Decimal]] = {}
		dirty_days = {day for day in self._dirty_days if filters.from_date <= day <= filters.to_date}
		for stored in self._summary_rows:
			day = stored["posting_date"]
			if day in dirty_days or not self._stored_row_in_scope(stored, filters):
				continue
			for prefix in ("normal", "unlinked_return"):
				if not int(stored.get(f"{prefix}_has_rows") or 0):
					continue
				key = self._group_key(stored["warehouse"], day, filters.group_by)
				self._add_to_group(
					groups,
					key,
					stored[f"{prefix}_qty"],
					stored[f"{prefix}_base_amount"],
					stored[f"{prefix}_buying_amount"],
				)

		replay_ids = {
			invoice
			for (day, invoice), _reason in self._replay_candidates.items()
			if filters.from_date <= day <= filters.to_date
		}
		for row in self._contributions_in_scope(filters):
			day = row["posting_date"]
			if day not in dirty_days and row["sales_invoice"] not in replay_ids:
				continue
			key = self._group_key(row["warehouse"], day, filters.group_by)
			self._add_to_group(groups, key, row["qty"], row["base_amount"], row["buying_amount"])
		return self._format_groups(groups, filters)

	def oracle_profit(self, filters: ProfitFilters) -> tuple[dict[str, Any], ...]:
		if filters.company != self.company:
			return ()
		return self._format_contributions(self._contributions_in_scope(filters), filters)

	def _apply_sale(self, op: Sale) -> str:
		self._ensure_new_ref(op.ref)
		self._sequence += 1
		self._vouchers[op.ref] = _Voucher(
			kind="sale",
			ref=op.ref,
			warehouse=op.warehouse,
			posting=op.posting,
			lines=op.lines,
			sequence=self._sequence,
		)
		self._rebuild()
		return op.ref

	def _apply_return(self, op: Return) -> str:
		self._ensure_new_ref(op.ref)
		original = self._vouchers.get(op.against_ref)
		if original is None or original.kind != "sale" or original.ref in self._cancelled:
			raise ValueError(f"return references unknown active sale {op.against_ref}")
		self._validate_return_quantities(original, op.lines)
		self._sequence += 1
		self._vouchers[op.ref] = _Voucher(
			kind="return",
			ref=op.ref,
			warehouse=original.warehouse,
			posting=op.posting,
			lines=op.lines,
			sequence=self._sequence,
			against_ref=op.against_ref,
		)
		self._rebuild()
		return op.ref

	def _apply_receipt(self, op: Receipt) -> str:
		if not isinstance(op.item_code, str) or not op.item_code:
			raise ValueError("receipt item_code must be non-empty")
		self._ensure_new_ref(op.ref)
		self._mark_valuation_dirty(op.posting)
		line = SaleLine(item_code=op.item_code, qty=op.qty, rate=op.rate)
		self._sequence += 1
		self._vouchers[op.ref] = _Voucher(
			kind="receipt",
			ref=op.ref,
			warehouse=op.warehouse,
			posting=op.posting,
			lines=(line,),
			sequence=self._sequence,
		)
		self._rebuild()
		return op.ref

	def _apply_cancel(self, op: Cancel) -> str:
		ref = _coerce_ref(op.ref)
		voucher = self._vouchers.get(ref)
		if voucher is None:
			raise KeyError(f"unknown voucher ref {ref}")
		if ref in self._cancelled:
			raise ValueError(f"voucher {ref} is already cancelled")
		if voucher.kind == "sale" and self._active_returns_against(ref):
			raise ValueError(f"sale {ref} has active returns and cannot be cancelled")

		original_gl = tuple(replace(entry, is_cancelled=True) for entry in self._gl_entries if entry.voucher_ref == ref)
		reversal_gl = tuple(
			GLEntry(
				voucher_ref=entry.voucher_ref,
				account=entry.account,
				debit=entry.credit,
				credit=entry.debit,
				posting=entry.posting,
				is_cancelled=True,
			)
			for entry in original_gl
		)
		original_stock = tuple(replace(entry, is_cancelled=True) for entry in self._stock_entries if entry.voucher_ref == ref)
		reversal_stock = tuple(
			StockEntry(
				voucher_ref=entry.voucher_ref,
				item_code=entry.item_code,
				warehouse=entry.warehouse,
				actual_qty=-entry.actual_qty,
				stock_value_difference=-entry.stock_value_difference,
				posting=entry.posting,
				is_cancelled=True,
			)
			for entry in original_stock
		)
		self._cancelled_gl[ref] = (*original_gl, *reversal_gl)
		self._cancelled_stock[ref] = (*original_stock, *reversal_stock)
		self._cancelled.add(ref)
		self._cancelled_order.append(ref)
		if voucher.kind == "receipt":
			self._mark_valuation_dirty(voucher.posting)
		self._rebuild()
		return ref

	def _ensure_new_ref(self, ref: str) -> None:
		if ref in self._vouchers:
			raise ValueError(f"duplicate voucher ref {ref}")

	def _validate_return_quantities(self, original: _Voucher, return_lines: tuple[SaleLine, ...]) -> None:
		sold: dict[str, Decimal] = {}
		for line in original.lines:
			sold[line.item_code] = sold.get(line.item_code, ZERO) + _stock_qty(line)
		returned: dict[str, Decimal] = {}
		for voucher in self._vouchers.values():
			if voucher.kind != "return" or voucher.against_ref != original.ref or voucher.ref in self._cancelled:
				continue
			for line in voucher.lines:
				returned[line.item_code] = returned.get(line.item_code, ZERO) + _stock_qty(line)
		new_returns: dict[str, Decimal] = {}
		for line in return_lines:
			new_returns[line.item_code] = new_returns.get(line.item_code, ZERO) + _stock_qty(line)
		for item_code, qty in new_returns.items():
			if item_code not in sold:
				raise ValueError(f"return item {item_code} was not sold on {original.ref}")
			if qty > sold[item_code] - returned.get(item_code, ZERO):
				raise ValueError(f"return quantity for {item_code} exceeds the unreturned sold quantity")

	def _active_returns_against(self, sale_ref: str) -> tuple[str, ...]:
		return tuple(
			voucher.ref
			for voucher in self._vouchers.values()
			if voucher.kind == "return" and voucher.against_ref == sale_ref and voucher.ref not in self._cancelled
		)

	def _mark_valuation_dirty(self, posting: datetime) -> None:
		receipt_day = _posting_day(posting)
		for voucher in self._vouchers.values():
			if voucher.kind not in {"sale", "return"} or voucher.ref in self._cancelled:
				continue
			day = _posting_day(voucher.posting)
			if day >= receipt_day:
				self._dirty_days.add(day)

	def _rebuild(self) -> None:
		active = sorted(
			(voucher for voucher in self._vouchers.values() if voucher.ref not in self._cancelled),
			key=lambda voucher: (voucher.posting, voucher.sequence),
		)
		states: dict[tuple[str, str], dict[str, Decimal]] = {}
		gl_entries: list[GLEntry] = []
		stock_entries: list[StockEntry] = []
		line_costs: dict[tuple[str, int], Decimal] = {}
		for voucher in active:
			if voucher.kind == "receipt":
				self._process_receipt(voucher, states, gl_entries, stock_entries, line_costs)
			elif voucher.kind == "sale":
				self._process_sale(voucher, states, gl_entries, stock_entries, line_costs)
			elif voucher.kind == "return":
				self._process_return(voucher, states, gl_entries, stock_entries, line_costs)
			else:
				raise RuntimeError(f"unknown voucher kind {voucher.kind}")

		for ref in self._cancelled_order:
			gl_entries.extend(self._cancelled_gl.get(ref, ()))
			stock_entries.extend(self._cancelled_stock.get(ref, ()))
		self._stock_states = states
		self._gl_entries = tuple(gl_entries)
		self._stock_entries = tuple(stock_entries)
		self._line_costs = line_costs
		self._stock_account_balances = self._compute_stock_account_balances()
		self._contributions = self._build_contributions(active)
		self._summary_rows, self._replay_candidates = self._partition_summary(direct=False)
		self._direct_clean_rows, _direct_replays = self._partition_summary(direct=True)

	def _state_for(self, states: dict[tuple[str, str], dict[str, Decimal]], item_code: str, warehouse: str) -> dict[str, Decimal]:
		return states.setdefault((item_code, warehouse), _new_stock_state())

	def _process_receipt(
		self,
		voucher: _Voucher,
		states: dict[tuple[str, str], dict[str, Decimal]],
		gl_entries: list[GLEntry],
		stock_entries: list[StockEntry],
		line_costs: dict[tuple[str, int], Decimal],
	) -> None:
		line = voucher.lines[0]
		state = self._state_for(states, line.item_code, voucher.warehouse)
		cost = self._cost_amount(line.qty, line.rate)
		state["qty"] += line.qty
		state["value"] += cost
		if state["qty"]:
			state["rate"] = _safe_divide(state["value"], state["qty"])
		line_costs[(voucher.ref, 0)] = cost
		stock_entries.append(self._make_stock_entry(voucher, line.item_code, line.qty, cost))
		gl_entries.extend(self._receipt_gl_entries(voucher, self._gl_cost_amount(cost)))

	def _process_sale(
		self,
		voucher: _Voucher,
		states: dict[tuple[str, str], dict[str, Decimal]],
		gl_entries: list[GLEntry],
		stock_entries: list[StockEntry],
		line_costs: dict[tuple[str, int], Decimal],
	) -> None:
		total_amount = ZERO
		total_stock_cost = ZERO
		total_gl_cost = ZERO
		for index, line in enumerate(voucher.lines):
			state = self._state_for(states, line.item_code, voucher.warehouse)
			qty = _stock_qty(line)
			cost = self._issue_cost(state, qty)
			state["qty"] -= qty
			state["value"] -= cost
			line_costs[(voucher.ref, index)] = cost
			total_amount += _line_amount(line)
			total_stock_cost += cost
			total_gl_cost += self._gl_cost_amount(cost)
			stock_entries.append(self._make_stock_entry(voucher, line.item_code, -qty, -cost))
		gl_entries.extend(self._sale_gl_entries(voucher, total_amount, total_gl_cost))

	def _process_return(
		self,
		voucher: _Voucher,
		states: dict[tuple[str, str], dict[str, Decimal]],
		gl_entries: list[GLEntry],
		stock_entries: list[StockEntry],
		line_costs: dict[tuple[str, int], Decimal],
	) -> None:
		total_amount = ZERO
		total_stock_cost = ZERO
		total_gl_cost = ZERO
		for index, line in enumerate(voucher.lines):
			state = self._state_for(states, line.item_code, voucher.warehouse)
			qty = _stock_qty(line)
			rate = self._return_rate(state, voucher, line, line_costs)
			cost = self._cost_amount(qty, rate)
			state["qty"] += qty
			state["value"] += cost
			if state["qty"]:
				state["rate"] = _safe_divide(state["value"], state["qty"])
			line_costs[(voucher.ref, index)] = cost
			total_amount += _line_amount(line)
			total_stock_cost += cost
			total_gl_cost += self._gl_cost_amount(cost)
			stock_entries.append(self._make_stock_entry(voucher, line.item_code, qty, cost))
		gl_entries.extend(self._return_gl_entries(voucher, total_amount, total_gl_cost))

	def _issue_cost(self, state: dict[str, Decimal], qty: Decimal) -> Decimal:
		if state["qty"] == qty and qty > ZERO:
			return state["value"]
		return self._cost_amount(qty, state["rate"])

	def _return_rate(
		self,
		state: dict[str, Decimal],
		voucher: _Voucher,
		line: SaleLine,
		line_costs: dict[tuple[str, int], Decimal],
	) -> Decimal:
		# ERPNext values a sales return made against an invoice at the original
		# sale's outgoing rate (sales_and_purchase_return.get_rate_for_return), not
		# at the current moving average, so a sale and its full return net to zero
		# gross profit even if receipts changed the average in between.
		original = self._vouchers.get(voucher.against_ref or "")
		if original is None:
			return state["rate"]
		original_cost = ZERO
		original_qty = ZERO
		for index, original_line in enumerate(original.lines):
			if original_line.item_code != line.item_code:
				continue
			original_cost += line_costs.get((original.ref, index), ZERO)
			original_qty += _stock_qty(original_line)
		return _safe_divide(original_cost, original_qty)

	def _cost_amount(self, qty: Decimal, rate: Decimal) -> Decimal:
		# ERPNext rounds stock_value_difference to currency precision, and the GL
		# posts those rounded amounts. Without this, unrounded moving-average
		# quotients leave Decimal context residue (~1E-26) between ledger and GL.
		return (qty * rate).quantize(CURRENCY_PRECISION)

	def _gl_cost_amount(self, cost: Decimal) -> Decimal:
		return cost

	def _make_stock_entry(self, voucher: _Voucher, item_code: str, actual_qty: Decimal, value_difference: Decimal) -> StockEntry:
		return StockEntry(
			voucher_ref=voucher.ref,
			item_code=item_code,
			warehouse=voucher.warehouse,
			actual_qty=actual_qty,
			stock_value_difference=value_difference,
			posting=voucher.posting,
		)

	def _receipt_gl_entries(self, voucher: _Voucher, cost: Decimal) -> tuple[GLEntry, ...]:
		return (
			GLEntry(voucher.ref, stock_account(voucher.warehouse), cost, ZERO, voucher.posting),
			GLEntry(voucher.ref, CREDITORS_ACCOUNT, ZERO, cost, voucher.posting),
		)

	def _sale_gl_entries(self, voucher: _Voucher, amount: Decimal, cost: Decimal) -> tuple[GLEntry, ...]:
		return (
			GLEntry(voucher.ref, DEBTORS_ACCOUNT, amount, ZERO, voucher.posting),
			GLEntry(voucher.ref, INCOME_ACCOUNT, ZERO, amount, voucher.posting),
			GLEntry(voucher.ref, COGS_ACCOUNT, cost, ZERO, voucher.posting),
			GLEntry(voucher.ref, stock_account(voucher.warehouse), ZERO, cost, voucher.posting),
		)

	def _return_gl_entries(self, voucher: _Voucher, amount: Decimal, cost: Decimal) -> tuple[GLEntry, ...]:
		return (
			GLEntry(voucher.ref, INCOME_ACCOUNT, amount, ZERO, voucher.posting),
			GLEntry(voucher.ref, DEBTORS_ACCOUNT, ZERO, amount, voucher.posting),
			GLEntry(voucher.ref, stock_account(voucher.warehouse), cost, ZERO, voucher.posting),
			GLEntry(voucher.ref, COGS_ACCOUNT, ZERO, cost, voucher.posting),
		)

	def _compute_stock_account_balances(self) -> dict[str, Decimal]:
		balances: dict[str, Decimal] = {}
		for entry in self._gl_entries:
			if entry.is_cancelled or not entry.account.startswith(STOCK_ACCOUNT_PREFIX):
				continue
			warehouse = entry.account[len(STOCK_ACCOUNT_PREFIX) :]
			balances[warehouse] = balances.get(warehouse, ZERO) + entry.debit - entry.credit
		return balances

	def _build_contributions(self, active: list[_Voucher]) -> tuple[dict[str, Any], ...]:
		rows = []
		for voucher in active:
			if voucher.kind not in {"sale", "return"}:
				continue
			is_return = 1 if voucher.kind == "return" else 0
			for index, line in enumerate(voucher.lines):
				qty = _stock_qty(line)
				amount = _line_amount(line)
				cost = self._line_costs.get((voucher.ref, index), ZERO)
				if is_return:
					qty = -qty
					amount = -amount
					cost = -cost
				rows.append(
					{
						"sales_invoice": voucher.ref,
						"item_row": f"{voucher.ref}:{index}",
						"posting_date": _posting_day(voucher.posting),
						"warehouse": voucher.warehouse,
						"is_return": is_return,
						"return_against": voucher.against_ref,
						"update_stock": 1,
						"delivered_by_supplier": 0,
						"valuation_source": "sle",
						"qty": qty,
						"base_amount": amount,
						"buying_amount": cost,
						"query_phase": 0 if is_return and voucher.against_ref else 1,
						"first_seen_key": _first_seen_key(is_return, voucher.against_ref, voucher.posting),
						"is_precision_safe": True,
					}
				)
		return tuple(rows)

	def _partition_summary(self, *, direct: bool) -> tuple[tuple[dict[str, Any], ...], dict[tuple[str, str], str]]:
		rows_by_invoice: dict[str, list[dict[str, Any]]] = {}
		for row in self._contributions:
			rows_by_invoice.setdefault(row["sales_invoice"], []).append(row)
		linked_originals = {
			voucher.against_ref
			for voucher in self._vouchers.values()
			if voucher.kind == "return" and voucher.against_ref and voucher.ref not in self._cancelled
		}
		buckets: dict[tuple[str, str], dict[str, Any]] = {}
		replay_candidates: dict[tuple[str, str], str] = {}
		for invoice in sorted(rows_by_invoice):
			rows = rows_by_invoice[invoice]
			is_set_a, reason = self._classify_invoice(rows, linked_originals)
			day = rows[0]["posting_date"]
			if not is_set_a:
				replay_candidates[(day, invoice)] = reason or "linked_return"
			include_in_summary = is_set_a if direct else self._summary_includes(is_set_a)
			if not include_in_summary:
				continue
			for row in rows:
				bucket_kind = "unlinked_return" if row["is_return"] and not row["return_against"] else "normal"
				bucket = buckets.setdefault((day, row["warehouse"]), self._new_summary_bucket(day, row["warehouse"]))
				self._accumulate_summary_bucket(bucket, bucket_kind, row)
		return tuple(buckets[key] for key in sorted(buckets)), replay_candidates

	def _classify_invoice(self, rows: list[dict[str, Any]], linked_originals: set[str | None]) -> tuple[bool, str | None]:
		invoice = rows[0]["sales_invoice"]
		if invoice in linked_originals:
			return False, "linked_return_original"
		first = rows[0]
		if first["is_return"] and first["return_against"]:
			return False, "linked_return"
		if any(not row["is_precision_safe"] for row in rows):
			return False, "request_dependent_valuation"
		return True, None

	def _summary_includes(self, is_set_a: bool) -> bool:
		return is_set_a

	def _new_summary_bucket(self, posting_date: str, warehouse: str) -> dict[str, Any]:
		row: dict[str, Any] = {
			"company": self.company,
			"posting_date": posting_date,
			"warehouse": warehouse,
		}
		for prefix in ("normal", "unlinked_return"):
			row[f"{prefix}_has_rows"] = 0
			row[f"{prefix}_qty"] = ZERO
			row[f"{prefix}_base_amount"] = ZERO
			row[f"{prefix}_buying_amount"] = ZERO
			row[f"{prefix}_abs_qty_sum"] = ZERO
			row[f"{prefix}_abs_base_sum"] = ZERO
			row[f"{prefix}_abs_buying_sum"] = ZERO
			row[f"{prefix}_first_seen_key"] = None
		return row

	def _accumulate_summary_bucket(self, bucket: dict[str, Any], prefix: str, row: dict[str, Any]) -> None:
		bucket[f"{prefix}_has_rows"] = 1
		bucket[f"{prefix}_qty"] += row["qty"]
		bucket[f"{prefix}_base_amount"] += row["base_amount"]
		bucket[f"{prefix}_buying_amount"] += row["buying_amount"]
		bucket[f"{prefix}_abs_qty_sum"] += abs(row["qty"])
		bucket[f"{prefix}_abs_base_sum"] += abs(row["base_amount"])
		bucket[f"{prefix}_abs_buying_sum"] += abs(row["buying_amount"])
		key = row["first_seen_key"]
		stored_key = bucket[f"{prefix}_first_seen_key"]
		if stored_key is None or key < stored_key:
			bucket[f"{prefix}_first_seen_key"] = key

	def _contributions_in_scope(self, filters: ProfitFilters) -> tuple[dict[str, Any], ...]:
		return tuple(
			row
			for row in self._contributions
			if filters.from_date <= row["posting_date"] <= filters.to_date
			and (not filters.warehouse or row["warehouse"] == filters.warehouse)
		)

	def _stored_row_in_scope(self, row: dict[str, Any], filters: ProfitFilters) -> bool:
		return filters.from_date <= row["posting_date"] <= filters.to_date and (
			not filters.warehouse or row["warehouse"] == filters.warehouse
		)

	def _group_key(self, warehouse: str, posting_date: str, group_by: str) -> str:
		if group_by == "Warehouse":
			return warehouse
		if group_by == "Monthly":
			return _month_label(posting_date)
		return warehouse

	def _new_group(self) -> dict[str, Decimal]:
		return {"qty": ZERO, "base_amount": ZERO, "buying_amount": ZERO}

	def _add_to_group(
		self,
		groups: dict[str, dict[str, Decimal]],
		key: str,
		qty: Decimal,
		base_amount: Decimal,
		buying_amount: Decimal,
	) -> None:
		group = groups.setdefault(key, self._new_group())
		group["qty"] += qty
		group["base_amount"] += base_amount
		group["buying_amount"] += buying_amount

	def _format_contributions(self, rows: tuple[dict[str, Any], ...], filters: ProfitFilters) -> tuple[dict[str, Any], ...]:
		groups: dict[str, dict[str, Decimal]] = {}
		for row in rows:
			if filters.group_by == "Invoice":
				key = row["sales_invoice"]
			elif filters.group_by == "Warehouse":
				key = row["warehouse"]
			elif filters.group_by == "Monthly":
				key = _month_label(row["posting_date"])
			else:
				key = row["sales_invoice"]
			self._add_to_group(groups, key, row["qty"], row["base_amount"], row["buying_amount"])
		return self._format_groups(groups, filters)

	def _format_groups(self, groups: dict[str, dict[str, Decimal]], filters: ProfitFilters) -> tuple[dict[str, Any], ...]:
		if not groups:
			return ()
		if filters.group_by == "Warehouse":
			group_field = "warehouse"
		elif filters.group_by == "Monthly":
			group_field = "monthly"
		else:
			group_field = "sales_invoice"
		currency = dict(filters.extra).get("currency") if filters.extra else None
		rows = []
		for key in sorted(groups):
			group = groups[key]
			qty = group["qty"]
			selling = group["base_amount"]
			buying = group["buying_amount"]
			gross_profit = selling - buying
			rows.append(
				{
					"company": self.company,
					group_field: key,
					"qty": qty,
					"avg._selling_rate": _safe_divide(selling, qty),
					"valuation_rate": _safe_divide(buying, qty),
					"selling_amount": selling,
					"buying_amount": buying,
					"gross_profit": gross_profit,
					"gross_profit_%": _safe_divide(gross_profit * ONE_HUNDRED, abs(selling)),
					"currency": currency,
				}
			)
		total_qty = sum((group["qty"] for group in groups.values()), ZERO)
		total_selling = sum((group["base_amount"] for group in groups.values()), ZERO)
		total_buying = sum((group["buying_amount"] for group in groups.values()), ZERO)
		total_gross = total_selling - total_buying
		rows.append(
			{
				"company": self.company,
				group_field: "Total",
				"qty": total_qty,
				"avg._selling_rate": _safe_divide(total_selling, total_qty),
				"valuation_rate": _safe_divide(total_buying, total_qty),
				"selling_amount": total_selling,
				"buying_amount": total_buying,
				"gross_profit": total_gross,
				"gross_profit_%": _safe_divide(total_gross * ONE_HUNDRED, abs(total_selling)),
				"currency": currency,
			}
		)
		return tuple(rows)


class UnbalancedGLWorld(ModelWorld):
	"""Defective world: sales debit one extra cent without a balancing credit."""

	def _sale_gl_entries(self, voucher: _Voucher, amount: Decimal, cost: Decimal) -> tuple[GLEntry, ...]:
		entries = list(super()._sale_gl_entries(voucher, amount, cost))
		entries[0] = replace(entries[0], debit=entries[0].debit + Decimal("0.01"))
		return tuple(entries)


class StockLeakOnReturnWorld(ModelWorld):
	"""Defective world: the stock ledger records slightly less returned stock."""

	_LEAK = Decimal("0.01")

	def _make_stock_entry(self, voucher: _Voucher, item_code: str, actual_qty: Decimal, value_difference: Decimal) -> StockEntry:
		if voucher.kind == "return" and actual_qty > ZERO:
			leak = min(actual_qty, self._LEAK)
			actual_qty -= leak
		return super()._make_stock_entry(voucher, item_code, actual_qty, value_difference)


class SummaryCountsSetBWorld(ModelWorld):
	"""Defective world: replay candidates are also written into stored summaries."""

	def _summary_includes(self, is_set_a: bool) -> bool:
		return True


class FloatValuationWorld(ModelWorld):
	"""Defective world: valuation passes through binary floating point.

	The stock ledger keeps the imprecise binary-float-derived value while GL is
	rounded as currency, so stock value and the stock control account diverge on
	precision-edge amounts.
	"""

	def _cost_amount(self, qty: Decimal, rate: Decimal) -> Decimal:
		return Decimal.from_float(float(qty) * float(rate))

	def _gl_cost_amount(self, cost: Decimal) -> Decimal:
		return cost.quantize(Decimal("0.01"))


ModelWorld.unbalanced_gl = UnbalancedGLWorld
ModelWorld.stock_leak_on_return = StockLeakOnReturnWorld
ModelWorld.summary_counts_set_b = SummaryCountsSetBWorld
ModelWorld.float_valuation = FloatValuationWorld


__all__ = [
	"COGS_ACCOUNT",
	"CREDITORS_ACCOUNT",
	"DEBTORS_ACCOUNT",
	"INCOME_ACCOUNT",
	"STOCK_ACCOUNT_PREFIX",
	"FloatValuationWorld",
	"ModelWorld",
	"StockLeakOnReturnWorld",
	"SummaryCountsSetBWorld",
	"UnbalancedGLWorld",
	"stock_account",
]
