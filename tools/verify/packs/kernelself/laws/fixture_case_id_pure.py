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

def fixture_case_id_pure(ctx) -> None:
	parts = ctx.draw(st.lists(st.integers(min_value=-20, max_value=20), min_size=1, max_size=3))
	drawn = tuple(parts)
	case_id = ctx.world.fixture_case_id_for("kernelself.fixture", drawn)
	ctx.cover("repeat")
	ctx.check_equal(ctx.world.fixture_case_id_for("kernelself.fixture", drawn), case_id, "case_id must be pure")
	ctx.cover("input_sensitive")
	ctx.check(
		ctx.world.fixture_case_id_for("kernelself.fixture.other", drawn) != case_id,
		"case_id must depend on the law id",
	)
	ctx.check(
		ctx.world.fixture_case_id_for("kernelself.fixture", (*drawn, 127)) != case_id,
		"case_id must depend on the drawn values",
	)

def register(registry: Any) -> None:
	registry.law(
		'kernel.fixture_case_id_pure',
		LawKind.INVARIANT,
		world="kernelself",
		required_classes={'input_sensitive', 'repeat'},
		description='Fixture case IDs are pure functions of law id and drawn values.',
	)(fixture_case_id_pure)
