"""Hypothesis strategies for valid ERPNext shop-day operation sequences.

Coverage classes are observations about the generated sequence. ``BACKDATED``
means a posting is earlier than the latest posting already present in the
sequence, and ``VALUATION_CHANGE`` means a receipt uses a different rate from
an earlier receipt for the same item and warehouse.
"""

from __future__ import annotations

from dataclasses import replace
from datetime import date, datetime, time, timedelta
from decimal import Decimal
from typing import Any

from hypothesis import strategies as st

from verify.packs.erpnext.protocol import Cancel, Operation, Receipt, Return, Sale, SaleLine

SALE = "sale"
MULTI_LINE = "multi_line"
PARTIAL_RETURN = "partial_return"
FULL_RETURN = "full_return"
CANCEL = "cancel"
BACKDATED = "backdated"
VALUATION_CHANGE = "valuation_change"
DAY_BOUNDARY = "day_boundary"
PRECISION_EDGE = "precision_edge"

COVERAGE_CLASSES = frozenset(
	{
		SALE,
		MULTI_LINE,
		PARTIAL_RETURN,
		FULL_RETURN,
		CANCEL,
		BACKDATED,
		VALUATION_CHANGE,
		DAY_BOUNDARY,
		PRECISION_EDGE,
	}
)
BACKDATE_WINDOW_DAYS = 3

_ITEM_CODES = ("ITEM-A", "ITEM-B", "ITEM-C", "ITEM-D")
_WAREHOUSES = ("SHOP-A", "SHOP-B")
_UOMS = (("Nos", Decimal(1)),)
_BOUNDARY_TIMES = (time(0, 0, 0), time(23, 59, 59))
_CENT = Decimal("0.01")
_ZERO = Decimal(0)


def _is_day_boundary(posting: datetime) -> bool:
	return posting.microsecond == 0 and posting.time() in _BOUNDARY_TIMES


def _is_precision_edge(amount: Decimal) -> bool:
	return amount != amount.quantize(_CENT)


def _common_classes(posting: datetime, amounts: tuple[Decimal, ...]) -> frozenset[str]:
	classes = set()
	if _is_day_boundary(posting):
		classes.add(DAY_BOUNDARY)
	if any(_is_precision_edge(amount) for amount in amounts):
		classes.add(PRECISION_EDGE)
	return frozenset(classes)


def _line_amounts(lines: tuple[SaleLine, ...]) -> tuple[Decimal, ...]:
	amounts = []
	for line in lines:
		amounts.extend((line.rate, line.discount_amount))
	return tuple(amounts)


def _sale_classes(sale: Sale) -> frozenset[str]:
	classes = {SALE}
	if len(sale.lines) > 1:
		classes.add(MULTI_LINE)
	classes.update(_common_classes(sale.posting, _line_amounts(sale.lines)))
	return frozenset(classes)


def _receipt_classes(receipt: Receipt) -> frozenset[str]:
	return _common_classes(receipt.posting, (receipt.rate,))


def _return_classes(operation: Return, *, full_return: bool) -> frozenset[str]:
	classes = {FULL_RETURN if full_return else PARTIAL_RETURN}
	classes.update(_common_classes(operation.posting, _line_amounts(operation.lines)))
	return frozenset(classes)


def _coerce_decimal(value: Decimal | int, name: str) -> Decimal:
	if isinstance(value, Decimal):
		return value
	if isinstance(value, int) and not isinstance(value, bool):
		return Decimal(value)
	raise TypeError(f"{name} must be a Decimal or int, not {type(value).__name__}")


@st.composite
def _posting(draw: Any) -> datetime:
	day = draw(st.dates(min_value=date(2024, 1, 1), max_value=date(2026, 12, 31)))
	if draw(st.integers(1, 100)) <= 25:
		clock = draw(st.sampled_from(_BOUNDARY_TIMES))
	else:
		clock = time(
			draw(st.integers(0, 23)),
			draw(st.integers(0, 59)),
			draw(st.integers(0, 59)),
		)
	return datetime.combine(day, clock)


