"""Verify the sale identity shared by synchronous and queued posting.

submit_sale accepts ordered items and an explicit rate override. A synchronous
replay consults the binding alone. ADR 0008 queued requests additionally hash
the immutable ordered payload and displayed terms on replay, then check native
terms before commit. Only an override makes an item rate an input to posting.
_validate_items discards discount_amount and passes flt(qty) to both routes.
Two decimal strings mapping to the same posting quantity represent one input.
Posting dates and times are assigned by the server.
"""

from __future__ import annotations

from copy import deepcopy
from decimal import Decimal
from itertools import pairwise

from hypothesis import strategies as st

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind
from verify.kernel.registry import Registry
from verify.packs.erpnext import gap_defects

SEMANTIC_FIELD = "semantic_field"
LINE_ORDER = "line_order"
NONSEMANTIC_EQUIVALENCE = "nonsemantic_equivalence"
TAIL_LINES = "tail_lines"
TAIL_ORDER = "tail_order"
_SMALL_WIDTH_COVERAGE = {1: "single_line", 2: "two_lines", 3: "three_lines"}
_REQUIRED_CLASSES = frozenset({
	SEMANTIC_FIELD, LINE_ORDER, NONSEMANTIC_EQUIVALENCE, TAIL_LINES, TAIL_ORDER, *_SMALL_WIDTH_COVERAGE.values(),
})


def _money_text(draw, maximum=200):
	return f"{draw(st.integers(min_value=0, max_value=maximum))}.{draw(st.integers(min_value=0, max_value=99)):02d}"


def _qty_text(draw):
	return f"{draw(st.integers(min_value=1, max_value=99))}.{draw(st.integers(min_value=0, max_value=999)):03d}"


@st.composite
def _sale_line(draw, item_code=None, uom=None):
	return {
		"item_code": item_code or f"ITEM-{draw(st.integers(min_value=0, max_value=3))}",
		"qty": _qty_text(draw),
		"uom": uom or draw(st.sampled_from(("Nos", "Box"))),
		"rate": _money_text(draw),
		"discount_amount": _money_text(draw, maximum=20),
	}


@st.composite
def _distinct_line_pair(draw):
	first = draw(_sale_line())
	# Two distinct lines for the same item prevent a canonical sort from passing.
	second = draw(_sale_line(first["item_code"], first["uom"]))
	if second["qty"] == first["qty"]:
		second["qty"] = str(Decimal(second["qty"]) + Decimal("0.001"))
	if second["rate"] == first["rate"]:
		second["rate"] = str(Decimal(second["rate"]) + Decimal("0.01"))
	return first, second


@st.composite
def sale_payloads(draw):
	head = draw(_distinct_line_pair())
	tail = draw(_distinct_line_pair())
	extra = draw(st.lists(_sale_line(), max_size=4))
	return {
		"customer": f"Customer-{draw(st.integers(min_value=0, max_value=3))}",
		"warehouse": f"Shop-{draw(st.integers(min_value=0, max_value=3))}",
		"price_list": f"Price-{draw(st.integers(min_value=0, max_value=2))}",
		"payment_mode": draw(st.sampled_from(("Cash", "Card", None))),
		"override_rate": draw(st.booleans()),
		"items": [*head, *tail, *extra],
	}


def _decimal_plus(value, increment) -> str:
	return str(Decimal(str(value)) + Decimal(increment))


def _mutation(payload, mutate):
	mutant = deepcopy(payload)
	mutate(mutant)
	return mutant


def _changed_item(payload, index, **changes):
	mutant = deepcopy(payload)
	mutant["items"][index].update(changes)
	return mutant


def _semantic_variants(payload):
	yield from (
		("customer", _mutation(payload, lambda row: row.update(customer=row["customer"] + "-changed"))),
		("warehouse", _mutation(payload, lambda row: row.update(warehouse=row["warehouse"] + "-changed"))),
		("override rate flag", _mutation(payload, lambda row: row.update(override_rate=not row["override_rate"]))),
		("price list", _mutation(payload, lambda row: row.update(price_list=row["price_list"] + "-changed"))),
		("payment mode", _mutation(payload, lambda row: row.update(payment_mode="Other"))),
	)
	for index, item in enumerate(payload["items"]):
		label = f"line {index + 1}"
		yield f"{label} item code", _changed_item(payload, index, item_code=item["item_code"] + "-X")
		yield f"{label} quantity", _changed_item(payload, index, qty=_decimal_plus(item["qty"], "0.001"))
		yield f"{label} UOM", _changed_item(payload, index, uom="Box" if item["uom"] == "Nos" else "Nos")
		if len(payload["items"]) > 1:
			shorter = deepcopy(payload)
			del shorter["items"][index]
			yield f"{label} presence", shorter


