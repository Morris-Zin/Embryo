"""Adversarial self-verification pack for the verification kernel."""

from __future__ import annotations

from verify.packs.kernelself import laws as _laws
from verify.packs.kernelself.canaries import canaries
from verify.packs.kernelself.worlds import HONEST, KernelWorld

LAW_IDS = _laws.LAW_IDS

DEFECTIVE_WORLDS = (
	"runner-observed-violation-forgotten",
	"runner-crash-credited",
	"runner-predicate-truthiness",
	"worker-status-ignored",
	"datetime-fold-lost",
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
	_laws.register(registry)


__all__ = ["DEFECTIVE_WORLDS", "LAW_IDS", "canaries", "register"]
