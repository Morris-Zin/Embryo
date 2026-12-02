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

def aggregate_kernel_errors_win(ctx) -> None:
	noise = ctx.draw(st.integers(min_value=0, max_value=20))
	required = ("kernelself.alpha",)
	verdict = ctx.world.aggregate(
		required,
		(_pass_result("kernelself.alpha"),),
		tier=Tier.EDIT,
		kernel_errors=(f"kernel-error-{noise}",),
	)
	ctx.cover("kernel_error")
	ctx.check_equal(verdict.verdict, Verdict.FAIL, "a kernel error must fail the run")
	ctx.check_equal(verdict.exit, ExitCode.KERNEL, "a kernel error must use exit 3")

def register(registry: Any) -> None:
	registry.law(
		'kernel.aggregate_kernel_errors_win',
		LawKind.INVARIANT,
		world="kernelself",
		required_classes={'kernel_error'},
		description='Kernel errors always win with exit 3.',
	)(aggregate_kernel_errors_win)
