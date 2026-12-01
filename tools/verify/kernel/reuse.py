"""Result reuse rules for deterministic, offline verification laws (ADR 0011 §5).

Reuse is fail-closed: only a cached PASS can satisfy a law, and live,
bench-dependent or nightly work never consults the store. Execution traces order
work but never qualify a result for reuse.
"""

from __future__ import annotations

import hashlib
import json
from collections.abc import Callable, Iterable, Mapping
from dataclasses import dataclass, replace
from typing import Protocol

from verify.kernel.model import LawResult, LawSpec, Outcome, Tier


def reuse_eligible(spec: LawSpec, tier: Tier) -> bool:
	"""Return whether this law and tier may use a stored result."""

	tier = Tier(tier)
	return not spec.live and not spec.needs_bench and tier is not Tier.NIGHTLY


@dataclass(frozen=True)
class ReuseKey:
	"""Closed input identity for a reusable verification result."""

	code_tree: str
	tooling_digest: str
	judge_manifest_digest: str
	argv: tuple[str, ...]
	interpreter: str
	deps_lock_digest: str
	env: tuple[tuple[str, str], ...]
	platform: str
	schema_version: int
	extra_inputs: tuple[tuple[str, str], ...]

	@property
	def digest(self) -> str:
		"""Digest every key field using canonical JSON."""

		payload = {
			"code_tree": self.code_tree,
			"tooling_digest": self.tooling_digest,
			"judge_manifest_digest": self.judge_manifest_digest,
			"argv": list(self.argv),
			"interpreter": self.interpreter,
			"deps_lock_digest": self.deps_lock_digest,
			"env": sorted(self.env),
			"platform": self.platform,
			"schema_version": self.schema_version,
			"extra_inputs": sorted(self.extra_inputs),
		}
		return hashlib.sha256(_canonical_json_bytes(payload)).hexdigest()


class ResultStore(Protocol):
	"""Minimal result store boundary used by the kernel."""

	def get(self, key_digest: str) -> LawResult | None: ...

	def put(self, key_digest: str, result: LawResult) -> None: ...


class MemoryStore:
	"""In-memory ResultStore for tests."""

	def __init__(self) -> None:
		self.results: dict[str, LawResult] = {}

	def get(self, key_digest: str) -> LawResult | None:
		return self.results.get(key_digest)

	def put(self, key_digest: str, result: LawResult) -> None:
		self.results[key_digest] = result


def law_key_digest(spec: LawSpec, tier: Tier, key: ReuseKey) -> str:
	"""Bind the closed input key to one law's identity, version, namespace and tier.

	Without this, two laws sharing the same closed inputs would share a store
	entry, and one law could be handed another law's PASS.
	"""

	payload = {
		"input_key": key.digest,
		"law_id": spec.id,
		"law_version": spec.version,
		"namespace": spec.namespace,
		"tier": Tier(tier).value,
	}
	return hashlib.sha256(_canonical_json_bytes(payload)).hexdigest()


def reuse_or_run(
	spec: LawSpec,
	tier: Tier,
	key: ReuseKey,
	store: ResultStore,
	run: Callable[[], LawResult],
) -> LawResult:
	"""Return a reusable PASS when available, otherwise execute fresh.

	The store is not consulted at all for live checks, bench-dependent checks or
	the nightly tier. Only non-vacuous passes for this law with full required
	coverage may be stored or reused.
	"""

	if not reuse_eligible(spec, tier):
		return run()

	key_digest = law_key_digest(spec, tier, key)
	cached = store.get(key_digest)
	# The law-id match is also inside _reusable_pass; it is spelled out here so
	# the reuse guard stays visible (and checked by the verify-reuse-cached-law-matches rule).
	if cached is not None and cached.law_id in (spec.id, spec.qualified_id) and _reusable_pass(spec, cached):
		return replace(cached, fresh=False)

	result = run()
	if _reusable_pass(spec, result):
		store.put(key_digest, result)
	return result


def _reusable_pass(spec: LawSpec, result: LawResult) -> bool:
	return (
		result.outcome is Outcome.PASS
		and result.law_id in (spec.id, spec.qualified_id)
		and result.examples > 0
		and not result.missing_classes
		and spec.required_classes <= result.covered_classes
	)


def order_by_trace(
	law_ids: Iterable[str],
	changed_paths: Iterable[str],
	traces: Mapping[str, frozenset[str]],
) -> tuple[str, ...]:
	"""Order every input law id with trace-affected ids first.

	Relative order inside the affected and unaffected partitions follows the
	caller's input order, making the result deterministic without dropping or
	reordering law ids as a selection shortcut.
	"""

	changed = frozenset(changed_paths)
	affected: list[str] = []
	unaffected: list[str] = []
	for law_id in law_ids:
		traced = traces.get(law_id, frozenset())
		if changed.intersection(traced):
			affected.append(law_id)
		else:
			unaffected.append(law_id)
	return tuple(affected + unaffected)


def _canonical_json_bytes(value: object) -> bytes:
	return json.dumps(value, sort_keys=True, separators=(",", ":")).encode("utf-8")
