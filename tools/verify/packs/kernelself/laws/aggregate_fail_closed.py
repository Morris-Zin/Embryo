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

def aggregate_fail_closed(ctx) -> None:
	reverse = ctx.draw(st.booleans())
	required = ("kernelself.alpha", "kernelself.beta")
	scenarios = (
		("missing", (_pass_result("kernelself.alpha"),)),
		(
			"duplicate",
			(
				_pass_result("kernelself.alpha"),
				_pass_result("kernelself.beta"),
				_pass_result("kernelself.beta"),
			),
		),
		(
			"failing",
			(
				_pass_result("kernelself.alpha"),
				LawResult(law_id="kernelself.beta", outcome=Outcome.FAIL),
			),
		),
		(
			"vacuous",
			(
				_pass_result("kernelself.alpha"),
				LawResult(law_id="kernelself.beta", outcome=Outcome.VACUOUS),
			),
		),
	)
	for label, results in scenarios:
		if reverse:
			results = tuple(reversed(results))
		verdict = ctx.world.aggregate(required, results, tier=Tier.EDIT)
		ctx.cover(label)
		ctx.check_equal(verdict.verdict, Verdict.FAIL, f"{label} required result must fail the run")
		ctx.check_equal(verdict.exit, ExitCode.FAIL, f"{label} required result must use the fail exit")

def register(registry: Any) -> None:
	registry.law(
		'kernel.aggregate_fail_closed',
		LawKind.INVARIANT,
		world="kernelself",
		required_classes={'duplicate', 'failing', 'missing', 'vacuous'},
		description='Required results that are missing, duplicated, failing or vacuous never pass.',
	)(aggregate_fail_closed)