@st.composite
def _money_amount(draw: Any, edge_percent: int = 25) -> Decimal:
	if draw(st.integers(1, 100)) <= edge_percent:
		small = draw(st.sampled_from((Decimal("0.005"), Decimal("0.015"), Decimal("10.005"), Decimal("10.015"))))
		if draw(st.integers(1, 100)) <= 40:
			return small
		cents = draw(st.integers(100, 2000))
		fraction = draw(st.sampled_from((Decimal("0.005"), Decimal("0.015"))))
		return Decimal(cents) / 100 + fraction
	return Decimal(draw(st.integers(1, 2000))) / 100


@st.composite
def _discount_amount(draw: Any, gross: Decimal) -> Decimal:
	if draw(st.integers(1, 100)) <= 45:
		return _ZERO
	amount = draw(_money_amount(edge_percent=20))
	return min(amount, gross / 2)


def _scaled_line(line: SaleLine, qty: Decimal) -> SaleLine:
	if qty == line.qty:
		return line
	discount = line.discount_amount * qty / line.qty
	return replace(line, qty=qty, discount_amount=discount)


def _line_quantities(lines: tuple[SaleLine, ...]) -> dict[str, Decimal]:
	quantities: dict[str, Decimal] = {}
	for line in lines:
		quantities[line.item_code] = quantities.get(line.item_code, _ZERO) + line.qty
	return quantities


def _partial_qty(draw: Any, qty: Decimal) -> Decimal:
	if qty != qty.to_integral_value():
		return qty / 2
	maximum = int(qty) - 1
	if maximum < 1:
		return qty
	return Decimal(draw(st.integers(1, maximum)))


@st.composite
def sale(
	draw: Any,
	ref: str | None = None,
	warehouse: str | None = None,
	posting: datetime | None = None,
	min_lines: int = 1,
	max_lines: int = 3,
) -> tuple[Sale, frozenset[str]]:
	"""Draw a sale and the coverage classes exercised by that sale alone."""

	max_lines = min(max_lines, len(_ITEM_CODES))
	if min_lines < 1 or max_lines < min_lines:
		raise ValueError("sale line bounds must satisfy 1 <= min_lines <= max_lines <= item count")
	line_count = draw(st.integers(min_lines, max_lines))
	item_indexes = draw(
		st.lists(
			st.integers(0, len(_ITEM_CODES) - 1),
			min_size=line_count,
			max_size=line_count,
			unique=True,
		)
	)
	if ref is None:
		ref = f"SALE-{draw(st.integers(0, 999999))}"
	if warehouse is None:
		warehouse = draw(st.sampled_from(_WAREHOUSES))
	if posting is None:
		posting = draw(_posting())

	lines = []
	for item_index in item_indexes:
		qty = Decimal(draw(st.integers(1, 5)))
		uom, conversion_factor = draw(st.sampled_from(_UOMS))
		rate = draw(_money_amount())
		gross = qty * rate
		discount = draw(_discount_amount(gross))
		lines.append(
			SaleLine(
				item_code=_ITEM_CODES[item_index],
				qty=qty,
				rate=rate,
				uom=uom,
				conversion_factor=conversion_factor,
				discount_amount=discount,
			)
		)
	operation = Sale(ref=ref, warehouse=warehouse, posting=posting, lines=tuple(lines))
	return operation, _sale_classes(operation)


@st.composite
def receipt(
	draw: Any,
	ref: str | None = None,
	warehouse: str | None = None,
	posting: datetime | None = None,
	item_code: str | None = None,
	qty: Decimal | int | None = None,
	rate: Decimal | int | None = None,
) -> tuple[Receipt, frozenset[str]]:
	"""Draw a stock receipt and the coverage classes exercised by it alone."""

	if ref is None:
		ref = f"RCP-{draw(st.integers(0, 999999))}"
	if warehouse is None:
		warehouse = draw(st.sampled_from(_WAREHOUSES))
	if posting is None:
		posting = draw(_posting())
	if item_code is None:
		item_code = draw(st.sampled_from(_ITEM_CODES))
	if qty is None:
		qty = Decimal(draw(st.integers(1, 30)))
	else:
		qty = _coerce_decimal(qty, "qty")
	if rate is None:
		rate = draw(_money_amount())
	else:
		rate = _coerce_decimal(rate, "rate")
	if qty <= 0:
		raise ValueError("receipt qty must be positive")
	if rate <= 0:
		raise ValueError("receipt rate must be positive")
	operation = Receipt(ref=ref, warehouse=warehouse, posting=posting, item_code=item_code, qty=qty, rate=rate)
	return operation, _receipt_classes(operation)