def _check_item_rates(ctx, payload):
	for override in (False, True):
		variant = dict(payload, override_rate=override)
		before = ctx.world.fingerprint(**deepcopy(variant))
		for index, item in enumerate(payload["items"]):
			changed = _changed_item(variant, index, rate=_decimal_plus(item["rate"], "0.01"))
			after = ctx.world.fingerprint(**changed)
			ctx.check((before != after) == override, f"line {index + 1} rate is material exactly when override is active")


def _line_identity(item, override_rate):
	values = (item["item_code"].strip(), Decimal(str(item["qty"])), item["uom"].strip())
	if override_rate:
		return (*values, Decimal(str(item["rate"])))
	return values


def _check_line_order(ctx, payload, fingerprint):
	for index, (left, right) in enumerate(pairwise(payload["items"])):
		if _line_identity(left, payload["override_rate"]) == _line_identity(right, payload["override_rate"]):
			continue
		swapped = deepcopy(payload)
		swapped["items"][index : index + 2] = swapped["items"][index : index + 2][::-1]
		ctx.check(
			ctx.world.fingerprint(**swapped) != fingerprint,
			f"fingerprint must change when line order changes at positions {index + 1} and {index + 2} "
			f"in a {len(payload['items'])}-line basket",
		)
		ctx.cover(LINE_ORDER)
		if index >= 2:
			ctx.cover(TAIL_ORDER)


def _check_payload(ctx: LawContext, payload) -> None:
	fingerprint = ctx.world.fingerprint(**deepcopy(payload))

	for label, mutant in _semantic_variants(payload):
		mutant_fingerprint = ctx.world.fingerprint(**mutant)
		ctx.check(mutant_fingerprint != fingerprint, f"fingerprint must change when {label} changes")

	items = payload["items"]
	_check_line_order(ctx, payload, fingerprint)
	_check_item_rates(ctx, payload)
	if len(items) > 2:
		ctx.cover(TAIL_LINES)

	changed_discount = _changed_item(payload, 0, discount_amount="999.00")
	ctx.check_equal(ctx.world.fingerprint(**changed_discount), fingerprint, "unsupported discount is ignored")

	reordered = dict(reversed(list(payload.items())))
	ctx.check_equal(
		ctx.world.fingerprint(**reordered),
		fingerprint,
		"top-level key order must not change the fingerprint",
	)
	rekeyed = deepcopy(payload)
	rekeyed["items"] = [dict(reversed(list(item.items()))) for item in rekeyed["items"]]
	ctx.check_equal(
		ctx.world.fingerprint(**rekeyed),
		fingerprint,
		"item key order must not change the fingerprint",
	)
	qty_text = format(Decimal(str(items[0]["qty"])), "f")
	equivalent_decimal = _changed_item(payload, 0, qty=qty_text + ("0" if "." in qty_text else ".0"))
	ctx.check_equal(
		ctx.world.fingerprint(**equivalent_decimal),
		fingerprint,
		"equivalent Decimal spellings must canonicalize to the same fingerprint",
	)

	ctx.cover(SEMANTIC_FIELD)
	ctx.cover(NONSEMANTIC_EQUIVALENCE)
	if len(items) in _SMALL_WIDTH_COVERAGE:
		ctx.cover(_SMALL_WIDTH_COVERAGE[len(items)])


def idempotency_payload_completeness(ctx: LawContext) -> None:
	payload = ctx.draw(sale_payloads())
	_check_payload(ctx, payload)
	# Exercise small-width branches on complete baskets, not only on inputs
	# produced by the line-removal check for a larger basket.
	for width in _SMALL_WIDTH_COVERAGE:
		if width < len(payload["items"]):
			_check_payload(ctx, dict(payload, items=payload["items"][:width]))


def register(registry: Registry) -> None:
	registry.register_world("erpnext.sale_fingerprint.real", gap_defects.RealSaleFingerprintWorld)
	registry.register_world("erpnext.sale_fingerprint.omits_override_rate", gap_defects.OverrideRateOmissionFingerprintWorld)
	registry.register_world("erpnext.sale_fingerprint.sorts_rows_floats_qty", gap_defects.SortedRowFloatQtyFingerprintWorld)
	registry.register_world("erpnext.sale_fingerprint.truncated_items", gap_defects.TruncatedSaleFingerprintWorld)
	registry.register_world("erpnext.sale_fingerprint.sorts_tail", gap_defects.TailSortedSaleFingerprintWorld)
	registry.register_world("erpnext.sale_fingerprint.sorts_two_lines", gap_defects.TwoLineSortedSaleFingerprintWorld)
	registry.law(
		"erpnext.idempotency_payload_completeness",
		LawKind.METAMORPHIC,
		required_classes=_REQUIRED_CLASSES,
		world="erpnext.sale_fingerprint.real",
		version=2,
		description="materially different sale payloads have different idempotency fingerprints",
	)(idempotency_payload_completeness)
