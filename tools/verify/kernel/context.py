"""Law execution context and non-vacuous coverage accounting (ADR 0011 section 4)."""

from __future__ import annotations

from collections.abc import Callable
from typing import Any

from verify.kernel.codec import encode
from verify.kernel.model import Rejected


class LawViolation(AssertionError):
	"""A boolean predicate explicitly checked by a law evaluated to false."""


class _CheckedEmptyCoverage(frozenset):
	"""Marker for a completed example with checks but no covered classes."""


def _jsonable(value: Any) -> Any:
	return encode(value)


class LawContext:
	"""Per-example state passed to a law.

	The runner constructs one context per example. Coverage is only pending until
	the example completes; rejection discards it, and commit clears it.
	"""

	def __init__(self, world: Any, draw: Callable[[Any], Any]):
		self.world = world
		self._draw_value = draw
		self.drawn: list[Any] = []
		self._pending_classes: set[str] = set()
		self._checks_executed = 0
		self._incomplete = False
		self._committed = False

	def draw(self, strategy: Any) -> Any:
		value = self._draw_value(strategy)
		self.drawn.append(_jsonable(value))
		return value

	def cover(self, cls: str) -> None:
		self._pending_classes.add(cls)

	def reject(self, reason: str = "") -> None:
		self._pending_classes.clear()
		self._incomplete = True
		raise Rejected(reason)

	def check(self, condition: bool, message: str = "") -> None:
		if not isinstance(condition, bool):
			self._incomplete = True
			raise TypeError("check condition must be a bool")
		self._checks_executed += 1
		if not condition:
			self._incomplete = True
			raise LawViolation(message)

	def check_equal(self, actual: Any, expected: Any, message: str = "") -> None:
		condition = actual == expected
		if condition is False and not message:
			message = f"{actual!r} != {expected!r}"
		self.check(condition, message)

	def commit(self) -> frozenset[str]:
		eligible = not self._committed and not self._incomplete and bool(self._checks_executed)
		committed: frozenset[str] = frozenset(self._pending_classes) if eligible else frozenset()
		self._pending_classes.clear()
		self._committed = True
		if eligible and not committed:
			return _CheckedEmptyCoverage()
		return committed


class CoverageLedger:
	"""Coverage and vacuity accounting for one law run."""

	def __init__(self, required: frozenset[str]):
		self._required = frozenset(required)
		self._examples = 0
		self._rejected = 0
		self._covered: set[str] = set()

	def record_example(self, committed: frozenset[str]) -> None:
		if committed or isinstance(committed, _CheckedEmptyCoverage):
			self._examples += 1
		self._covered.update(committed)

	def record_rejected(self) -> None:
		self._rejected += 1

	@property
	def examples(self) -> int:
		return self._examples

	@property
	def rejected(self) -> int:
		return self._rejected

	@property
	def covered(self) -> frozenset[str]:
		return frozenset(self._covered)

	@property
	def missing(self) -> frozenset[str]:
		return self._required - self._covered

	@property
	def is_vacuous(self) -> bool:
		return self.examples == 0 or bool(self.missing)
