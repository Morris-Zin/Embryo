"""Pinned canary corpus and kill matrix (ADR 0011 sections 9-10).

Canaries are deliberate defects that the law set must catch. This module is
domain-free: packs describe their defective worlds, while the kernel runs those
worlds against the registered laws and records one terminal cell per
``(case_id, law_id)`` pair.
"""

from __future__ import annotations

import importlib
import json
from collections.abc import Iterable, Iterator, Mapping
from contextlib import contextmanager
from dataclasses import dataclass
from typing import Any

from hypothesis import Phase, settings

from verify.kernel.model import KernelError, Outcome, Tier
from verify.kernel.runner import run_law

_CANARY_KEYS = frozenset({"case_id", "law_ids", "world", "description"})
_CANARY_PROFILE = "verify.kernel.canaries.no-shrink"


@contextmanager
def _without_shrinking() -> Iterator[None]:
	"""Use generation-only Hypothesis settings while preserving the caller's profile.

	Canary cells consume only the terminal outcome, so paying the shrinker for a
	counterexample that is immediately discarded makes the edit-tier budget much
	harder to keep without changing the kill decision.
	"""
	previous_name = settings.get_current_profile_name()
	settings.register_profile(
		_CANARY_PROFILE,
		parent=settings.get_profile(previous_name),
		phases=[Phase.generate],
	)
	settings.load_profile(_CANARY_PROFILE)
	try:
		yield
	finally:
		settings.load_profile(previous_name)


def _canonical_json(value: Any) -> str:
	return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=True)


