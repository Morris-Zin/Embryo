from __future__ import annotations

import json
import sys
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
from verify.kernel.model import KernelError


@register_dataclass
@dataclass(frozen=True)
class CodecSample:
	amount: Decimal
	pair: tuple[int, str]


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


if __name__ == "__main__":
	unittest.main()
