"""Generated assurance-case report (ADR 0011 sections 8 and 14).

The report is derived only from the registry, a run verdict and explicit
evidence inputs. It never upgrades a test run beyond ``TESTED`` and it never
publishes a production probabilistic bound unless ADR 0011 section 14's
conditions are all stated.
"""

from __future__ import annotations

import json
from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from typing import Any

from verify.kernel.model import (
	ExitCode,
	KernelError,
	LawResult,
	LawSpec,
	Level,
	Outcome,
	RunVerdict,
	Tier,
)


@dataclass(frozen=True)
class Claim:
	id: str
	statement: str
	level: Level
	scope: str
	predicates: tuple[str, ...]
	integration_tree: str | None
	evidence: Mapping[str, Any]


@dataclass(frozen=True)
class ProductionObservation:
	claim_id: str
	dates: tuple[str, ...]
	reconciled: int
	discrepancies: int
	failure_event: str | None
	population: str | None
	independence: str | None


@dataclass(frozen=True)
class Report:
	claims: tuple[Claim, ...]
	assumptions: tuple[str, ...]
	production: tuple[ProductionObservation, ...] = ()
	integration_tree: str | None = None

	def to_json(self) -> str:
		"""Serialize deterministically for machine consumers and digests."""
		payload = {
			"integration_tree": self.integration_tree,
			"assumptions": list(self.assumptions),
			"claims": [_claim_json(claim) for claim in self.claims],
			"production": [_production_json(obs) for obs in self.production],
		}
		return json.dumps(_jsonable(payload), sort_keys=True, indent=2)

	def to_markdown(self) -> str:
		"""Render claims grouped by assurance level, strongest first."""
		lines = ["# Assurance report", ""]
		if self.integration_tree:
			lines.extend([f"Integration tree: `{self.integration_tree}`", ""])

		for level in Level:
			claims = [claim for claim in self.claims if claim.level is level]
			include_production = level is Level.OBSERVED and bool(self.production)
			if not claims and level not in (Level.ASSUMED, Level.UNVERIFIED) and not include_production:
				continue

			lines.extend([f"## {_LEVEL_TITLES[level]}", ""])
			if level is Level.ASSUMED:
				for assumption in self.assumptions:
					lines.append(f"- {assumption}")
				if self.assumptions and claims:
					lines.append("")
			if level is Level.OBSERVED:
				for obs in self.production:
					lines.extend(_production_markdown(obs))
				if self.production and claims:
					lines.append("")
			for claim in claims:
				lines.extend(_claim_markdown(claim))
		return "\n".join(lines).rstrip() + "\n"


def production_bound(obs: ProductionObservation) -> str | None:
	"""Return the ADR section 14 rule-of-three bound when publication is justified."""
	if obs.reconciled < 0 or obs.discrepancies < 0:
		raise KernelError("production observation counts cannot be negative")
	if obs.discrepancies != 0 or obs.reconciled == 0:
		return None
	if not _non_empty(obs.failure_event) or not _non_empty(obs.population) or not _non_empty(obs.independence):
		return None
	return f"< 3/{obs.reconciled} at 95%"


def build_report(
	verdict: RunVerdict,
	registry,
	*,
	assumptions: Sequence[str],
	production=(),
	models=(),
) -> Report:
	"""Build an assurance report from a verdict and a registry.

	``registry`` is structural: it only needs the S1 methods ``laws(tier)`` and
	``get(id)``. Model evidence is intentionally separate from law claims so a
	proof about a model is never represented as a proof about production code.
	"""
	law_ids = [spec.id for spec in registry.laws(verdict.tier)]
	specs = tuple(registry.get(law_id) for law_id in law_ids)
	results = _results_by_id(verdict)
	claims = [_claim_for_law(spec, results, verdict) for spec in specs]
	for model in models:
		claims.extend(_model_claims(model, verdict.binding.integration_tree))

	production_observations = tuple(_coerce_production(obs) for obs in production)
	ordered_claims = tuple(sorted(claims, key=lambda claim: (claim.level.rank, claim.id)))
	return Report(
		claims=ordered_claims,
		assumptions=tuple(assumptions),
		production=production_observations,
		integration_tree=verdict.binding.integration_tree,
	)


_LEVEL_TITLES = {
	Level.PROVEN_MODEL: "Proven (model)",
	Level.MODEL_CONFORMANCE: "Model conformance (sampled)",
	Level.MODEL_CHECKED: "Model-checked (bounded)",
	Level.TESTED: "Tested",
	Level.OBSERVED: "Observed in production",
	Level.ASSUMED: "Assumed",
	Level.UNVERIFIED: "Unverified",
}


