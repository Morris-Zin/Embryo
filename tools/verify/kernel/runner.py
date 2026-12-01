"""Hypothesis runner for verification laws (ADR 0011, contract shard S3).

The real S2 implementation lives in ``verify.kernel.context``. That module is
imported lazily inside ``run_law`` so this runner can be imported and tested
while S2 is being built in parallel. Tests and adapters may inject lightweight
implementations with the ``context_cls`` and ``ledger_cls`` keyword arguments;
when either is ``None`` the real ``LawContext`` or ``CoverageLedger`` is
imported and used. Injected contexts must implement the S2 ``LawContext`` API
and injected ledgers must implement the S2 ``CoverageLedger`` API.
"""

from __future__ import annotations

import json
import time
from collections.abc import Callable, Sequence
from typing import Any

import hypothesis
from hypothesis import HealthCheck, given, seed, settings
from hypothesis import errors as hypothesis_errors
from hypothesis import strategies as st

from verify.kernel.model import (
	KernelError,
	LawResult,
	LawSpec,
	Level,
	Outcome,
	Rejected,
	Tier,
)

TIER_SETTINGS = {Tier.EDIT: 25, Tier.PR: 200, Tier.NIGHTLY: 2000}


class _BudgetExceeded(Exception):
	"""Internal control-flow exception used to stop generation at the budget."""


def _json_text(value: Any, *, indent: int | None = None) -> str:
	try:
		return json.dumps(
			value,
			sort_keys=True,
			separators=(",", ":") if indent is None else None,
			indent=indent,
			default=repr,
		)
	except (TypeError, ValueError):
		return json.dumps(repr(value))


def _compact_json(value: Any) -> str:
	return _json_text(value)


def _counterexample_text(drawn: Sequence[Any]) -> str:
	values = list(drawn)
	pretty = _json_text(values, indent=2)
	if len(pretty.splitlines()) <= 10:
		return pretty
	return _compact_json(values)


def _drawn_values(ctx: Any) -> list[Any]:
	if ctx is None:
		return []
	return list(getattr(ctx, "drawn", ()) or ())


def _budget_exceeded(start: float, budget_s: float | None) -> bool:
	if budget_s is None:
		return False
	if budget_s <= 0:
		return True
	return time.monotonic() - start > budget_s


def _result(
	spec: LawSpec,
	outcome: Outcome,
	ledger: Any,
	start: float,
	*,
	level: Level = Level.UNVERIFIED,
	counterexample: str | None = None,
	replay: str | None = None,
	detail: str = "",
) -> LawResult:
	return LawResult(
		law_id=spec.id,
		outcome=outcome,
		examples=ledger.examples,
		covered_classes=frozenset(ledger.covered),
		missing_classes=frozenset(ledger.missing),
		level=level,
		duration_s=time.monotonic() - start,
		counterexample=counterexample,
		replay=replay,
		detail=detail,
	)


def _error_result(law_id: str, detail: str) -> LawResult:
	return LawResult(law_id=law_id, outcome=Outcome.ERROR, detail=detail)


def _terminal_inconclusive(law_id: str, detail: str = "budget exceeded") -> LawResult:
	return LawResult(law_id=law_id, outcome=Outcome.INCONCLUSIVE, detail=detail)


def _replay_draw(recorded: Sequence[Any]) -> Callable[[Any], Any]:
	remaining = list(recorded)

	def draw(strategy: Any) -> Any:
		if not remaining:
			raise IndexError("fixture draw sequence exhausted")
		return remaining.pop(0)

	return draw


def _run_fixture(
	spec: LawSpec,
	world_factory: Callable[[], Any],
	fixture: Any,
	context_cls: type[Any],
	ledger: Any,
) -> list[Any] | None:
	"""Run one fixture. Return failing drawn values, or None when non-failing."""

	ctx = None
	try:
		world = world_factory()
		world.reset()
		ctx = context_cls(world, _replay_draw(fixture.drawn))
		spec.func(ctx)
	except Rejected:
		ledger.record_rejected()
		return None
	except Exception:  # noqa: BLE001 - law failures may be any exception type
		return _drawn_values(ctx)

	try:
		committed = ctx.commit()
	except Exception:  # noqa: BLE001 - context failures fail closed
		return _drawn_values(ctx)
	ledger.record_example(committed)
	return None


