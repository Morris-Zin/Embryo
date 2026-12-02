from __future__ import annotations

import json
import sys
import tempfile
import unittest
from dataclasses import dataclass
from decimal import Decimal
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from hypothesis import example, given, settings
from hypothesis import strategies as st

from verify.kernel.codec import decode, encode, register_dataclass
from verify.kernel.fixtures import load_fixtures, save_fixture
from verify.kernel.model import KernelError, Outcome, Tier
from verify.kernel.registry import Registry
from verify.kernel.runner import run_law
from verify.packs.toyledger import register as register_toyledger
from verify.packs.toyledger.world import CancelLeaksLedger, ToyLedger


@register_dataclass
@dataclass(frozen=True)
class CodecSample:
	amount: Decimal
	pair: tuple[int, str]


@register_dataclass
@dataclass(frozen=True)
class CodecMapping:
	by_key: dict[str, tuple[int, str]]


_HASHABLE = st.one_of(
	st.none(),
	st.booleans(),
	st.integers(min_value=-1000, max_value=1000),
	st.text(max_size=8),
	st.decimals(min_value=-1000, max_value=1000, places=3, allow_nan=False, allow_infinity=False),
	st.tuples(st.integers(min_value=-10, max_value=10), st.text(max_size=4)),
)
_SCALARS = st.one_of(
	st.none(),
	st.booleans(),
	st.integers(min_value=-1000, max_value=1000),
	st.text(max_size=8),
	st.floats(allow_nan=False, allow_infinity=False),
	st.decimals(min_value=-1000, max_value=1000, places=3, allow_nan=False, allow_infinity=False),
	st.dates(),
	st.datetimes(),
)


def _containers(children):
	return st.one_of(
		st.lists(children, max_size=3),
		st.tuples(children, children),
		st.dictionaries(st.text(max_size=6), children, max_size=3),
		st.frozensets(_HASHABLE, max_size=3),
	)


_NESTED_VALUES = st.recursive(_SCALARS, _containers, max_leaves=8)


class CodecTests(unittest.TestCase):
	@given(st.permutations(("warehouse", "company", "__t")))
	@settings(max_examples=10, deadline=None, database=None, derandomize=True)
	def test_mapping_order_survives_json_and_nested_dataclass(self, keys):
		mapping = dict.fromkeys(keys, (1, "x"))
		plain = {key: value for key, value in mapping.items() if key != "__t"}
		value = {"input": (CodecMapping(mapping), [plain])}
		restored = decode(json.loads(json.dumps(encode(value), sort_keys=True)))
		record, (restored_plain,) = restored["input"]
		self.assertIsInstance(record, CodecMapping)
		self.assertEqual(tuple(record.by_key.items()), tuple(mapping.items()))
		self.assertEqual(tuple(restored_plain.items()), tuple(plain.items()))

	def test_legacy_ordinary_json_maps_are_interpreted_in_canonical_key_order(self):
		legacy = {"warehouse": "A", "company": "B"}
		self.assertEqual(tuple(decode(legacy)), ("company", "warehouse"))
		self.assertEqual(encode(decode(legacy)), legacy)

	@given(_NESTED_VALUES)
	@settings(max_examples=20, deadline=None, database=None, derandomize=True)
	@example(Decimal("0.005"))
	@example((Decimal("0.005"), {"amounts": [Decimal("0.005")]}))
	def test_round_trip_nested_typed_json(self, value):
		encoded = encode(value)
		json.dumps(encoded, sort_keys=True, allow_nan=False)
		self.assertEqual(decode(encoded), value)
		self.assertEqual(encode(decode(encoded)), encoded)

	def test_decimal_and_tuple_tags_are_explicit(self):
		encoded = encode((Decimal("0.005"),))
		self.assertEqual(
			encoded,
			{"__t": "tuple", "items": [{"__t": "decimal", "value": "0.005"}]},
		)
		self.assertEqual(decode(encoded), (Decimal("0.005"),))

	def test_tag_key_in_user_dictionary_is_escaped(self):
		value = {"__t": "decimal", "value": "not a decimal"}
		encoded = encode(value)
		self.assertEqual(encoded["__t"], "dict")
		self.assertEqual(decode(encoded), value)

	def test_frozen_dataclass_round_trip(self):
		value = CodecSample(amount=Decimal("0.005"), pair=(7, "seven"))
		encoded = encode(value)
		self.assertEqual(encoded["__t"], "dataclass")
		self.assertEqual(decode(encoded), value)

	def test_unknown_type_raises_kernel_error(self):
		with self.assertRaises(KernelError):
			encode(object())

	def test_non_finite_float_raises_kernel_error(self):
		with self.assertRaises(KernelError):
			encode(float("nan"))
		with self.assertRaises(KernelError):
			encode(float("inf"))

	def test_unregistered_or_mutable_dataclass_raises_kernel_error(self):
		@dataclass(frozen=True)
		class Unregistered:
			value: int

		@dataclass
		class Mutable:
			value: int

		with self.assertRaises(KernelError):
			encode(Unregistered(1))
		with self.assertRaises(KernelError):
			register_dataclass(Mutable)

	def test_unknown_or_malformed_tag_raises_kernel_error(self):
		with self.assertRaises(KernelError):
			decode({"__t": "mystery"})
		with self.assertRaises(KernelError):
			decode({"__t": "decimal", "value": 1})
		with self.assertRaises(KernelError):
			decode({"__t": "tuple", "items": [], "extra": True})

	def test_toyledger_fixture_replays_exact_counterexample(self):
		registry = Registry()
		register_toyledger(registry)
		spec = registry.get("toy.cancel_inverse")
		failing = run_law(spec, CancelLeaksLedger, tier=Tier.EDIT, seed=0, max_examples=5)
		self.assertEqual(failing.outcome, Outcome.FAIL)
		drawn = json.loads(failing.detail)["drawn"]

		with tempfile.TemporaryDirectory() as tmp:
			save_fixture(tmp, spec.id, spec.version, drawn, note="codec end-to-end counterexample", encoded=True)
			fixtures = load_fixtures(tmp)

			replayed_failure = run_law(
				spec,
				CancelLeaksLedger,
				tier=Tier.EDIT,
				seed=0,
				max_examples=0,
				fixtures=fixtures,
			)
			self.assertEqual(replayed_failure.outcome, Outcome.FAIL)
			self.assertEqual(replayed_failure.counterexample, failing.counterexample)

			replayed_pass = run_law(
				spec,
				ToyLedger,
				tier=Tier.EDIT,
				seed=0,
				max_examples=5,
				fixtures=fixtures,
			)
			self.assertEqual(replayed_pass.outcome, Outcome.PASS)