def _non_empty(value: str | None) -> bool:
	return value is not None and bool(value.strip())


def _results_by_id(verdict: RunVerdict) -> dict[str, LawResult]:
	results: dict[str, LawResult] = {}
	for result in (*verdict.results, *verdict.candidate_results):
		if result.law_id in results:
			raise KernelError(f"duplicate result for law {result.law_id!r}")
		results[result.law_id] = result
	return results


def _claim_for_law(spec: LawSpec, results: Mapping[str, LawResult], verdict: RunVerdict) -> Claim:
	result = results.get(spec.qualified_id)
	covered = result.covered_classes if result is not None else frozenset()
	missing = spec.required_classes - covered
	if result is not None:
		missing |= result.missing_classes
	passed = (
		result is not None
		and result.outcome is Outcome.PASS
		and result.examples > 0
		and not missing
		and spec.qualified_id in verdict.required_ids
		and (result.fresh or not (spec.live or spec.needs_bench or verdict.tier is Tier.NIGHTLY))
		and verdict.exit is not ExitCode.KERNEL
		and not verdict.kernel_errors
	)
	level = _law_level(spec, result) if passed else Level.UNVERIFIED
	evidence: dict[str, Any] = {
		"law_id": spec.id,
		"kind": spec.kind.value,
		"tier": verdict.tier.value,
		"version": spec.version,
		"max_level": spec.max_level.value,
		"outcome": result.outcome.value if result is not None else "missing",
		"examples": result.examples if result is not None else 0,
		"covered_classes": sorted(covered),
		"missing_classes": sorted(missing),
		"fresh": result.fresh if result is not None else False,
	}
	if spec.world is not None:
		evidence["world"] = spec.world
	if result is not None:
		if result.evidence_sha256 is not None:
			evidence["evidence_sha256"] = result.evidence_sha256
		if result.counterexample is not None:
			evidence["counterexample"] = result.counterexample
		if result.replay is not None:
			evidence["replay"] = result.replay
		if result.detail:
			evidence["detail"] = result.detail

	return Claim(
		id=spec.qualified_id,
		statement=spec.description or f"{spec.qualified_id} holds on the checked cases.",
		level=level,
		scope=_law_scope(spec, verdict),
		predicates=tuple(sorted(spec.required_classes)),
		integration_tree=verdict.binding.integration_tree,
		evidence=evidence,
	)


def _law_level(spec: LawSpec, result: LawResult) -> Level:
	ceiling = _cap_at_tested(spec.max_level)
	if result.level.rank < ceiling.rank:
		return ceiling
	return _cap_at_tested(result.level)


def _cap_at_tested(level: Level) -> Level:
	return level if level.rank >= Level.TESTED.rank else Level.TESTED


def _law_scope(spec: LawSpec, verdict: RunVerdict) -> str:
	parts = [f"kind={spec.kind.value}", f"tier={verdict.tier.value}", f"version={spec.version}"]
	if spec.world is not None:
		parts.append(f"world={spec.world}")
	return "; ".join(parts)


def _model_claims(model, integration_tree: str | None) -> tuple[Claim, ...]:
	proof = _field(model, "proof")
	conformance = _field(model, "conformance", _field(model, "model_conformance"))
	if proof is not None or conformance is not None:
		claims = []
		if proof is not None:
			claims.append(_model_component_claim(model, proof, "proof", Level.PROVEN_MODEL, integration_tree))
		if conformance is not None:
			claims.append(
				_model_component_claim(model, conformance, "conformance", Level.MODEL_CONFORMANCE, integration_tree)
			)
		return tuple(claims)

	level_value = _field(model, "level")
	if level_value is None:
		level_value = _field(model, "kind", _field(model, "type"))
	level = _coerce_level(level_value)
	return (
		Claim(
			id=str(_required_field(model, "id")),
			statement=str(_field(model, "statement", f"Model evidence for {_required_field(model, 'id')}.")),
			level=level,
			scope=str(_field(model, "scope", "model")),
			predicates=_strings(_field(model, "predicates", ())),
			integration_tree=integration_tree,
			evidence=_evidence_mapping(_field(model, "evidence", {})),
		),
	)


