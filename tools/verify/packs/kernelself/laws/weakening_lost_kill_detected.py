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

def weakening_lost_kill_detected(ctx) -> None:
	reverse = ctx.draw(st.booleans())
	cell = ("case", "law")
	base_matrix = {cell: "killed"}
	scenarios = (
		("missing", {}),
		("survived", {cell: "survived"}),
		("non_terminal", {cell: "error"}),
	)
	if reverse:
		scenarios = tuple(reversed(scenarios))
	obligations = {"law": frozenset({"coverage"})}
	levels = {"law": Level.TESTED}
	for label, candidate_matrix in scenarios:
		report = ctx.world.weakening_compare(base_matrix, candidate_matrix, obligations, obligations, levels, levels)
		ctx.cover(label)
		ctx.check(not _report_is_clean(report), f"a base-killed cell that is {label} must weaken the report")

def register(registry: Any) -> None:
	registry.law(
		'kernel.weakening_lost_kill_detected',
		LawKind.INVARIANT,
		world="kernelself",
		required_classes={'missing', 'non_terminal', 'survived'},
		description='Lost canary kills always make a weakening report dirty.',
	)(weakening_lost_kill_detected)