def _run_generated(
	spec: LawSpec,
	world_factory: Callable[[], Any],
	ledger: Any,
	context_cls: type[Any],
	*,
	tier: Tier,
	seed_value: int,
	example_count: int,
	budget_s: float | None,
	start: float,
) -> tuple[str, Any]:
	"""Run the Hypothesis portion.

	Returns ``(status, payload)``. Status is one of ``completed``, ``failure``,
	``flaky``, ``budget``, ``exhausted`` or ``error``. For ``failure`` the
	payload is the drawn-value list; for ``error`` it is a detail string.
	"""

	failure_drawn: list[Any] = []

	def execute_example(data: Any) -> None:
		nonlocal failure_drawn
		if _budget_exceeded(start, budget_s):
			raise _BudgetExceeded
		ctx = None
		try:
			world = world_factory()
			world.reset()
			ctx = context_cls(world, lambda strategy: data.draw(strategy))
			spec.func(ctx)
		except Rejected:
			ledger.record_rejected()
			hypothesis.reject()
		except _BudgetExceeded:
			raise
		except Exception:
			failure_drawn = _drawn_values(ctx)
			raise

		if _budget_exceeded(start, budget_s):
			failure_drawn = _drawn_values(ctx)
			raise _BudgetExceeded
		try:
			committed = ctx.commit()
			ledger.record_example(committed)
		except Exception:
			failure_drawn = _drawn_values(ctx)
			raise

	test = seed(seed_value)(
		settings(
			max_examples=example_count,
			deadline=None,
			database=None,
			derandomize=False,
			suppress_health_check=[HealthCheck.too_slow],
		)(given(st.data())(execute_example))
	)

	try:
		test()
	except _BudgetExceeded:
		return "budget", None
	except hypothesis_errors.Flaky:
		return "flaky", None
	except hypothesis_errors.Unsatisfiable:
		return "exhausted", None
	except hypothesis_errors.FailedHealthCheck as exc:
		if "filter" in str(exc).lower():
			return "exhausted", None
		return "error", str(exc)
	except Exception:  # noqa: BLE001 - Hypothesis re-raises the law exception
		return "failure", failure_drawn
	return "completed", None


