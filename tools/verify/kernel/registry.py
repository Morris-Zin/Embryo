"""Law and world registry for the verification kernel (ADR 0011)."""

from __future__ import annotations

import importlib
from dataclasses import replace
from pathlib import Path
from types import ModuleType

from verify.kernel.model import (
	BASE_NAMESPACE,
	CANDIDATE_NAMESPACE_PREFIX,
	KernelError,
	LawSpec,
	Level,
	Tier,
	WorldFactory,
)


class Registry:
	"""A namespace-isolated collection of laws and world factories."""

	def __init__(self, namespace: str = BASE_NAMESPACE):
		self.namespace = namespace
		self._laws: dict[str, LawSpec] = {}
		self._worlds: dict[str, WorldFactory] = {}

	def register(self, spec: LawSpec) -> LawSpec:
		"""Register a law, forcing it into this registry's namespace."""
		if spec.id in self._laws:
			raise KernelError(f"duplicate law id: {spec.id}")
		registered = replace(spec, namespace=self.namespace)
		self._laws[spec.id] = registered
		return registered

	def law(
		self,
		id,
		kind,
		*,
		tiers=None,
		required_classes=(),
		max_level=Level.TESTED,
		world=None,
		needs_bench=False,
		live=False,
		version=1,
		description="",
	):
		"""Register the decorated function as a law and return it unchanged."""

		def decorator(func):
			self.register(
				LawSpec(
					id=id,
					kind=kind,
					func=func,
					tiers=frozenset(tiers) if tiers is not None else frozenset({Tier.EDIT, Tier.PR, Tier.NIGHTLY}),
					required_classes=frozenset(required_classes),
					max_level=max_level,
					world=world,
					needs_bench=needs_bench,
					live=live,
					version=version,
					description=description,
				)
			)
			return func

		return decorator

	def get(self, id) -> LawSpec:
		"""Return a registered law by id."""
		try:
			return self._laws[id]
		except KeyError as exc:
			raise KernelError(f"missing law id: {id}") from exc

	def laws(self, tier: Tier | None = None) -> tuple[LawSpec, ...]:
		"""Return registered laws sorted by id, optionally restricted to a tier."""
		specs = self._laws.values()
		if tier is not None:
			specs = tuple(spec for spec in specs if tier in spec.tiers)
		return tuple(sorted(specs, key=lambda spec: spec.id))

	def freeze(self, tier) -> tuple[str, ...]:
		"""Return the sorted required law ids enabled for a tier."""
		return tuple(sorted(spec.id for spec in self._laws.values() if tier in spec.tiers))

	def register_world(self, name, factory: WorldFactory) -> None:
		"""Register a world factory by name."""
		if name in self._worlds:
			raise KernelError(f"duplicate world name: {name}")
		self._worlds[name] = factory

	def world(self, name) -> WorldFactory:
		"""Return a registered world factory by name."""
		try:
			return self._worlds[name]
		except KeyError as exc:
			raise KernelError(f"missing world: {name}") from exc

	def load_pack(self, module_name: str, *, expected_origin: Path | None = None) -> None:
		"""Import a domain pack and invoke its register(registry) hook."""
		try:
			module = importlib.import_module(module_name)
		except ImportError as exc:
			raise KernelError(f"cannot import pack: {module_name}") from exc
		if expected_origin is not None:
			origin = getattr(module.__spec__, "origin", None)
			if origin is None or Path(origin).resolve() != expected_origin:
				raise KernelError(f"pack {module_name!r} did not load from its declared source {expected_origin}")
		self._register_pack(module, module_name)

	def _register_pack(self, module: ModuleType, module_name: str) -> None:
		register = getattr(module, "register", None)
		if not callable(register):
			raise KernelError(f"pack has no register(registry): {module_name}")
		register(self)


def candidate_registry(label: str) -> Registry:
	"""Create a registry in the candidate namespace for a label."""
	return Registry(CANDIDATE_NAMESPACE_PREFIX + label)


def check_no_collisions(base: Registry, candidate: Registry) -> None:
	"""Fail closed when candidate law ids collide with base law ids."""
	collisions = sorted(set(base._laws) & set(candidate._laws))
	if collisions:
		raise KernelError(f"candidate law ids collide with base: {', '.join(collisions)}")
