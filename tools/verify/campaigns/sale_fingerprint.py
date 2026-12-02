"""Check sale identity on a finite domain using labelled input partitions.

The labels describe which requests should share a fingerprint. They come from
the constructed inputs and their business meaning. The checker uses neither the
sale fingerprint's canonicalization nor the kernel law's generated examples to
derive the labels.
"""

from __future__ import annotations

import argparse
import json
from collections.abc import Callable, Hashable, Iterable
from copy import deepcopy
from dataclasses import asdict, dataclass
from itertools import product

Payload = dict[str, object]
Case = tuple[Hashable, Payload]

_ROW = {"item_code": "ITEM-A", "qty": "1.000", "uom": "Nos", "rate": "2.00"}
_ALPHABET = (
	_ROW,
	dict(_ROW, qty="1.001"),
	dict(_ROW, item_code="ITEM-B", uom="Box"),
)
_ROUTE_WIDTHS = (8, 99, 100, 101)
_LAW_ID = "erpnext.idempotency_payload_completeness"


@dataclass(frozen=True)
class Obligation:
	name: str
	attempted: int
	observed: int
	semantic_classes: int


@dataclass(frozen=True)
class Finding:
	obligation: str
	expected_equal: bool
	left: Payload
	right: Payload


@dataclass(frozen=True)
class ObservationError:
	obligation: str
	input: Payload
	detail: str


@dataclass(frozen=True)
class CampaignResult:
	obligations: tuple[Obligation, ...]
	findings: tuple[Finding, ...]
	errors: tuple[ObservationError, ...]

	@property
	def outcome(self) -> str:
		if self.errors:
			return "error"
		return "violation" if self.findings else "pass"

	@property
	def passed(self) -> bool:
		return self.outcome == "pass"


def _payload(items: Iterable[dict[str, object]], **changes: object) -> Payload:
	return {
		"customer": "Customer A",
		"warehouse": "Warehouse A",
		"price_list": "Standard",
		"payment_mode": "Cash",
		"override_rate": False,
		"items": list(items),
		**changes,
	}


def _ordered_baskets() -> Iterable[Case]:
	for size in range(1, 5):
		for word in product(range(len(_ALPHABET)), repeat=size):
			yield word, _payload(_ALPHABET[index] for index in word)


def _envelopes() -> Iterable[Case]:
	for customer, warehouse, prices, payment, override in product(
		("Customer A", "Customer B"),
		("Warehouse A", "Warehouse B"),
		("Standard", "Wholesale"),
		(None, "Cash", "Card"),
		(False, True),
	):
		yield (customer, warehouse, prices, payment, override), _payload(
			_ALPHABET, customer=customer, warehouse=warehouse, price_list=prices,
			payment_mode=payment, override_rate=override,
		)


def _normalizations() -> Iterable[Case]:
	# Representations differ while the validated item, quantity, or envelope does not.
	plain = _payload((_ROW, _ALPHABET[1]))
	yield "sale", plain
	yield "sale", plain  # Observe an exact replay as well.
	yield "sale", _payload((_ROW, _ALPHABET[1]), customer=" Customer A ", payment_mode=" Cash ")
	yield "sale", _payload((dict(_ROW, item_code=" ITEM-A ", uom=" Nos "), _ALPHABET[1]))
	yield "sale", _payload((dict(_ROW, qty=1), dict(_ALPHABET[1], qty="1.0010")))
	yield "sale", _payload((dict(_ROW, rate=None), dict(_ALPHABET[1], rate="3.99", discount_amount="7.00")))
	yield "sale", _payload((dict(reversed(list(_ROW.items()))), _ALPHABET[1]))
	yield "sale", dict(reversed(list(plain.items())))


def _rate_overrides() -> Iterable[Case]:
	missing = {key: value for key, value in _ROW.items() if key != "rate"}
	for key, row in (
		("missing", missing),
		("missing", dict(_ROW, rate=None)),
		("zero", dict(_ROW, rate="0.00")),
		("zero", dict(_ROW, rate="-0.00")),
		("two", _ROW),
		("two", dict(_ROW, rate=2)),
		("three", dict(_ROW, rate="3.00")),
	):
		yield key, _payload((_ALPHABET[2], row), override_rate=True)


def _rate_precision() -> Iterable[Case]:
	# The invoice rate can use three decimal places. The fingerprint receives
	# the validated rate before the document applies its configured precision.
	for mills in range(120, 130):
		yield mills, _payload((dict(_ROW, qty="2.000", rate=f"10.{mills}"),), override_rate=True)
	yield 123, _payload((dict(_ROW, qty=2, rate="10.1230"),), override_rate=True)