def run_law(
	spec: LawSpec,
	world_factory: Callable[[], Any],
	*,
	tier: Tier,
	seed: int = 0,
	max_examples: int | None = None,
	budget_s: float | None = None,
	fixtures: Sequence[Any] = (),
	context_cls: type[Any] | None = None,
	ledger_cls: type[Any] | None = None,
) -> LawResult:
	"""Run one law and return its terminal result.

	``context_cls`` and ``ledger_cls`` are dependency-injection hooks for tests.
	They default to the real S2 classes, imported lazily only when needed.
	"""

	start = time.monotonic()
	if context_cls is None or ledger_cls is None:
		from verify.kernel.context import CoverageLedger, LawContext

		if context_cls is None:
			context_cls = LawContext
		if ledger_cls is None:
			ledger_cls = CoverageLedger

	try:
		tier = Tier(tier)
	except ValueError as exc:
		raise KernelError(f"unknown verification tier: {tier!r}") from exc
	example_count = TIER_SETTINGS[tier] if max_examples is None else max_examples
	if example_count < 0:
		raise KernelError("max_examples must be non-negative")

	ledger = ledger_cls(frozenset(spec.required_classes))
	matching_fixtures = sorted(
		(fixture for fixture in fixtures if fixture.law_id == spec.id),
		key=lambda fixture: getattr(fixture, "case_id", ""),
	)

	failing_drawn: list[Any] | None = None
	for fixture in matching_fixtures:
		if _budget_exceeded(start, budget_s):
			return _result(
				spec,
				Outcome.INCONCLUSIVE,
				ledger,
				start,
				detail="budget exceeded",
			)
		failing_drawn = _run_fixture(spec, world_factory, fixture, context_cls, ledger)
		if failing_drawn is not None:
			break

	status = "completed"
	error_detail = ""
	if failing_drawn is None and not _budget_exceeded(start, budget_s):
		if example_count > 0:
			status, payload = _run_generated(
				spec,
				world_factory,
				ledger,
				context_cls,
				tier=tier,
				seed_value=seed,
				example_count=example_count,
				budget_s=budget_s,
				start=start,
			)
			if status == "failure":
				failing_drawn = list(payload)
			elif status == "error":
				error_detail = str(payload)
	elif failing_drawn is None:
		status = "budget"

	if status == "budget" or _budget_exceeded(start, budget_s):
		return _result(
			spec,
			Outcome.INCONCLUSIVE,
			ledger,
			start,
			detail="budget exceeded",
		)
	if failing_drawn is not None:
		counterexample = _counterexample_text(failing_drawn)
		return _result(
			spec,
			Outcome.FAIL,
			ledger,
			start,
			counterexample=counterexample,
			replay=f"python tools/verify replay --law {spec.id} --seed {seed}",
			detail=_compact_json({"law_id": spec.id, "drawn": failing_drawn}),
		)
	if status == "flaky":
		return _result(spec, Outcome.ERROR, ledger, start, detail="nondeterministic")
	if status == "error":
		return _result(spec, Outcome.ERROR, ledger, start, detail=error_detail)
	if ledger.is_vacuous:
		return _result(spec, Outcome.VACUOUS, ledger, start)

	level = spec.max_level if spec.max_level.rank >= Level.TESTED.rank else Level.TESTED
	return _result(spec, Outcome.PASS, ledger, start, level=level)


def run_laws(
	registry: Any,
	tier: Tier,
	*,
	seed: int = 0,
	fixtures: Sequence[Any] = (),
	budget_s: float | None = None,
	only: Sequence[str] | None = None,
	context_cls: type[Any] | None = None,
	ledger_cls: type[Any] | None = None,
) -> tuple[LawResult, ...]:
	"""Run every frozen required law once, in sorted law-ID order.

	If ``only`` is supplied, deselected required laws are represented by a
	``SKIPPED`` result rather than omitted, preserving frozen-ID accounting.
	``budget_s`` is treated as a budget for the whole run, with the remaining
	time handed to each law.
	"""

	required_ids = tuple(sorted(registry.freeze(tier)))
	selected = None if only is None else frozenset(only)
	results: list[LawResult] = []
	deadline = None if budget_s is None else time.monotonic() + budget_s

	for law_id in required_ids:
		if selected is not None and law_id not in selected:
			results.append(LawResult(law_id=law_id, outcome=Outcome.SKIPPED))
			continue

		try:
			spec = registry.get(law_id)
		except Exception as exc:  # noqa: BLE001 - registry failures fail closed
			results.append(_error_result(law_id, f"missing law {law_id!r}: {exc}"))
			continue

		if spec.world is None:
			results.append(_error_result(law_id, f"missing world for law {law_id!r}"))
			continue
		try:
			world_factory = registry.world(spec.world)
		except Exception as exc:  # noqa: BLE001 - registry failures fail closed
			results.append(
				_error_result(law_id, f"missing world {spec.world!r} for law {law_id!r}: {exc}")
			)
			continue

		remaining_budget = None
		if deadline is not None:
			remaining_budget = deadline - time.monotonic()
			if remaining_budget <= 0:
				results.append(_terminal_inconclusive(law_id))
				continue
		try:
			result = run_law(
				spec,
				world_factory,
				tier=tier,
				seed=seed,
				budget_s=remaining_budget,
				fixtures=fixtures,
				context_cls=context_cls,
				ledger_cls=ledger_cls,
			)
		except Exception as exc:  # noqa: BLE001 - runner failures fail closed
			result = _error_result(law_id, f"runner error for law {law_id!r}: {exc}")
		results.append(result)

	return tuple(results)
