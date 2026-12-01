"""Kernelself law module."""

from __future__ import annotations

import importlib
import tempfile
from dataclasses import replace
from hashlib import sha256
from typing import Any

from hypothesis import strategies as st

from verify.kernel.model import (
	Binding,
	ExitCode,
	KernelError,
	LawKind,
	LawResult,
	LawSpec,
	Level,
	Outcome,
	RunVerdict,
	Tier,
	Verdict,
)
from verify.packs.kernelself.helpers import (
	_CountingStore,
	_fresh_runner,
	_pass_result,
	_report_is_clean,
	_reuse_key,
)

def aggregate_candidate_fail_closed(ctx) -> None:
	include_passing_candidate = ctx.draw(st.booleans())
	required = ("kernelself.alpha",)
	baseline = ctx.world.aggregate(required, (_pass_result("kernelself.alpha"),), tier=Tier.EDIT)
	ctx.check_equal(baseline.verdict, Verdict.PASS, "the controlled base result must pass")
	candidate_results = [LawResult(law_id="candidate:new", outcome=Outcome.FAIL)]
	if include_passing_candidate:
		candidate_results.append(LawResult(law_id="candidate:extra", outcome=Outcome.PASS))
	verdict = ctx.world.aggregate(
		required,
		(_pass_result("kernelself.alpha"),),
		tier=Tier.EDIT,
		candidate_results=tuple(candidate_results),
	)
	ctx.cover("candidate_failure")
	ctx.check_equal(verdict.verdict, Verdict.FAIL, "a failing candidate result can only add failure")
	ctx.check_equal(verdict.exit, ExitCode.FAIL, "a failing candidate result must use the fail exit")

def register(registry: Any) -> None:
	registry.law(
		'kernel.aggregate_candidate_fail_closed',
		LawKind.INVARIANT,
		world="kernelself",
		required_classes={'candidate_failure'},
		description='Candidate results can only add failures.',
	)(aggregate_candidate_fail_closed)
