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

def verdict_json_round_trip(ctx) -> None:
	include_candidate = ctx.draw(st.booleans())
	examples = ctx.draw(st.integers(min_value=1, max_value=5))
	result = LawResult(
		law_id="kernelself.roundtrip",
		outcome=Outcome.PASS,
		examples=examples,
		covered_classes=frozenset({"roundtrip"}),
		level=Level.TESTED,
		duration_s=0.25,
		counterexample=None,
		replay=None,
		detail='{"law_id":"kernelself.roundtrip","drawn":[false,1]}',
	)
	candidate_results = ()
	if include_candidate:
		candidate_results = (LawResult(law_id="candidate:roundtrip", outcome=Outcome.PASS, examples=1),)
	run_verdict = RunVerdict(
		verdict=Verdict.PASS,
		exit=ExitCode.PASS,
		tier=Tier.EDIT,
		required_ids=("kernelself.roundtrip",),
		results=(result,),
		binding=Binding(repository="repo", run_id="run", pr=7, parent_pins=("parent",)),
		candidate_results=candidate_results,
		weakened=({"id": "weakening", "count": 1},),
		kernel_errors=(),
	)
	text = ctx.world.verdict_to_json(run_verdict)
	round_tripped = ctx.world.verdict_from_json(text)
	ctx.cover("roundtrip")
	ctx.check_equal(round_tripped, run_verdict, "verdict JSON must round-trip exactly")
	ctx.check_equal(ctx.world.verdict_to_json(round_tripped), text, "verdict JSON must be deterministic")

def register(registry: Any) -> None:
	registry.law(
		'kernel.verdict_json_round_trip',
		LawKind.INVERSE,
		world="kernelself",
		required_classes={'roundtrip'},
		description='Verdict JSON round-trips deterministically.',
	)(verdict_json_round_trip)