@st.composite
def return_of(
	draw: Any,
	sale: Sale,
	ref: str | None = None,
	posting: datetime | None = None,
	full: bool | None = None,
) -> tuple[Return, frozenset[str]]:
	"""Draw a partial or full return whose quantities do not exceed ``sale``."""

	if ref is None:
		ref = f"RET-{draw(st.integers(0, 999999))}"
	if posting is None:
		posting = draw(_posting())
	if full is None:
		full = draw(st.booleans())

	if full:
		lines = sale.lines
	elif len(sale.lines) == 1:
		line = sale.lines[0]
		lines = (_scaled_line(line, _partial_qty(draw, line.qty)),)
	else:
		subset_size = draw(st.integers(1, len(sale.lines) - 1))
		indexes = draw(
			st.lists(
				st.integers(0, len(sale.lines) - 1),
				min_size=subset_size,
				max_size=subset_size,
				unique=True,
			)
		)
		halve_first = draw(st.booleans())
		partial_lines = []
		for position, index in enumerate(sorted(indexes)):
			line = sale.lines[index]
			qty = _partial_qty(draw, line.qty) if position == 0 and halve_first else line.qty
			partial_lines.append(_scaled_line(line, qty))
		lines = tuple(partial_lines)

	operation = Return(ref=ref, against_ref=sale.ref, posting=posting, lines=tuple(lines))
	full_document = _line_quantities(operation.lines) == _line_quantities(sale.lines)
	return operation, _return_classes(operation, full_return=full_document)