def reject_duplicate_matrix_keys(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
	"""Decode a kill-matrix JSON object without silently overwriting keys."""
	result = {}
	for key, value in pairs:
		if key in result:
			raise KernelError(f"duplicate kill matrix JSON key {key!r}")
		result[key] = value
	return result


def _non_empty_string(value: Any, field: str) -> str:
	if not isinstance(value, str) or not value:
		raise KernelError(f"canary {field} must be a non-empty string")
	return value


def _law_ids(value: Any) -> tuple[str, ...]:
	if isinstance(value, str) or not isinstance(value, (tuple, list)) or not value:
		raise KernelError("canary law_ids must be a non-empty tuple or list of strings")
	if not all(isinstance(law_id, str) and law_id for law_id in value):
		raise KernelError("canary law_ids must be non-empty strings")
	law_ids = tuple(value)
	if len(set(law_ids)) != len(law_ids):
		raise KernelError("canary law_ids must not contain duplicates")
	return law_ids


@dataclass(frozen=True)
class Canary:
	"""One pinned defective implementation and the laws expected to catch it."""

	case_id: str
	law_ids: tuple[str, ...]
	world: str
	description: str

	def __post_init__(self) -> None:
		_non_empty_string(self.case_id, "case_id")
		_non_empty_string(self.world, "world")
		if not isinstance(self.description, str):
			raise KernelError("canary description must be a string")
		object.__setattr__(self, "law_ids", _law_ids(self.law_ids))


class CanaryCorpus:
	"""A sorted, duplicate-free collection of pinned canaries."""

	def __init__(self, canaries: Iterable[Canary] = ()) -> None:
		self._canaries: dict[str, Canary] = {}
		for canary in canaries:
			self.add(canary)

	def add(self, canary: Canary) -> None:
		"""Add a canary, failing closed on duplicate case IDs or bad shape."""
		if not isinstance(canary, Canary):
			raise KernelError("corpus entries must be Canary objects")
		if canary.case_id in self._canaries:
			raise KernelError(f"duplicate canary case_id: {canary.case_id}")
		self._canaries[canary.case_id] = canary

	def canaries(self) -> tuple[Canary, ...]:
		"""Return the corpus sorted by stable case ID."""
		return tuple(self._canaries[case_id] for case_id in sorted(self._canaries))


class KillMatrix(dict):
	"""A mapping of ``(case_id, law_id)`` to terminal kill-cell state."""

	def __init__(self, cells: Mapping[tuple[str, str], str] | Iterable[tuple[tuple[str, str], str]] = ()) -> None:
		super().__init__()
		items = cells.items() if isinstance(cells, Mapping) else cells
		try:
			iterator = iter(items)
		except TypeError as exc:
			raise KernelError("kill-matrix cells must be a mapping or iterable of items") from exc
		for item in iterator:
			try:
				key, state = item
			except (TypeError, ValueError) as exc:
				raise KernelError("kill-matrix entries must be ((case_id, law_id), state) pairs") from exc
			self._validate(key, state)
			if key in self:
				raise KernelError(f"duplicate kill-matrix cell: {key!r}")
			super().__setitem__(key, state)

	@staticmethod
	def _validate(key: Any, state: Any) -> None:
		if (
			not isinstance(key, tuple)
			or len(key) != 2
			or not all(isinstance(part, str) and part for part in key)
		):
			raise KernelError("kill-matrix keys must be non-empty (case_id, law_id) string tuples")
		if not isinstance(state, str) or not state:
			raise KernelError(f"kill-matrix cell {key!r} must have a non-empty string state")

	def __setitem__(self, key: tuple[str, str], state: str) -> None:
		self._validate(key, state)
		super().__setitem__(key, state)

	def survivors(self) -> tuple[str, ...]:
		"""Return sorted case IDs with no killed cell in any of their law cells."""
		states_by_case: dict[str, list[str]] = {}
		for (case_id, _law_id), state in self.items():
			states_by_case.setdefault(case_id, []).append(state)
		return tuple(
			sorted(case_id for case_id, states in states_by_case.items() if "killed" not in states)
		)

	def to_json(self) -> str:
		"""Serialize deterministically as canonical JSON."""
		return _canonical_json(
			{
				"cells": [
					{"case_id": case_id, "law_id": law_id, "state": self[(case_id, law_id)]}
					for case_id, law_id in sorted(self)
				]
			}
		)

	@classmethod
	def from_json(cls, text: str) -> KillMatrix:
		"""Load the representation written by :meth:`to_json`, failing closed."""
		try:
			payload = json.loads(text, object_pairs_hook=reject_duplicate_matrix_keys)
		except (TypeError, json.JSONDecodeError) as exc:
			raise KernelError(f"kill-matrix JSON is invalid: {exc}") from exc
		if not isinstance(payload, dict) or set(payload) != {"cells"}:
			raise KernelError('kill-matrix JSON must be an object with exactly the "cells" key')
		cells = payload["cells"]
		if not isinstance(cells, list):
			raise KernelError("kill-matrix cells must be a list")
		matrix = cls()
		for entry in cells:
			if not isinstance(entry, dict) or set(entry) != {"case_id", "law_id", "state"}:
				raise KernelError("kill-matrix entries must have exactly case_id, law_id and state")
			key = (entry["case_id"], entry["law_id"])
			cls._validate(key, entry["state"])
			if key in matrix:
				raise KernelError(f"duplicate kill-matrix cell: {key!r}")
			matrix[key] = entry["state"]
		return matrix


def _cell_state(outcome: Outcome) -> str:
	"""A kill requires a law failure against the defective world."""
	if outcome is Outcome.FAIL:
		return "killed"
	if outcome is Outcome.PASS:
		return "survived"
	return outcome.value


def run_canaries(corpus: CanaryCorpus, registry: Any, *, tier: Tier = Tier.EDIT, seed: int = 0) -> KillMatrix:
	"""Run every canary law against its defective world and build the kill matrix.

	Missing laws, missing worlds and runner errors are recorded as ``error``
	cells. ``assert_all_killed`` enforces the required kill for each canary.
	"""
	if not isinstance(corpus, CanaryCorpus):
		raise KernelError("run_canaries requires a CanaryCorpus")
	try:
		tier = Tier(tier)
	except ValueError as exc:
		raise KernelError(f"unknown verification tier: {tier!r}") from exc

	matrix = KillMatrix()
	with _without_shrinking():
		for canary in corpus.canaries():
			try:
				world_factory = registry.world(canary.world)
				if not callable(world_factory):
					raise KernelError(f"world factory is not callable: {canary.world}")
			except Exception:
				world_factory = None

			for law_id in canary.law_ids:
				key = (canary.case_id, law_id)
				if world_factory is None:
					matrix[key] = Outcome.ERROR.value
					continue
				try:
					spec = registry.get(law_id)
				except Exception:
					matrix[key] = Outcome.ERROR.value
					continue
				try:
					result = run_law(spec, world_factory, tier=tier, seed=seed)
				except Exception:
					matrix[key] = Outcome.ERROR.value
					continue
				matrix[key] = _cell_state(result.outcome)
	return matrix


def assert_all_killed(matrix: Mapping[tuple[str, str], str]) -> None:
	"""Fail closed when any canary case has no killed cell."""
	kill_matrix = matrix if isinstance(matrix, KillMatrix) else KillMatrix(matrix)
	survivors = kill_matrix.survivors()
	if survivors:
		raise KernelError(f"pinned canaries survived: {', '.join(survivors)}")


def _canary_from_mapping(entry: Any, source: str) -> Canary:
	if not isinstance(entry, dict) or set(entry) != _CANARY_KEYS:
		raise KernelError(f"canary entry from {source} must have exactly {sorted(_CANARY_KEYS)}")
	try:
		return Canary(
			case_id=entry["case_id"],
			law_ids=entry["law_ids"],
			world=entry["world"],
			description=entry["description"],
		)
	except TypeError as exc:
		raise KernelError(f"invalid canary entry from {source}: {exc}") from exc


def corpus_from_pack(module_name: str) -> CanaryCorpus:
	"""Import ``<module_name>.canaries`` and validate its canary dictionaries."""
	if not isinstance(module_name, str) or not module_name:
		raise KernelError("pack module name must be a non-empty string")
	canary_module_name = f"{module_name}.canaries"
	try:
		module = importlib.import_module(canary_module_name)
	except Exception as exc:
		if isinstance(exc, KernelError):
			raise
		raise KernelError(f"cannot import canary module: {canary_module_name}") from exc

	entries = getattr(module, "canaries", None)
	if not callable(entries):
		raise KernelError(f"canary module has no canaries() function: {canary_module_name}")
	try:
		raw_entries = entries()
	except Exception as exc:
		if isinstance(exc, KernelError):
			raise
		raise KernelError(f"canaries() failed for {canary_module_name}: {exc}") from exc
	if isinstance(raw_entries, (str, bytes)) or not isinstance(raw_entries, Iterable):
		raise KernelError(f"canaries() for {canary_module_name} must return an iterable of dicts")

	corpus = CanaryCorpus()
	for entry in raw_entries:
		corpus.add(_canary_from_mapping(entry, canary_module_name))
	return corpus
