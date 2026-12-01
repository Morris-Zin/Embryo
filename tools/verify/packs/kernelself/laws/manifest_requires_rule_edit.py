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

def manifest_requires_rule_edit(ctx) -> None:
	reverse = ctx.draw(st.booleans())
	scenarios = (
		("modified", {"added": (), "modified": ("tools/verify/kernel/verdict.py",), "removed": (), "mode_changed": ()}),
		("removed", {"added": (), "modified": (), "removed": ("tools/verify/kernel/verdict.py",), "mode_changed": ()}),
		("mode_changed", {"added": (), "modified": (), "removed": (), "mode_changed": ("tools/verify/kernel/verdict.py",)}),
	)
	if reverse:
		scenarios = tuple(reversed(scenarios))
	for label, changes in scenarios:
		paths = ctx.world.requires_rule_edit(changes)
		ctx.cover(label)
		ctx.check(bool(paths), f"{label} judge files must require the rule-edit label")

def register(registry: Any) -> None:
	registry.law(
		'kernel.manifest_requires_rule_edit',
		LawKind.INVARIANT,
		world="kernelself",
		required_classes={'mode_changed', 'modified', 'removed'},
		description='Modified, removed and mode-changed judge files always require the label.',
	)(manifest_requires_rule_edit)