def _route_width(width: int) -> Iterable[Case]:
	# Distinct rows make omission and reordering independently observable.
	items = [dict(_ROW, item_code=f"ITEM-{index}") for index in range(width)]
	yield "original", _payload(items, override_rate=True)
	for index in (0, width // 2, width - 1):
		omitted = items[:index] + items[index + 1 :]
		yield (index, "omitted"), _payload(omitted, override_rate=True)
		for field, value in (("qty", "1.001"), ("item_code", "ITEM-X"), ("uom", "Box"), ("rate", "2.01")):
			replaced = items[:index] + [dict(items[index], **{field: value})] + items[index + 1 :]
			yield (index, field), _payload(replaced, override_rate=True)
	yield "swapped", _payload(items[:-2] + items[-2:][::-1], override_rate=True)


def _partitions() -> Iterable[tuple[str, Iterable[Case]]]:
	yield "ordered_baskets_1_to_4", _ordered_baskets()
	yield "envelope_field_combinations", _envelopes()
	yield "equivalent_representations", _normalizations()
	yield "overridden_rates", _rate_overrides()
	yield "override_rate_precision", _rate_precision()
	for width in _ROUTE_WIDTHS:
		yield f"basket_width_{width}", _route_width(width)


def evaluate(fingerprint: Callable[..., str]) -> CampaignResult:
	"""Compare the observed and specified equivalence relations for every obligation.

	The two maps detect a split within a named class or a collision between classes
	in one pass. Retain the first witness of each kind per obligation. A failure to
	obtain a fingerprint remains an observation error even when a witness exists.
	"""
	obligations = []
	findings = []
	errors = []
	for name, generated in _partitions():
		cases = tuple(generated)
		by_class: dict[Hashable, tuple[str, Payload]] = {}
		by_fingerprint: dict[str, tuple[Hashable, Payload]] = {}
		conflicts: dict[bool, Finding] = {}
		observed = 0
		for identity, payload in cases:
			try:
				value = fingerprint(**deepcopy(payload))
				if not isinstance(value, str) or not value:
					raise ValueError("fingerprint must be a nonempty string")
			except Exception as exc:  # noqa: BLE001 - Adapter failures are incomplete observations.
				if not errors or errors[-1].obligation != name:
					errors.append(ObservationError(name, deepcopy(payload), f"{type(exc).__name__}: {exc}"))
				continue
			observed += 1
			previous_value, previous_input = by_class.setdefault(identity, (value, payload))
			if value != previous_value and True not in conflicts:
				conflicts[True] = Finding(name, True, deepcopy(previous_input), deepcopy(payload))
			previous_class, previous_input = by_fingerprint.setdefault(value, (identity, payload))
			if identity != previous_class and False not in conflicts:
				conflicts[False] = Finding(name, False, deepcopy(previous_input), deepcopy(payload))
		obligations.append(Obligation(name, len(cases), observed, len({identity for identity, _ in cases})))
		findings.extend(conflicts.values())
	return CampaignResult(tuple(obligations), tuple(findings), tuple(errors))


def main(argv: list[str] | None = None) -> int:
	"""Measure the known fault corpus without changing the verification gate."""
	from verify.kernel.canaries import corpus_from_pack
	from verify.kernel.registry import Registry
	from verify.packs.erpnext.gap_defects import RealSaleFingerprintWorld

	parser = argparse.ArgumentParser(description=__doc__)
	parser.add_argument("--witnesses", action="store_true", help="include complete input pairs and observation errors")
	args = parser.parse_args(argv)
	pack = "verify.packs.erpnext"
	registry = Registry()
	registry.load_pack(pack)
	control = evaluate(RealSaleFingerprintWorld().fingerprint)
	cases = [case for case in corpus_from_pack(pack).canaries() if _LAW_ID in case.law_ids]
	faults = {
		case.case_id: evaluate(registry.world(case.world)().fingerprint)
		for case in cases
	}
	def report(result: CampaignResult) -> dict:
		return {
			"outcome": result.outcome,
			"obligations": [asdict(obligation) for obligation in result.obligations],
			"findings": [asdict(finding) for finding in result.findings] if args.witnesses else len(result.findings),
			"errors": [asdict(error) for error in result.errors] if args.witnesses else len(result.errors),
		}

	print(json.dumps({"control": report(control), "known_faults": {name: report(result) for name, result in faults.items()}}, indent=2))
	return int(not control.passed or not faults or any(result.outcome != "violation" for result in faults.values()))


if __name__ == "__main__":
	raise SystemExit(main())
