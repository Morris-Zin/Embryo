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

def production_bound_requires_conditions(ctx) -> None:
	reconciled = ctx.draw(st.integers(min_value=1, max_value=50))
	module = importlib.import_module("verify.kernel.report")
	for discrepancies in (0, 1):
		for mask in range(8):
			has_event = bool(mask & 1)
			has_population = bool(mask & 2)
			has_independence = bool(mask & 4)
			observation = module.ProductionObservation(
				claim_id="claim",
				dates=("2026-12-01",),
				reconciled=reconciled,
				discrepancies=discrepancies,
				failure_event="event" if has_event else "",
				population="population" if has_population else "",
				independence="independent" if has_independence else "",
			)
			bound = ctx.world.production_bound(observation)
			allowed = discrepancies == 0 and has_event and has_population and has_independence
			if allowed:
				ctx.cover("complete_zero")
			else:
				ctx.cover("incomplete")
			ctx.check(
				(bound is not None) == allowed,
				"production bound may exist only for zero discrepancies with event, population and independence",
			)

def register(registry: Any) -> None:
	registry.law(
		'kernel.production_bound_requires_conditions',
		LawKind.INVARIANT,
		world="kernelself",
		required_classes={'complete_zero', 'incomplete'},
		description='Production bounds require zero discrepancies and all three sampling conditions.',
	)(production_bound_requires_conditions)
