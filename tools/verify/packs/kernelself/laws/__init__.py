"""Kernelself laws, one module per law.

Each module in this package defines ``register(registry)``. Modules are discovered
in sorted order, so adding a law is a new file under ``laws/``, which the judge
inventory treats as additive (no ``allow-rule-edit`` label needed).
"""

from __future__ import annotations

import importlib
import pkgutil
from typing import Any

from verify.kernel.model import KernelError

LAW_IDS = (
	"kernel.runner_evidence_classification",
	"kernel.worker_completion",
	"kernel.codec_datetime_fold",
	"kernel.aggregate_fail_closed",
	"kernel.aggregate_inconclusive_never_pass",
	"kernel.aggregate_kernel_errors_win",
	"kernel.aggregate_candidate_fail_closed",
	"kernel.verdict_json_round_trip",
	"kernel.evidence_digest_scope",
	"kernel.fixture_case_id_pure",
	"kernel.fixture_save_append_only",
	"kernel.weakening_lost_kill_detected",
	"kernel.manifest_digest_sensitive",
	"kernel.manifest_requires_rule_edit",
	"kernel.reuse_fail_closed",
	"kernel.production_bound_requires_conditions",
)


def register(registry: Any) -> None:
	names = sorted(info.name for info in pkgutil.iter_modules(__path__) if not info.name.startswith("_"))
	if not names:
		raise KernelError(f"no law modules found in {__name__}")
	for name in names:
		module = importlib.import_module(f"{__name__}.{name}")
		register_law = getattr(module, "register", None)
		if not callable(register_law):
			raise KernelError(f"law module {module.__name__} has no register(registry)")
		register_law(registry)
