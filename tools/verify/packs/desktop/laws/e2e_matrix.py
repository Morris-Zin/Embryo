"""Every web-passing E2E matrix scenario also passes in the native desktop app."""

from __future__ import annotations

import json

from hypothesis import strategies as st

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind, Tier
from verify.kernel.registry import Registry
from verify.packs.desktop.parity_matrix import (
	ARCHETYPE_SET,
	E2E_COVERAGE_CLASSES,
	MatrixEvidence,
	MatrixInputError,
	evaluate_matrix_evidence,
)


def _canonical_json(value: object) -> str:
	return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=True)


def _evidence_from_world(world: object) -> MatrixEvidence:
	try:
		return world.e2e_matrix_evidence()
	except Exception as exc:
		return MatrixEvidence(
			None,
			None,
			runner_errors=(f"matrix evidence unavailable: {' '.join(str(exc).splitlines())}",),
		)


def e2e_matrix(ctx: LawContext) -> None:
	ctx.draw(st.just("desktop-e2e-matrix-v1"))
	evidence = _evidence_from_world(ctx.world)
	evaluation = None
	runner_errors = list(evidence.runner_errors)
	try:
		evaluation = evaluate_matrix_evidence(evidence)
		runner_errors = list(evaluation.runner_errors)
	except MatrixInputError as exc:
		runner_errors.append(str(exc))

	present = frozenset() if evaluation is None else evaluation.archetypes
	for archetype in sorted(present):
		ctx.cover(f"e2e:{archetype}")
	missing = sorted(ARCHETYPE_SET - present)
	red_cells = [] if evaluation is None else list(evaluation.red_cells)
	summary = {
		"missing_archetypes": missing,
		"red_cells": red_cells,
		"report_path": evidence.report_path,
		"rows": 0 if evaluation is None else evaluation.rows,
		"runner_errors": runner_errors,
	}
	encoded = _canonical_json(summary)
	# Record the complete failure surface in the replayable counterexample before
	# asserting; the kernel serializes drawn values, not exception messages.
	ctx.draw(st.just(encoded))
	ctx.check(not missing and not red_cells and not runner_errors, encoded)


def register(registry: Registry) -> None:
	registry.law(
		"desktop.e2e_matrix",
		LawKind.DIFFERENTIAL,
		world="desktop.live",
		tiers={Tier.PR, Tier.NIGHTLY},
		required_classes=E2E_COVERAGE_CLASSES,
		needs_bench=True,
		live=True,
		description="every web-passing scenario in the differential E2E matrix passes on native, with every view archetype present",
	)(e2e_matrix)
