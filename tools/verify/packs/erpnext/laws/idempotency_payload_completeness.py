"""Sale idempotency fingerprints must distinguish every economically material payload field."""

from __future__ import annotations

from copy import deepcopy
from datetime import datetime, timedelta
from decimal import Decimal

from hypothesis import strategies as st

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind
from verify.kernel.registry import Registry
from verify.packs.erpnext import gap_defects

SEMANTIC_FIELD = "semantic_field"
LINE_ORDER = "line_order"
NONSEMANTIC_EQUIVALENCE = "nonsemantic_equivalence"
_REQUIRED_CLASSES = frozenset({SEMANTIC_FIELD, LINE_ORDER, NONSEMANTIC_EQUIVALENCE})


def _money_text(draw, maximum=200):
	return f"{draw(st.integers(min_value=0, max_value=maximum))}.{draw(st.integers(min_value=0, max_value=99)):02d}"


def _qty_text(draw):
	return f"{draw(st.integers(min_value=1, max_value=99))}.{draw(st.integers(min_value=0, max_value=999)):03d}"


@st.composite
def sale_payloads(draw):
	first = {
		"item_code": f"ITEM-{draw(st.integers(min_value=0, max_value=3))}",
		"qty": _qty_text(draw),
		"uom": draw(st.sampled_from(("Nos", "Box"))),
		"rate": _money_text(draw),
		"discount_amount": _money_text(draw, maximum=20),
	}
	second = {
		"item_code": first["item_code"],
		"qty": _qty_text(draw),
		"uom": first["uom"],
		"rate": _money_text(draw),
		"discount_amount": _money_text(draw, maximum=20),
	}
	if second["qty"] == first["qty"]:
		second["qty"] = str(Decimal(second["qty"]) + Decimal("0.001"))
	if second["rate"] == first["rate"]:
		second["rate"] = str(Decimal(second["rate"]) + Decimal("0.01"))
	day = draw(st.integers(min_value=1, max_value=27))
	hour = draw(st.integers(min_value=0, max_value=22))
	minute = draw(st.integers(min_value=0, max_value=59))
	second_of_minute = draw(st.integers(min_value=0, max_value=58))
	return {
		"customer": f"Customer-{draw(st.integers(min_value=0, max_value=3))}",
		"warehouse": f"Shop-{draw(st.integers(min_value=0, max_value=3))}",
		"price_list": f"Price-{draw(st.integers(min_value=0, max_value=2))}",
		"payment_mode": draw(st.sampled_from(("Cash", "Card", None))),
		"posting_date": f"2026-01-{day:02d}",
		"posting_time": f"{hour:02d}:{minute:02d}:{second_of_minute:02d}",
		"override_rate": draw(st.booleans()),
		"items": [first, second],
	}


def _decimal_plus(value, increment) -> str:
	return str(Decimal(str(value)) + Decimal(increment))


def _next_date(value: str) -> str:
	return (datetime.fromisoformat(value).date() + timedelta(days=1)).isoformat()


def _next_second(value: str) -> str:
	return (datetime.strptime(value, "%H:%M:%S") + timedelta(seconds=1)).strftime("%H:%M:%S")


def _mutation(payload, mutate):
	mutant = deepcopy(payload)
	mutate(mutant)
	return mutant


def _semantic_variants(payload):
	variants = [
		("customer", _mutation(payload, lambda row: row.update(customer=row["customer"] + "-changed"))),
		("warehouse", _mutation(payload, lambda row: row.update(warehouse=row["warehouse"] + "-changed"))),
		("posting date", _mutation(payload, lambda row: row.update(posting_date=_next_date(row["posting_date"])))),
		("posting time", _mutation(payload, lambda row: row.update(posting_time=_next_second(row["posting_time"])))),
		("override rate flag", _mutation(payload, lambda row: row.update(override_rate=not row["override_rate"]))),
		("item code", _mutation(payload, lambda row: row["items"][0].update(item_code=row["items"][0]["item_code"] + "-X"))),
		("quantity", _mutation(payload, lambda row: row["items"][0].update(qty=_decimal_plus(row["items"][0]["qty"], "0.001")))),
		(
			"UOM",
			_mutation(
				payload,
				lambda row: row["items"][0].update(uom="Box" if row["items"][0]["uom"] == "Nos" else "Nos"),
			),
		),
		("rate", _mutation(payload, lambda row: row["items"][0].update(rate=_decimal_plus(row["items"][0]["rate"], "0.01")))),
		(
			"discount",
			_mutation(
				payload,
				lambda row: row["items"][0].update(
					discount_amount=_decimal_plus(row["items"][0]["discount_amount"], "0.01")
				),
			),
		),
	]
	swapped = deepcopy(payload)
	swapped["items"] = list(reversed(swapped["items"]))
	variants.append(("line order", swapped))
	return variants


def idempotency_payload_completeness(ctx: LawContext) -> None:
	payload = ctx.draw(sale_payloads())
	fingerprint = ctx.world.fingerprint(**deepcopy(payload))

	for label, mutant in _semantic_variants(payload):
		mutant_fingerprint = ctx.world.fingerprint(**mutant)
		ctx.check(mutant_fingerprint != fingerprint, f"fingerprint must change when {label} changes")

	low_collision = deepcopy(payload)
	low_collision["items"][0]["qty"] = "1000000000000000.01"
	high_collision = deepcopy(payload)
	high_collision["items"][0]["qty"] = "1000000000000000.02"
	ctx.check(
		ctx.world.fingerprint(**high_collision) != ctx.world.fingerprint(**low_collision),
		"fingerprint must not collapse distinct hundredths through binary float",
	)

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
	equivalent_decimal = deepcopy(payload)
	equivalent_decimal["items"][0]["qty"] += "0"
	ctx.check_equal(
		ctx.world.fingerprint(**equivalent_decimal),
		fingerprint,
		"equivalent Decimal spellings must canonicalize to the same fingerprint",
	)

	ctx.cover(SEMANTIC_FIELD)
	ctx.cover(LINE_ORDER)
	ctx.cover(NONSEMANTIC_EQUIVALENCE)


def register(registry: Registry) -> None:
	registry.register_world("erpnext.sale_fingerprint.real", gap_defects.RealSaleFingerprintWorld)
	registry.register_world("erpnext.sale_fingerprint.omits_override_rate", gap_defects.OverrideRateOmissionFingerprintWorld)
	registry.register_world("erpnext.sale_fingerprint.sorts_rows_floats_qty", gap_defects.SortedRowFloatQtyFingerprintWorld)
	registry.law(
		"erpnext.idempotency_payload_completeness",
		LawKind.METAMORPHIC,
		required_classes=_REQUIRED_CLASSES,
		world="erpnext.sale_fingerprint.real",
		description="materially different sale payloads have different idempotency fingerprints",
	)(idempotency_payload_completeness)
