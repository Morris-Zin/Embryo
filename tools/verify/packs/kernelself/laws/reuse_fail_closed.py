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

def reuse_fail_closed(ctx) -> None:
	reverse = ctx.draw(st.booleans())
	module = importlib.import_module("verify.kernel.reuse")

	def law_func(law_ctx):
		return None

	def spec(name: str, *, live: bool = False, needs_bench: bool = False) -> LawSpec:
		return LawSpec(id=name, kind=LawKind.INVARIANT, func=law_func, live=live, needs_bench=needs_bench)

	fresh_examples = 7
	stored_pass = LawResult(law_id="kernelself.reuse", outcome=Outcome.PASS, examples=3, fresh=True)
	stored_fail = LawResult(law_id="kernelself.reuse", outcome=Outcome.FAIL, examples=3, fresh=True)
	scenarios = (
		("live", spec("live", live=True), Tier.EDIT, stored_pass, True),
		("bench", spec("bench", needs_bench=True), Tier.EDIT, stored_pass, True),
		("nightly", spec("offline"), Tier.NIGHTLY, stored_pass, True),
		("non_pass", spec("offline"), Tier.EDIT, stored_fail, False),
		("wrong_law", spec("offline"), Tier.EDIT, stored_pass, False),
	)
	if reverse:
		scenarios = tuple(reversed(scenarios))
	for label, law_spec, tier, stored, store_must_be_untouched in scenarios:
		store = _CountingStore(stored)
		run_calls = []
		fresh_result = LawResult(law_id=law_spec.id, outcome=Outcome.PASS, examples=fresh_examples, fresh=True)
		result = ctx.world.reuse_or_run(law_spec, tier, _reuse_key(module), store, _fresh_runner(run_calls, fresh_result))
		ctx.cover(label)
		if store_must_be_untouched:
			ctx.check_equal(store.gets, 0, f"{label} law must not read the reuse store")
			ctx.check_equal(store.puts, 0, f"{label} law must not write the reuse store")
		ctx.check_equal(len(run_calls), 1, f"{label} law must run fresh")
		ctx.check_equal(result.law_id, law_spec.id, "a cached pass for another law must never satisfy this law")
		ctx.check_equal(result.outcome, Outcome.PASS, "a stored non-pass result must never be reused")
		ctx.check_equal(result.examples, fresh_examples, "a stored non-pass result must never be reused")
		ctx.check(result.fresh, f"{label} law must produce a fresh result")

def register(registry: Any) -> None:
	registry.law(
		'kernel.reuse_fail_closed',
		LawKind.INVARIANT,
		world="kernelself",
		required_classes={'bench', 'live', 'nightly', 'non_pass', 'wrong_law'},
		description='Live, bench and nightly laws never consult the store; non-pass or wrong-law results are never reused.',
	)(reuse_fail_closed)