def _model_component_claim(model, component, component_kind: str, level: Level, integration_tree: str | None) -> Claim:
	base_id = str(_required_field(model, "id"))
	component_id = _field(component, "id", f"{base_id}.{component_kind}")
	default_statement = (
		f"Model {base_id} is machine-checked."
		if level is Level.PROVEN_MODEL
		else f"Model {base_id} conforms to the code on sampled traces."
	)
	evidence = _evidence_mapping(_field(model, "evidence", {}))
	evidence["model_id"] = base_id
	evidence.update(_evidence_mapping(_field(component, "evidence", {})))
	return Claim(
		id=str(component_id),
		statement=str(_field(component, "statement", _field(model, "statement", default_statement))),
		level=level,
		scope=str(_field(component, "scope", _field(model, "scope", "model"))),
		predicates=_strings(_field(component, "predicates", _field(model, "predicates", ()))),
		integration_tree=integration_tree,
		evidence=evidence,
	)


def _field(obj, name: str, default=None):
	if isinstance(obj, Mapping):
		return obj.get(name, default)
	return getattr(obj, name, default)


def _required_field(obj, name: str):
	value = _field(obj, name)
	if value is None:
		raise KernelError(f"model evidence is missing {name!r}")
	return value


def _coerce_level(value) -> Level:
	if isinstance(value, Level):
		return value
	if value is None:
		raise KernelError("model evidence requires a level")
	try:
		return Level(str(value))
	except ValueError as exc:
		raise KernelError(f"unknown model evidence level {value!r}") from exc


def _strings(values) -> tuple[str, ...]:
	return tuple(str(value) for value in values)


def _evidence_mapping(value) -> dict[str, Any]:
	if value is None:
		return {}
	if not isinstance(value, Mapping):
		return {"value": value}
	return dict(value)


def _coerce_production(obs) -> ProductionObservation:
	if isinstance(obs, ProductionObservation):
		result = obs
	elif isinstance(obs, Mapping):
		result = ProductionObservation(
			claim_id=str(obs["claim_id"]),
			dates=tuple(str(date) for date in obs.get("dates", ())),
			reconciled=int(obs.get("reconciled", 0)),
			discrepancies=int(obs.get("discrepancies", 0)),
			failure_event=obs.get("failure_event"),
			population=obs.get("population"),
			independence=obs.get("independence"),
		)
	else:
		raise KernelError("production observations must be ProductionObservation instances or mappings")
	if result.reconciled < 0 or result.discrepancies < 0:
		raise KernelError("production observation counts cannot be negative")
	return result


def _claim_json(claim: Claim) -> dict[str, Any]:
	return {
		"id": claim.id,
		"statement": claim.statement,
		"level": claim.level.value,
		"scope": claim.scope,
		"predicates": list(claim.predicates),
		"integration_tree": claim.integration_tree,
		"evidence": claim.evidence,
	}


def _production_json(obs: ProductionObservation) -> dict[str, Any]:
	return {
		"claim_id": obs.claim_id,
		"dates": list(obs.dates),
		"reconciled": obs.reconciled,
		"discrepancies": obs.discrepancies,
		"failure_event": obs.failure_event,
		"population": obs.population,
		"independence": obs.independence,
		"bound": production_bound(obs),
	}


def _jsonable(value):
	if isinstance(value, Mapping):
		return {str(key): _jsonable(value[key]) for key in sorted(value, key=str)}
	if isinstance(value, (tuple, list)):
		return [_jsonable(item) for item in value]
	if isinstance(value, (frozenset, set)):
		return sorted((_jsonable(item) for item in value), key=json.dumps)
	if isinstance(value, Level):
		return value.value
	return value


def _claim_markdown(claim: Claim) -> list[str]:
	lines = [f"### `{claim.id}`", "", claim.statement, "", f"- Scope: {claim.scope}"]
	if claim.integration_tree is not None:
		lines.append(f"- Integration tree: `{claim.integration_tree}`")
	if claim.predicates:
		lines.append("- Predicates:")
		lines.extend(f"  - {predicate}" for predicate in claim.predicates)
	else:
		lines.append("- Predicates: none")
	evidence = json.dumps(_jsonable(claim.evidence), sort_keys=True, separators=(",", ":"))
	lines.extend([f"- Evidence: `{evidence}`", ""])
	return lines


def _production_markdown(obs: ProductionObservation) -> list[str]:
	dates = ", ".join(obs.dates) if obs.dates else "none"
	lines = [
		f"### Production observation for `{obs.claim_id}`",
		"",
		f"- Dates: {dates}",
		f"- Reconciled: {obs.reconciled}",
		f"- Discrepancies: {obs.discrepancies}",
	]
	bound = production_bound(obs)
	if bound is not None:
		lines.append(f"- Bound: {bound}")
	lines.append("")
	return lines