@st.composite
def operations(
	draw: Any,
	min_size: int = 6,
	max_size: int = 12,
	max_backdate_days: int = BACKDATE_WINDOW_DAYS,
) -> tuple[tuple[Operation, ...], frozenset[str]]:
	"""Draw a valid shop-day sequence and the coverage classes it exercises.

	Receipts needed by a sale are inserted before that sale. Returns reference an
	earlier, uncancelled sale and cumulative returned quantities never exceed the
	sold quantities. Cancels reference existing uncancelled sales without linked
	returns, which keeps stock non-negative without relying on ERPNext-specific
	linkage exceptions.
	"""

	if min_size < 0 or max_size < min_size:
		raise ValueError("operation bounds must satisfy 0 <= min_size <= max_size")
	if max_backdate_days < 1:
		raise ValueError("max_backdate_days must be positive")

	length = draw(st.integers(min_size, max_size))
	start_day = draw(st.dates(min_value=date(2024, 1, 1), max_value=date(2026, 12, 1)))
	cursor = datetime.combine(
		start_day,
		time(draw(st.integers(6, 9)), draw(st.integers(0, 59)), 0),
	)
	latest_posting = None
	ops: list[Operation] = []
	classes: set[str] = set()
	stock: dict[tuple[str, str], Decimal] = {}
	receipt_rates: dict[tuple[str, str], Decimal] = {}
	sales: dict[str, Sale] = {}
	returned: dict[str, dict[str, Decimal]] = {}
	cancelled: set[str] = set()
	counts = {"receipt": 0, "sale": 0, "return": 0}

	def append_op(operation: Operation, operation_classes: frozenset[str]) -> None:
		nonlocal latest_posting
		ops.append(operation)
		classes.update(operation_classes)
		posting = getattr(operation, "posting", None)
		if posting is None:
			return
		if latest_posting is not None and posting < latest_posting:
			classes.add(BACKDATED)
		if latest_posting is None or posting > latest_posting:
			latest_posting = posting

	def next_posting() -> datetime:
		nonlocal cursor
		cursor = cursor + timedelta(minutes=draw(st.integers(15, 45)))
		logical = cursor
		if draw(st.integers(1, 100)) <= 22:
			if draw(st.booleans()):
				logical = datetime.combine((cursor + timedelta(days=1)).date(), time(0, 0, 0))
			else:
				logical = cursor.replace(hour=23, minute=59, second=59, microsecond=0)
				if logical <= cursor:
					logical = logical + timedelta(days=1)
		cursor = logical
		posting = logical
		if draw(st.integers(1, 100)) <= 22:
			posting = posting - timedelta(days=draw(st.integers(1, max_backdate_days)))
		return posting

	def append_receipt(
		key: tuple[str, str] | None = None,
		qty: Decimal | None = None,
		rate: Decimal | None = None,
		posting: datetime | None = None,
		force_new_rate: bool = False,
	) -> None:
		if key is None:
			key = (draw(st.sampled_from(_ITEM_CODES)), draw(st.sampled_from(_WAREHOUSES)))
		item_code, warehouse = key
		if qty is None:
			qty = Decimal(draw(st.integers(2, 30)))
		if rate is None:
			rate = draw(_money_amount())
		old_rate = receipt_rates.get(key)
		if force_new_rate and old_rate is not None and rate == old_rate:
			rate = rate + Decimal("1.00")
		if posting is None:
			posting = next_posting()
		index = counts["receipt"]
		counts["receipt"] += 1
		operation, operation_classes = draw(
			receipt(
				ref=f"RCP-{index:03d}",
				warehouse=warehouse,
				posting=posting,
				item_code=item_code,
				qty=qty,
				rate=rate,
			)
		)
		append_op(operation, operation_classes)
		if old_rate is not None and rate != old_rate:
			classes.add(VALUATION_CHANGE)
		receipt_rates[key] = rate
		stock[key] = stock.get(key, _ZERO) + qty

	def append_sale_event(remaining: int) -> bool:
		max_affordable_lines = min(3, len(_ITEM_CODES), remaining - 1)
		if max_affordable_lines < 1:
			return False
		line_count = draw(st.integers(1, max_affordable_lines))
		posting = next_posting()
		warehouse = draw(st.sampled_from(_WAREHOUSES))
		index = counts["sale"]
		counts["sale"] += 1
		sale_ref = f"SAL-{index:03d}"
		sale_operation, sale_classes = draw(
			sale(
				ref=sale_ref,
				warehouse=warehouse,
				posting=posting,
				min_lines=line_count,
				max_lines=line_count,
			)
		)

		consumption: dict[tuple[str, str], Decimal] = {}
		for line in sale_operation.lines:
			key = (line.item_code, sale_operation.warehouse)
			consumption[key] = consumption.get(key, _ZERO) + line.qty * line.conversion_factor
		receipt_required = dict(consumption)
		keys = sorted(receipt_required)
		for position, key in enumerate(keys):
			extra = Decimal(draw(st.integers(1, 4)))
			receipt_posting = posting - timedelta(minutes=len(keys) - position)
			force_change = key in receipt_rates and draw(st.integers(1, 100)) <= 75
			append_receipt(
				key=key,
				qty=receipt_required[key] + extra,
				posting=receipt_posting,
				force_new_rate=force_change,
			)

		append_op(sale_operation, sale_classes)
		sales[sale_ref] = sale_operation
		returned[sale_ref] = {}
		for key, required in consumption.items():
			stock[key] = stock.get(key, _ZERO) - required
		return True

	def remaining_quantities(sale_ref: str) -> dict[str, Decimal]:
		sale_operation = sales[sale_ref]
		remaining = {line.item_code: line.qty for line in sale_operation.lines}
		for item_code, qty in returned[sale_ref].items():
			remaining[item_code] = remaining.get(item_code, _ZERO) - qty
		return remaining

	def return_candidates(untouched_only: bool = False) -> tuple[str, ...]:
		candidates = []
		for sale_ref in sales:
			if sale_ref in cancelled:
				continue
			if untouched_only and any(returned[sale_ref].values()):
				continue
			if any(qty > 0 for qty in remaining_quantities(sale_ref).values()):
				candidates.append(sale_ref)
		return tuple(sorted(candidates))

	def append_return_event(full_return: bool) -> bool:
		candidates = return_candidates(untouched_only=full_return)
		if not candidates:
			return False
		sale_ref = draw(st.sampled_from(candidates))
		sale_operation = sales[sale_ref]
		posting = next_posting()
		if posting <= sale_operation.posting:
			posting = sale_operation.posting + timedelta(minutes=1)
		remaining = remaining_quantities(sale_ref)

		if full_return:
			lines = sale_operation.lines
		else:
			eligible = [line for line in sale_operation.lines if remaining[line.item_code] > 0]
			if len(eligible) == 1:
				selected = [0]
			else:
				subset_size = draw(st.integers(1, len(eligible) - 1))
				selected = draw(
					st.lists(
						st.integers(0, len(eligible) - 1),
						min_size=subset_size,
						max_size=subset_size,
						unique=True,
					)
				)
			halve_first = len(eligible) == 1 or draw(st.booleans())
			partial_lines = []
			for position, index in enumerate(sorted(selected)):
				line = eligible[index]
				qty = remaining[line.item_code]
				if position == 0 and halve_first:
					qty = _partial_qty(draw, qty)
				partial_lines.append(_scaled_line(line, qty))
			lines = tuple(partial_lines)

		index = counts["return"]
		counts["return"] += 1
		operation = Return(ref=f"RET-{index:03d}", against_ref=sale_ref, posting=posting, lines=tuple(lines))
		full_document = _line_quantities(operation.lines) == _line_quantities(sale_operation.lines)
		append_op(operation, _return_classes(operation, full_return=full_document))
		for line in operation.lines:
			returned[sale_ref][line.item_code] = returned[sale_ref].get(line.item_code, _ZERO) + line.qty
			key = (line.item_code, sale_operation.warehouse)
			stock[key] = stock.get(key, _ZERO) + line.qty * line.conversion_factor
		return True

	def cancel_candidates() -> tuple[str, ...]:
		return tuple(
			sorted(
				sale_ref
				for sale_ref in sales
				if sale_ref not in cancelled and not any(returned[sale_ref].values())
			)
		)

	def append_cancel_event() -> bool:
		candidates = cancel_candidates()
		if not candidates:
			return False
		sale_ref = draw(st.sampled_from(candidates))
		append_op(Cancel(ref=sale_ref), frozenset({CANCEL}))
		cancelled.add(sale_ref)
		sale_operation = sales[sale_ref]
		for line in sale_operation.lines:
			key = (line.item_code, sale_operation.warehouse)
			stock[key] = stock.get(key, _ZERO) + line.qty * line.conversion_factor
		return True

	def choose_weighted(choices: tuple[tuple[str, int], ...]) -> str:
		total = sum(weight for _, weight in choices)
		pick = draw(st.integers(1, total))
		running = 0
		for action, weight in choices:
			running += weight
			if pick <= running:
				return action
		raise AssertionError("weighted choice fell through")

	while len(ops) < length:
		remaining = length - len(ops)
		choices = [("receipt", 2)]
		if receipt_rates:
			choices.append(("valuation_receipt", 2))
		if remaining >= 2:
			choices.append(("sale", 8 if not sales else 3))
		if return_candidates():
			choices.append(("partial_return", 3))
		if return_candidates(untouched_only=True):
			choices.append(("full_return", 2))
		if cancel_candidates():
			choices.append(("cancel", 2))
		action = choose_weighted(tuple(choices))

		if action == "sale":
			append_sale_event(remaining)
		elif action == "partial_return":
			append_return_event(full_return=False)
		elif action == "full_return":
			append_return_event(full_return=True)
		elif action == "cancel":
			append_cancel_event()
		elif action == "valuation_receipt":
			key = draw(st.sampled_from(tuple(sorted(receipt_rates))))
			append_receipt(key=key, force_new_rate=True)
		else:
			append_receipt()

	return tuple(ops), frozenset(classes)
