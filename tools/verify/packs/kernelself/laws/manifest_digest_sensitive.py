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

def manifest_digest_sensitive(ctx) -> None:
	noise = ctx.draw(st.integers(min_value=0, max_value=20))
	path = "tools/verify/kernel/example.py"
	base_hash = sha256(f"content-{noise}".encode()).hexdigest()
	changed_hash = sha256(f"changed-{noise}".encode()).hexdigest()
	base_entries = {path: ("100644", base_hash)}
	content_changed = {path: ("100644", changed_hash)}
	mode_changed = {path: ("100755", base_hash)}
	base_digest = ctx.world.manifest_digest_for_entries(base_entries)
	ctx.cover("content")
	ctx.check(
		ctx.world.manifest_digest_for_entries(content_changed) != base_digest,
		"manifest digest must change when file content changes",
	)
	ctx.cover("mode")
	ctx.check(
		ctx.world.manifest_digest_for_entries(mode_changed) != base_digest,
		"manifest digest must change when file mode changes",
	)

def register(registry: Any) -> None:
	registry.law(
		'kernel.manifest_digest_sensitive',
		LawKind.INVARIANT,
		world="kernelself",
		required_classes={'content', 'mode'},
		description='Manifest digests change on content and mode changes.',
	)(manifest_digest_sensitive)
