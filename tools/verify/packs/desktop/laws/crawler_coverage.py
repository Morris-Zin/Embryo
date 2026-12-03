"""Crawler-observed controls and actions are covered by the E2E scenario matrix."""

from __future__ import annotations

import json

from hypothesis import strategies as st

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind, Tier
from verify.kernel.registry import Registry
from verify.packs.desktop.parity_matrix import (
	ARCHETYPES,
	CRAWLER_COVERAGE_CLASSES,
	MatrixEvidence,
	MatrixInputError,
	crawler_entries,
	evaluate_matrix_evidence,
	format_entry,
)


def _canonical_json(value: object) -> str:
	return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=True)


def _matrix_evidence(world: object) -> MatrixEvidence:
	try:
		return world.e2e_matrix_evidence()
	except Exception as exc:
		return MatrixEvidence(
			None,
			None,
			runner_errors=(f"matrix evidence unavailable: {' '.join(str(exc).splitlines())}",),
		)


def crawler_coverage(ctx: LawContext) -> None:
	ctx.draw(st.just("desktop-crawler-coverage-v1"))
	errors = []
	try:
		entries = crawler_entries(ctx.world.crawler_coverage_payload())
	except Exception as exc:
		entries = frozenset()
		errors.append(f"crawler coverage unavailable or malformed: {' '.join(str(exc).splitlines())}")

	evidence = _matrix_evidence(ctx.world)
	matrix_actions = frozenset()
	try:
		evaluation = evaluate_matrix_evidence(evidence)
		matrix_actions = evaluation.control_actions
		errors.extend(evaluation.runner_errors)
	except MatrixInputError as exc:
		errors.extend(evidence.runner_errors)
		errors.append(str(exc))

	uncovered = frozenset(entries - matrix_actions)
	entries_by_archetype = {
		archetype: frozenset(entry for entry in entries if entry[0] == archetype)
		for archetype in ARCHETYPES
	}
	uncovered_by_archetype = {
		archetype: frozenset(entry for entry in uncovered if entry[0] == archetype)
		for archetype in ARCHETYPES
	}
	for archetype in ARCHETYPES:
		if entries_by_archetype[archetype] and not uncovered_by_archetype[archetype]:
			ctx.cover(f"crawler:{archetype}")
	missing_entry_archetypes = sorted(
		archetype for archetype in ARCHETYPES if not entries_by_archetype[archetype]
	)
	summary = {
		"missing_coverage_archetypes": missing_entry_archetypes,
		"report_path": evidence.report_path,
		"runner_errors": errors,
		"uncovered_entries": sorted(format_entry(entry) for entry in uncovered),
	}
	encoded = _canonical_json(summary)
	ctx.draw(st.just(encoded))
	# Missing archetype obligations are left to the kernel's vacuity accounting;
	# malformed evidence and explicit uncovered entries are hard failures.
	ctx.check(not errors and not uncovered, encoded)


def register(registry: Registry) -> None:
	registry.law(
		"desktop.crawler_coverage",
		LawKind.INVARIANT,
		world="desktop.live",
		tiers={Tier.PR, Tier.NIGHTLY},
		required_classes=CRAWLER_COVERAGE_CLASSES,
		needs_bench=True,
		live=True,
		description="every observed crawler (archetype, control/action) entry has at least one matching E2E matrix scenario",
	)(crawler_coverage)
