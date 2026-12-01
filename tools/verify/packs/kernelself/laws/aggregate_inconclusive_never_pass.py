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

def aggregate_inconclusive_never_pass(ctx) -> None:
	reverse = ctx.draw(st.booleans())
	required = ("kernelself.alpha", "kernelself.beta")
	results = (
		_pass_result("kernelself.alpha"),
		LawResult(law_id="kernelself.beta", outcome=Outcome.INCONCLUSIVE),
	)
	if reverse:
		results = tuple(reversed(results))
	verdict = ctx.world.aggregate(required, results, tier=Tier.EDIT)
	ctx.cover("inconclusive")
	ctx.check_equal(verdict.verdict, Verdict.INCONCLUSIVE, "inconclusive must not become pass")
	ctx.check_equal(verdict.exit, ExitCode.INCONCLUSIVE, "inconclusive must use exit 2")

def register(registry: Any) -> None:
	registry.law(
		'kernel.aggregate_inconclusive_never_pass',
		LawKind.INVARIANT,
		world="kernelself",
		required_classes={'inconclusive'},
		description='Inconclusive required results never become a pass.',
	)(aggregate_inconclusive_never_pass)
