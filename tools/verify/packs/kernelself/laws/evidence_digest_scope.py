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

def evidence_digest_scope(ctx) -> None:
	examples = ctx.draw(st.integers(min_value=1, max_value=20))
	base = LawResult(
		law_id="kernelself.digest",
		outcome=Outcome.PASS,
		examples=examples,
		covered_classes=frozenset({"covered"}),
		level=Level.TESTED,
		fresh=True,
		duration_s=0.125,
		counterexample="counterexample",
		replay="replay",
		evidence_sha256=None,
		detail="detail",
	)
	only_ignored_fields_changed = replace(base, duration_s=987.125, evidence_sha256="self-hash")
	semantic_field_changed = replace(base, examples=examples + 1)
	base_digest = ctx.world.evidence_digest(base)
	ctx.cover("ignored_fields")
	ctx.check_equal(
		ctx.world.evidence_digest(only_ignored_fields_changed),
		base_digest,
		"evidence digest must ignore only duration and its own field",
	)
	ctx.cover("sensitive_fields")
	ctx.check(
		ctx.world.evidence_digest(semantic_field_changed) != base_digest,
		"evidence digest must change when a semantic result field changes",
	)

def register(registry: Any) -> None:
	registry.law(
		'kernel.evidence_digest_scope',
		LawKind.INVARIANT,
		world="kernelself",
		required_classes={'ignored_fields', 'sensitive_fields'},
		description='Evidence digests ignore only duration and their own field.',
	)(evidence_digest_scope)
