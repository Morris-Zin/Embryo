"""Hypothesis runner for verification laws (ADR 0011, contract shard S3)."""

from __future__ import annotations

import json
import shlex
import time
from builtins import ExceptionGroup
from collections.abc import Callable, Mapping, Sequence
from typing import Any

import hypothesis
from hypothesis import HealthCheck, Phase, given, seed, settings
from hypothesis import errors as hypothesis_errors
from hypothesis import strategies as st

from verify.kernel.codec import decode
from verify.kernel.context import CoverageLedger, LawContext, LawViolation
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
# Laws that need a live bench restore a database template per example (about a
# minute on the WSL bench), so they get their own, smaller budgets. Nightly is
# where live laws get depth; the PR tier proves the live path works at all.
LIVE_TIER_SETTINGS = {Tier.EDIT: 0, Tier.PR: 20, Tier.NIGHTLY: 200}


class _BudgetExceeded(Exception):
	"""Internal control-flow exception used to stop generation at the budget."""


class _RunnerError(Exception):
	"""An error in the runner rather than a law failure."""


class _LawFailure(Exception):
	def __init__(self, drawn: list[Any]):
		super().__init__("law execution failed")
		self.drawn = drawn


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
	try:
		examples = ledger.examples
		covered_classes = frozenset(ledger.covered)
		missing_classes = frozenset(ledger.missing)
	except Exception as exc:
		return _error_result(spec.id, f"coverage result: {exc}")
	return LawResult(
		law_id=spec.id,
		outcome=outcome,
		examples=examples,
		covered_classes=covered_classes,
		missing_classes=missing_classes,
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


def _new_context(
	world_factory: Callable[[], Any],
	context_cls: type[Any],
	draw: Callable[[Any], Any],
) -> Any:
	phase = "world_factory()"
	try:
		world = world_factory()
		phase = "world.reset()"
		world.reset()
		phase = "context construction"
		return context_cls(world, draw)
	except Exception as exc:
		raise _RunnerError(f"{phase}: {exc}") from exc


def _guarded_context(context_cls: type[Any]) -> type[Any]:
	class GuardedContext(context_cls):
		_runner_error: _RunnerError | None = None
		_violation: LawViolation | None = None

		def draw(self, strategy: Any) -> Any:
			try:
				return super().draw(strategy)
			except hypothesis_errors.HypothesisException:
				raise
			except Exception as exc:
				self._runner_error = _RunnerError(f"context draw: {exc}")
				raise self._runner_error from exc

		def cover(self, cls: str) -> None:
			try:
				super().cover(cls)
			except Exception as exc:
				self._runner_error = _RunnerError(f"context coverage: {exc}")
				raise self._runner_error from exc

		def check(self, condition: bool, message: str = "") -> None:
			try:
				super().check(condition, message)
			except LawViolation as exc:
				if self._violation is None:
					self._violation = exc
				raise
			except Exception as exc:
				self._runner_error = _RunnerError(f"context check: {exc}")
				raise self._runner_error from exc

		def check_equal(self, actual: Any, expected: Any, message: str = "") -> None:
			try:
				super().check_equal(actual, expected, message)
			except (LawViolation, _RunnerError):
				raise
			except Exception as exc:
				self._runner_error = _RunnerError(f"context equality check: {exc}")
				raise self._runner_error from exc

	return GuardedContext


def _call_law(spec: LawSpec, ctx: Any) -> None:
	try:
		spec.func(ctx)
	except (Rejected, _RunnerError, hypothesis_errors.HypothesisException):
		raise
	except Exception as exc:
		raise _RunnerError(f"law execution: {type(exc).__name__}: {exc}") from exc
	finally:
		# Caught evidence errors and violations still determine the example outcome.
		if ctx._runner_error is not None:
			raise ctx._runner_error
		if ctx._violation is not None:
			raise ctx._violation


def _run_fixture(
	spec: LawSpec,
	world_factory: Callable[[], Any],
	fixture: Any,
	context_cls: type[Any],
	ledger: Any,
) -> tuple[list[Any] | None, str]:
	"""Replay one fixture, returning failure evidence or raising on replay errors."""

	recorded = fixture.drawn
	consumed = 0
	draw_error: _RunnerError | None = None

	def draw(strategy: Any) -> Any:
		nonlocal consumed, draw_error
		if consumed == len(recorded):
			draw_error = _RunnerError("draw sequence exhausted")
			raise draw_error
		try:
			value = decode(recorded[consumed])
		except Exception as exc:
			draw_error = _RunnerError(f"cannot decode draw {consumed + 1}: {exc}")
			raise draw_error from exc
		consumed += 1
		return value

	ctx = _new_context(world_factory, context_cls, draw)
	rejected = False
	failed = False
	try:
		_call_law(spec, ctx)
	except Rejected:
		rejected = True
	except LawViolation:
		failed = True

	if draw_error is not None:
		raise draw_error
	if consumed != len(recorded):
		raise _RunnerError(f"{len(recorded) - consumed} unconsumed draws")
	unchecked_detail = f"fixture {fixture.case_id} no longer reaches a checked outcome"
	if rejected:
		ledger.record_rejected()
		return list(recorded), unchecked_detail
	if failed:
		return _drawn_values(ctx), ""

	previous_examples = ledger.examples
	ledger.record_example(ctx.commit())
	if ledger.examples == previous_examples:
		return list(recorded), unchecked_detail
	return None, ""


def replay_law_case(spec: LawSpec, world_factory: Callable[[], Any], fixture: Any) -> tuple[Outcome, str]:
	"""Replay one observed case without suite-level coverage requirements.

	Only an executed law assertion can produce FAIL. Rejected or unchecked
	cases are VACUOUS, so they cannot serve as evidence of a canary kill.
	"""
	ledger = CoverageLedger(frozenset())
	try:
		if fixture.law_id != spec.id:
			return Outcome.ERROR, "fixture belongs to a different law"
		failure, detail = _run_fixture(spec, world_factory, fixture, _guarded_context(LawContext), ledger)
	except Exception as exc:
		return Outcome.ERROR, str(exc)
	if failure is None:
		return Outcome.PASS, ""
	return (Outcome.VACUOUS, detail) if detail else (Outcome.FAIL, "")


def _run_generated(
	spec: LawSpec,
	world_factory: Callable[[], Any],
	ledger: Any,
	context_cls: type[Any],
	*,
	seed_value: int,
	example_count: int,
	phases: Sequence[Phase] | None,
	budget_s: float | None,
	start: float,
) -> tuple[str, Any]:
	"""Run the Hypothesis portion.

	Returns ``(status, payload)``. Status is one of ``completed``, ``failure``,
	``flaky``, ``budget``, ``exhausted`` or ``error``. For ``failure`` the
	payload is the drawn-value list; for ``error`` it is a detail string.
	"""

	runner_error: str | None = None
	first_failure: list[Any] | None = None
	budget_hit = False

	def check_budget() -> None:
		nonlocal budget_hit
		if _budget_exceeded(start, budget_s):
			budget_hit = True
			raise _BudgetExceeded

	def execute_example(data: Any) -> None:
		nonlocal runner_error, first_failure
		if runner_error is not None:
			raise _RunnerError(runner_error)
		phase = "example budget check"
		rejected = False
		try:
			check_budget()
			ctx = _new_context(world_factory, context_cls, data.draw)
			phase = "law execution"
			try:
				_call_law(spec, ctx)
			except Rejected:
				phase = "rejected example accounting"
				ledger.record_rejected()
				rejected = True
			except hypothesis_errors.UnsatisfiedAssumption:
				rejected = True
			except LawViolation as exc:
				check_budget()
				phase = "counterexample collection"
				drawn = _drawn_values(ctx)
				if first_failure is None:
					first_failure = drawn
				raise _LawFailure(drawn) from exc

			phase = "example budget check"
			check_budget()
			if not rejected:
				phase = "context commit"
				committed = ctx.commit()
				phase = "coverage accounting"
				ledger.record_example(committed)
		except (_BudgetExceeded, _LawFailure):
			raise
		except _RunnerError as exc:
			runner_error = str(exc)
			raise
		except Exception as exc:
			runner_error = f"{phase}: {exc}"
			raise _RunnerError(runner_error) from exc
		if rejected:
			hypothesis.reject()

	try:
		test = seed(seed_value)(
			settings(
				max_examples=example_count,
				deadline=None,
				database=None,
				derandomize=False,
				phases=settings.default.phases if phases is None else phases,
				suppress_health_check=[HealthCheck.too_slow],
			)(given(st.data())(execute_example))
		)
		test()
	except Exception as exc:
		if runner_error is not None:
			return "error", runner_error
		if budget_hit:
			# Expiry during confirmation or shrinking can mask Hypothesis's failure.
			if first_failure is not None:
				return "failure", first_failure
			return "budget", None
		return _generated_exception(exc)
	return "completed", None


def _generated_exception(exc: Exception) -> tuple[str, Any]:
	if isinstance(exc, hypothesis_errors.Flaky):
		return "flaky", None
	if isinstance(exc, hypothesis_errors.Unsatisfiable):
		return "exhausted", None
	if isinstance(exc, hypothesis_errors.FailedHealthCheck):
		if "filter" in str(exc).lower():
			return "exhausted", None
	if isinstance(exc, _LawFailure):
		return "failure", exc.drawn
	if isinstance(exc, ExceptionGroup) and exc.split(_LawFailure)[1] is None:
		# Hypothesis can report multiple distinct law failures at once.
		while isinstance(exc, ExceptionGroup):
			exc = exc.exceptions[-1]
		return "failure", exc.drawn
	return "error", f"Hypothesis execution: {exc}"


def run_law(
	spec: LawSpec,
	world_factory: Callable[[], Any],
	*,
	tier: Tier,
	pack: str | None = None,
	replay_prefix: Sequence[str] | None = None,
	seed: int = 0,
	max_examples: int | None = None,
	phases: Sequence[Phase] | None = None,
	budget_s: float | None = None,
	fixtures: Sequence[Any] = (),
	context_cls: type[Any] | None = None,
	ledger_cls: type[Any] | None = None,
) -> LawResult:
	"""Run one law and return its terminal result.

	Pass the registered ``pack`` to include a CLI replay command on failure.
	``phases`` overrides Hypothesis phases for this law only.
	``context_cls`` and ``ledger_cls`` are dependency-injection hooks for tests.
	They default to ``LawContext`` and ``CoverageLedger``.
	"""

	start = time.monotonic()
	if context_cls is None:
		context_cls = LawContext
	if ledger_cls is None:
		ledger_cls = CoverageLedger

	try:
		tier = Tier(tier)
	except ValueError as exc:
		raise KernelError(f"unknown verification tier: {tier!r}") from exc
	settings = LIVE_TIER_SETTINGS if spec.needs_bench else TIER_SETTINGS
	example_count = settings[tier] if max_examples is None else max_examples
	if example_count < 0:
		raise KernelError("max_examples must be non-negative")
	context_cls = _guarded_context(context_cls)

	try:
		ledger = ledger_cls(frozenset(spec.required_classes))
	except Exception as exc:
		return _error_result(spec.id, f"ledger construction: {exc}")
	try:
		matching_fixtures = sorted(
			(fixture for fixture in fixtures if fixture.law_id == spec.id),
			key=lambda fixture: fixture.case_id,
		)
	except Exception as exc:
		return _error_result(spec.id, f"fixture selection: {exc}")

	failing_drawn: list[Any] | None = None
	failure_detail = ""
	for fixture in matching_fixtures:
		if _budget_exceeded(start, budget_s):
			return _result(
				spec,
				Outcome.INCONCLUSIVE,
				ledger,
				start,
				detail="budget exceeded",
			)
		try:
			failing_drawn, failure_detail = _run_fixture(spec, world_factory, fixture, context_cls, ledger)
		except Exception as exc:
			return _result(spec, Outcome.ERROR, ledger, start, detail=f"fixture {fixture.case_id}: {exc}")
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
				seed_value=seed,
				example_count=example_count,
				phases=phases,
				budget_s=budget_s,
				start=start,
			)
			if status == "failure":
				failing_drawn = list(payload)
			elif status == "error":
				error_detail = str(payload)
	elif failing_drawn is None:
		status = "budget"

	if status == "error":
		return _result(spec, Outcome.ERROR, ledger, start, detail=error_detail)
	if failing_drawn is not None:
		try:
			counterexample = _counterexample_text(failing_drawn)
			detail = failure_detail or _compact_json({"law_id": spec.id, "drawn": failing_drawn})
		except Exception as exc:
			return _result(spec, Outcome.ERROR, ledger, start, detail=f"counterexample encoding: {exc}")
		replay = None
		if pack is not None:
			replay = shlex.join(
				[
					*(replay_prefix or ("python", "tools/verify")),
					"replay", "--pack", pack, "--tier", tier.value, "--law", spec.id, "--seed", str(seed),
				]
			)
		return _result(
			spec,
			Outcome.FAIL,
			ledger,
			start,
			counterexample=counterexample,
			replay=replay,
			detail=detail,
		)
	if status == "budget" or _budget_exceeded(start, budget_s):
		return _result(
			spec,
			Outcome.INCONCLUSIVE,
			ledger,
			start,
			detail="budget exceeded",
		)
	if status == "flaky":
		return _result(spec, Outcome.ERROR, ledger, start, detail="nondeterministic")
	try:
		is_vacuous = ledger.is_vacuous
	except Exception as exc:
		return _error_result(spec.id, f"coverage vacuity check: {exc}")
	if is_vacuous:
		return _result(spec, Outcome.VACUOUS, ledger, start)
	if status == "exhausted":
		return _result(spec, Outcome.INCONCLUSIVE, ledger, start, detail="generation exhausted")

	level = spec.max_level if spec.max_level.rank >= Level.TESTED.rank else Level.TESTED
	return _result(spec, Outcome.PASS, ledger, start, level=level)


def run_laws(
	registry: Any,
	tier: Tier,
	*,
	packs_by_law: Mapping[str, str] | None = None,
	replay_prefix: Sequence[str] | None = None,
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
	``packs_by_law`` supplies the registering pack for each law's replay command.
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
		except Exception as exc:
			results.append(_error_result(law_id, f"missing law {law_id!r}: {exc}"))
			continue

		if spec.world is None:
			results.append(_error_result(law_id, f"missing world for law {law_id!r}"))
			continue
		try:
			world_factory = registry.world(spec.world)
		except Exception as exc:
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
				pack=None if packs_by_law is None else packs_by_law.get(law_id),
				replay_prefix=replay_prefix,
				seed=seed,
				budget_s=remaining_budget,
				fixtures=fixtures,
				context_cls=context_cls,
				ledger_cls=ledger_cls,
			)
		except Exception as exc:
			result = _error_result(law_id, f"runner error for law {law_id!r}: {exc}")
		results.append(result)

	return tuple(results)
