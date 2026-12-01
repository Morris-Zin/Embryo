"""Adversarial self-verification pack for the verification kernel."""

from __future__ import annotations

from verify.packs.kernelself.laws import LAW_IDS, register_laws
from verify.packs.kernelself.worlds import HONEST, KernelWorld

DEFECTIVE_WORLDS = (
	"aggregate-missing-pass",
	"aggregate-inconclusive-pass",
	"aggregate-kernel-error-ignored",
	"aggregate-candidate-failure-ignored",
	"verdict-roundtrip-drop",
	"evidence-digest-duration",
	"fixture-case-id-impure",
	"fixture-save-overwrites",
	"weakening-lost-kill-clean",
	"manifest-content-insensitive",
	"manifest-mode-insensitive",
	"manifest-rule-edit-open",
	"reuse-unsafe",
	"production-bound-unconditional",
)


def register(registry) -> None:
	"""Register the honest kernel world, defective canary worlds and kernelself laws."""
	registry.register_world("kernelself", lambda: KernelWorld(HONEST))
	for variant in DEFECTIVE_WORLDS:
		registry.register_world(f"kernelself.{variant}", lambda variant=variant: KernelWorld(variant))
	register_laws(registry)


def canaries() -> list[dict]:
	"""Return stable defective-kernel canaries in the plain-dict pack format."""
	entries = (
		(
			"ks-aggregate-missing-pass",
			"kernel.aggregate_fail_closed",
			"kernelself.aggregate-missing-pass",
			"aggregate treats a missing required result as a pass",
		),
		(
			"ks-aggregate-inconclusive-pass",
			"kernel.aggregate_inconclusive_never_pass",
			"kernelself.aggregate-inconclusive-pass",
			"aggregate converts inconclusive into pass",
		),
		(
			"ks-aggregate-kernel-error-ignored",
			"kernel.aggregate_kernel_errors_win",
			"kernelself.aggregate-kernel-error-ignored",
			"aggregate ignores kernel errors",
		),
		(
			"ks-aggregate-candidate-failure-ignored",
			"kernel.aggregate_candidate_fail_closed",
			"kernelself.aggregate-candidate-failure-ignored",
			"aggregate ignores failing candidate results",
		),
		(
			"ks-verdict-roundtrip-drop",
			"kernel.verdict_json_round_trip",
			"kernelself.verdict-roundtrip-drop",
			"verdict JSON loading drops binding and candidate evidence",
		),
		(
			"ks-evidence-digest-duration",
			"kernel.evidence_digest_scope",
			"kernelself.evidence-digest-duration",
			"evidence digest includes measured duration",
		),
		(
			"ks-fixture-case-id-impure",
			"kernel.fixture_case_id_pure",
			"kernelself.fixture-case-id-impure",
			"fixture case IDs depend on call count rather than only law id and drawn values",
		),
		(
			"ks-fixture-save-overwrites",
			"kernel.fixture_save_append_only",
			"kernelself.fixture-save-overwrites",
			"fixture saving overwrites an existing fixture with different content",
		),
		(
			"ks-weakening-lost-kill-clean",
			"kernel.weakening_lost_kill_detected",
			"kernelself.weakening-lost-kill-clean",
			"weakening comparison hides lost kills",
		),
		(
			"ks-manifest-content-insensitive",
			"kernel.manifest_digest_sensitive",
			"kernelself.manifest-content-insensitive",
			"manifest digest ignores file content",
		),
		(
			"ks-manifest-mode-insensitive",
			"kernel.manifest_digest_sensitive",
			"kernelself.manifest-mode-insensitive",
			"manifest digest ignores file mode",
		),
		(
			"ks-manifest-rule-edit-open",
			"kernel.manifest_requires_rule_edit",
			"kernelself.manifest-rule-edit-open",
			"rule-edit classification ignores modified, removed and mode-changed judge files",
		),
		(
			"ks-reuse-unsafe",
			"kernel.reuse_fail_closed",
			"kernelself.reuse-unsafe",
			"reuse consults the store for ineligible laws and reuses non-pass results",
		),
		(
			"ks-production-bound-unconditional",
			"kernel.production_bound_requires_conditions",
			"kernelself.production-bound-unconditional",
			"production bound omits the zero-discrepancy and sampling-condition requirements",
		),
	)
	return [
		{"case_id": case_id, "law_ids": (law_id,), "world": world, "description": description}
		for case_id, law_id, world, description in entries
	]


__all__ = ["DEFECTIVE_WORLDS", "LAW_IDS", "canaries", "register"]
