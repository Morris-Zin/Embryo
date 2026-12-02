"""Core, domain-free types for the verification kernel (ADR 0011).

This module is the shared contract every other kernel module builds on. It must
stay dependency-free (stdlib only) and must never import Frappe, ERPNext,
Khitmee or autoloop. Changing a public name here is a breaking change for every
shard; extend, do not rename.
"""

from __future__ import annotations

from collections.abc import Callable, Mapping
from dataclasses import dataclass, field
from enum import Enum, IntEnum
from typing import Any, Protocol, runtime_checkable

KERNEL_SCHEMA_VERSION = 1
BASE_NAMESPACE = "base"
CANDIDATE_NAMESPACE_PREFIX = "candidate:"


class Tier(str, Enum):
	EDIT = "edit"
	PR = "pr"
	NIGHTLY = "nightly"


class LawKind(str, Enum):
	INVARIANT = "invariant"
	INVERSE = "inverse"
	DIFFERENTIAL = "differential"
	METAMORPHIC = "metamorphic"
	ADDITIVITY = "additivity"
	ROUNDING = "rounding"


class Level(str, Enum):
	"""Assurance levels (ADR 0011 section 8). Ordered strongest first by RANK."""

	PROVEN_MODEL = "proven_model"
	MODEL_CONFORMANCE = "model_conformance"
	MODEL_CHECKED = "model_checked"
	TESTED = "tested"
	OBSERVED = "observed"
	ASSUMED = "assumed"
	UNVERIFIED = "unverified"

	@property
	def rank(self) -> int:
		"""Lower is stronger. Used to detect level drops in weakening reports."""
		return _LEVEL_RANK[self]


_LEVEL_RANK = {level: index for index, level in enumerate(Level)}


class Outcome(str, Enum):
	"""Terminal result of one law in one run (ADR 0011 section 4)."""

	PASS = "pass"
	FAIL = "fail"
	INCONCLUSIVE = "inconclusive"
	ERROR = "error"
	SKIPPED = "skipped"
	MISSING = "missing"
	DUPLICATE = "duplicate"
	VACUOUS = "vacuous"
	WORKER_DEATH = "worker_death"

	@property
	def is_failure(self) -> bool:
		return self not in (Outcome.PASS, Outcome.INCONCLUSIVE)


class Verdict(str, Enum):
	PASS = "pass"
	FAIL = "fail"
	INCONCLUSIVE = "inconclusive"


class ExitCode(IntEnum):
	PASS = 0
	FAIL = 1
	INCONCLUSIVE = 2
	KERNEL = 3


class KernelError(RuntimeError):
	"""A defect in the kernel or its inputs. Always fails closed (exit 3)."""


class Rejected(Exception):
	"""Raised by LawContext.reject(): the example's preconditions did not hold."""


@runtime_checkable
class World(Protocol):
	"""A domain pack's system under test. The kernel never inspects its internals."""

	def reset(self) -> None: ...

	def snapshot(self) -> Any: ...


WorldFactory = Callable[[], World]


@dataclass(frozen=True)
class LawSpec:
	"""A registered law. `id` is stable across versions; `namespace` separates base and candidate laws."""

	id: str
	kind: LawKind
	func: Callable[..., None]
	tiers: frozenset[Tier] = frozenset({Tier.EDIT, Tier.PR, Tier.NIGHTLY})
	required_classes: frozenset[str] = frozenset()
	max_level: Level = Level.TESTED
	world: str | None = None
	needs_bench: bool = False
	live: bool = False
	version: int = 1
	namespace: str = BASE_NAMESPACE
	description: str = ""

	@property
	def qualified_id(self) -> str:
		return self.id if self.namespace == BASE_NAMESPACE else f"{self.namespace}/{self.id}"


@dataclass(frozen=True)
class LawResult:
	law_id: str
	outcome: Outcome
	examples: int = 0
	covered_classes: frozenset[str] = frozenset()
	missing_classes: frozenset[str] = frozenset()
	level: Level = Level.UNVERIFIED
	fresh: bool = True
	duration_s: float = 0.0
	counterexample: str | None = None
	replay: str | None = None
	evidence_sha256: str | None = None
	detail: str = ""


@dataclass(frozen=True)
class Binding:
	"""What a verdict is evidence about (ADR 0011 section 13). Unknown fields stay None."""

	repository: str | None = None
	run_id: str | None = None
	pr: int | None = None
	integration_tree: str | None = None
	tooling_digest: str | None = None
	judge_manifest_digest: str | None = None
	contract_revision: int | None = None
	contract_digest: str | None = None
	obligation: str | None = None
	review_identity: str | None = None
	parent_pins: tuple[str, ...] = ()


@dataclass(frozen=True)
class RunVerdict:
	verdict: Verdict
	exit: ExitCode
	tier: Tier
	required_ids: tuple[str, ...]
	results: tuple[LawResult, ...]
	binding: Binding = field(default_factory=Binding)
	candidate_results: tuple[LawResult, ...] = ()
	weakened: tuple[Mapping[str, Any], ...] = ()
	kernel_errors: tuple[str, ...] = ()