class DatetimeFoldTests(unittest.TestCase):
	def test_fold_survives_round_trip_and_keeps_fixture_identity_distinct(self):
		from datetime import datetime as dt

		first = dt(2026, 11, 1, 1, 30, fold=0)
		second = dt(2026, 11, 1, 1, 30, fold=1)
		self.assertEqual(decode(encode(second)).fold, 1)
		self.assertEqual(decode(encode(first)).fold, 0)
		self.assertNotEqual(encode(first), encode(second))
		self.assertEqual(encode(first), {"__t": "datetime", "value": "2026-11-01T01:30:00"})



class NamedZoneTests(unittest.TestCase):
	def test_named_zone_replays_with_its_dst_rules(self):
		from datetime import datetime as dt
		from datetime import timedelta
		from zoneinfo import ZoneInfo, ZoneInfoNotFoundError

		try:
			zone = ZoneInfo("America/New_York")
		except ZoneInfoNotFoundError:
			self.skipTest("no IANA time zone database on this host")
		original = dt(2026, 3, 7, 12, 0, tzinfo=zone)
		replayed = decode(encode(original))
		self.assertIs(replayed.tzinfo, original.tzinfo)
		self.assertEqual((replayed + timedelta(days=1)).utcoffset(), (original + timedelta(days=1)).utcoffset())
		self.assertEqual(encode(original), {"__t": "datetime", "value": "2026-03-07T12:00:00", "tz": "America/New_York"})

	def test_unreplayable_tzinfo_is_rejected(self):
		from datetime import datetime as dt
		from datetime import timedelta, tzinfo

		class Custom(tzinfo):
			def utcoffset(self, value):
				return timedelta(hours=1)

			def dst(self, value):
				return timedelta(0)

		with self.assertRaises(KernelError):
			encode(dt(2026, 1, 1, tzinfo=Custom()))

	def test_fixed_offset_shape_is_unchanged(self):
		from datetime import datetime as dt
		from datetime import timezone

		value = dt(2026, 1, 1, 9, 0, tzinfo=timezone.utc)
		self.assertEqual(encode(value), {"__t": "datetime", "value": "2026-01-01T09:00:00+00:00"})
		self.assertEqual(decode(encode(value)), value)


if __name__ == "__main__":
	unittest.main()
