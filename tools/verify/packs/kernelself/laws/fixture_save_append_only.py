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

def fixture_save_append_only(ctx) -> None:
	parts = ctx.draw(st.lists(st.integers(min_value=0, max_value=20), min_size=1, max_size=3))
	drawn = tuple(parts)
	with tempfile.TemporaryDirectory() as directory:
		first = ctx.world.fixture_save(directory, "kernelself.fixture", 1, drawn, note="original")
		repeated = ctx.world.fixture_save(directory, "kernelself.fixture", 1, drawn, note="original")
		ctx.check_equal(repeated, first, "saving identical fixture content must be a no-op")
		overwrite_returned = False
		try:
			ctx.world.fixture_save(directory, "kernelself.fixture", 1, drawn, note="modified")
		except KernelError:
			pass
		else:
			overwrite_returned = True
		ctx.cover("append_only")
		ctx.check(not overwrite_returned, "changing an existing fixture must raise KernelError")

def register(registry: Any) -> None:
	registry.law(
		'kernel.fixture_save_append_only',
		LawKind.INVARIANT,
		world="kernelself",
		required_classes={'append_only'},
		description='Regression fixture files are append-only.',
	)(fixture_save_append_only)
