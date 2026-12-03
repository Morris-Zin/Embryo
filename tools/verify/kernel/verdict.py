"""Verdict aggregation and output formatting for the verification kernel."""

from __future__ import annotations

import hashlib
import json
import math
from collections import Counter
from collections.abc import Mapping
from dataclasses import replace
from enum import Enum
from typing import Any

from verify.kernel.model import (
	Binding,
	ExitCode,
	KernelError,
	LawResult,
	Level,
	Outcome,
	RunVerdict,
	Tier,
	Verdict,
)

_DEFAULT_BINDING = Binding()


def aggregate(
	required_ids,
	results,
	*,
	tier,
	binding=_DEFAULT_BINDING,
	candidate_results=(),
	weakened=(),
	kernel_errors=(),
) -> RunVerdict:
	"""Aggregate terminal law results into the ADR section 4 run verdict."""
	if not isinstance(tier, Tier):
		raise KernelError("tier must be a Tier")
	if not isinstance(binding, Binding):
		raise KernelError("binding must be a Binding")

	required = _required_tuple(required_ids)
	base_results = _result_tuple(results, "results")
	candidates = tuple(sorted(
		(_check_pass_coverage(result) for result in _result_tuple(candidate_results, "candidate_results")),
		key=_result_sort_key,
	))
	errors = tuple(str(error) for error in kernel_errors)
	weakened_entries = tuple(weakened)

	required_set = set(required)
	by_law: dict[str, list[LawResult]] = {law_id: [] for law_id in required}
	non_required: list[LawResult] = []
	for result in base_results:
		if result.law_id in required_set:
			by_law[result.law_id].append(result)
		else:
			non_required.append(result)

	terminal_results: list[LawResult] = []
	for law_id in required:
		matches = by_law[law_id]
		if not matches:
			terminal_results.append(LawResult(law_id=law_id, outcome=Outcome.MISSING))
		elif len(matches) > 1:
			terminal_results.append(LawResult(law_id=law_id, outcome=Outcome.DUPLICATE))
		else:
			terminal_results.append(_check_pass_coverage(matches[0]))

	counted = tuple(terminal_results) + candidates
	if errors:
		verdict = Verdict.FAIL
		exit_code = ExitCode.KERNEL
	elif any(result.outcome.is_failure for result in counted):
		verdict = Verdict.FAIL
		exit_code = ExitCode.FAIL
	elif any(result.outcome is Outcome.INCONCLUSIVE for result in counted):
		verdict = Verdict.INCONCLUSIVE
		exit_code = ExitCode.INCONCLUSIVE
	else:
		verdict = Verdict.PASS
		exit_code = ExitCode.PASS

	return RunVerdict(
		verdict=verdict,
		exit=exit_code,
		tier=tier,
		required_ids=required,
		results=tuple(terminal_results) + tuple(sorted(non_required, key=_result_sort_key)),
		binding=binding,
		candidate_results=candidates,
		weakened=weakened_entries,
		kernel_errors=errors,
	)


def _check_pass_coverage(result: LawResult) -> LawResult:
	if result.outcome is not Outcome.PASS:
		return result
	if result.examples <= 0:
		return replace(
			result,
			outcome=Outcome.VACUOUS,
			examples=0,
			level=Level.UNVERIFIED,
			evidence_sha256=None,
			detail="pass reported with no completed examples",
		)
	if result.missing_classes:
		return replace(
			result,
			outcome=Outcome.ERROR,
			level=Level.UNVERIFIED,
			evidence_sha256=None,
			detail="pass reported with missing required coverage",
		)
	return result


def to_json(verdict: RunVerdict) -> str:
	"""Serialize a run verdict using the deterministic ADR section 12 schema."""
	try:
		payload = {
			"verdict": verdict.verdict.value,
			"exit": int(verdict.exit),
			"tier": verdict.tier.value,
			"binding": _binding_to_json(verdict.binding),
			"required_ids": list(verdict.required_ids),
			"results": [_result_to_json(result) for result in verdict.results],
			"candidate_results": [_result_to_json(result) for result in verdict.candidate_results],
			"weakened": [_json_ready(dict(entry)) for entry in verdict.weakened],
			"kernel_errors": list(verdict.kernel_errors),
		}
		return json.dumps(payload, sort_keys=True, indent=2, allow_nan=False)
	except (AttributeError, TypeError, ValueError) as exc:
		raise KernelError("verdict is not serializable as JSON") from exc


def from_json(text) -> RunVerdict:
	"""Deserialize a complete verdict and check it against its terminal evidence."""
	try:
		data = json.loads(text, object_pairs_hook=_unique_json_fields)
	except (TypeError, json.JSONDecodeError) as exc:
		raise KernelError("invalid verdict JSON") from exc
	if not isinstance(data, dict):
		raise KernelError("verdict JSON must be an object")

	try:
		verdict_value = Verdict(_required_key(data, "verdict"))
		raw_exit = _required_key(data, "exit")
		if type(raw_exit) is not int:
			raise ValueError("exit must be an integer")
		exit_value = ExitCode(raw_exit)
		tier_value = Tier(_required_key(data, "tier"))
	except (KeyError, TypeError, ValueError) as exc:
		raise KernelError("invalid verdict enum value") from exc

	decoded = RunVerdict(
		verdict=verdict_value,
		exit=exit_value,
		tier=tier_value,
		required_ids=_str_tuple(_required_key(data, "required_ids"), "required_ids"),
		results=tuple(
			_result_from_json(item) for item in _list_value(_required_key(data, "results"), "results")
		),
		binding=_binding_from_json(_required_key(data, "binding")),
		candidate_results=tuple(
			_result_from_json(item)
			for item in _list_value(_required_key(data, "candidate_results"), "candidate_results")
		),
		weakened=tuple(
			_mapping_value(item, "weakened entry")
			for item in _list_value(_required_key(data, "weakened"), "weakened")
		),
		kernel_errors=_str_tuple(_required_key(data, "kernel_errors"), "kernel_errors"),
	)
	required = set(decoded.required_ids)
	counts = Counter(row.law_id for row in decoded.results if row.law_id in required)
	if len(required) != len(decoded.required_ids) or counts != dict.fromkeys(required, 1):
		raise KernelError("verdict requires exactly one result for each required law")
	if any(_check_pass_coverage(row) is not row for row in _counted_results(decoded)):
		raise KernelError("verdict contains pass results without completed coverage")
	recomputed = aggregate(
		decoded.required_ids,
		decoded.results,
		tier=decoded.tier,
		candidate_results=decoded.candidate_results,
		kernel_errors=decoded.kernel_errors,
	)
	if (decoded.verdict, decoded.exit) != (recomputed.verdict, recomputed.exit):
		raise KernelError("verdict and exit disagree with terminal results")
	if decoded.verdict is Verdict.PASS:
		candidate_ids = {row.law_id for row in decoded.candidate_results}
		if len(candidate_ids) != len(decoded.candidate_results):
			raise KernelError("passing verdict contains duplicate candidate results")
		if not required and decoded.results:
			raise KernelError("passing verdict includes base results but no required laws")
	return decoded


def _unique_json_fields(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
	obj: dict[str, Any] = {}
	for key, value in pairs:
		if key in obj:
			raise KernelError(f"duplicate verdict JSON field {key!r}")
		obj[key] = value
	return obj


def one_line(verdict: RunVerdict, duration_s) -> str:
	"""Render the compact one-line output described by ADR section 12."""
	duration = f"{float(duration_s):.1f}s"
	if verdict.verdict is Verdict.PASS:
		required_results = _required_results(verdict)
		reused = sum(1 for result in required_results if not result.fresh)
		ran = sum(1 for result in required_results if result.fresh)
		return f"verify: {len(verdict.required_ids)} laws pass (reused {reused}, ran {ran}) {duration}"

	if verdict.exit is ExitCode.KERNEL:
		return f"verify: FAIL kernel errors ({len(verdict.kernel_errors)}) {duration}"

	if verdict.verdict is Verdict.INCONCLUSIVE:
		notable = tuple(
			result for result in _counted_results(verdict) if result.outcome is Outcome.INCONCLUSIVE
		)
	else:
		notable = tuple(result for result in _counted_results(verdict) if result.outcome.is_failure)
	ids = ", ".join(result.law_id for result in notable)
	return (
		f"verify: {verdict.verdict.value.upper()} {len(notable)}/{len(verdict.required_ids)} "
		f"laws ({ids}) {duration}"
	)


def failure_text(verdict: RunVerdict, max_lines=10) -> str:
	"""Render law ids, truncated counterexamples and replay commands for failures."""
	limit = max(0, int(max_lines))
	blocks = []
	for result in _counted_results(verdict):
		if not result.outcome.is_failure:
			continue
		lines = [f"{result.law_id} ({result.outcome.value})"]
		if result.counterexample:
			counterexample_lines = result.counterexample.splitlines()
			lines.extend(counterexample_lines[:limit])
			if len(counterexample_lines) > limit:
				lines.append("...")
		else:
			lines.append("(no counterexample)")
			if result.detail:
				lines.extend(result.detail.splitlines()[:limit])
		if result.replay:
			lines.append(f"replay: {result.replay}")
		blocks.append("\n".join(lines))
	if blocks:
		return "\n\n".join(blocks)
	if verdict.kernel_errors:
		return "kernel errors:\n" + "\n".join(verdict.kernel_errors)
	return ""


def evidence_digest(result: LawResult) -> str:
	"""Digest the deterministic evidence content of a law result."""
	payload = {
		"law_id": result.law_id,
		"outcome": result.outcome.value,
		"examples": result.examples,
		"covered_classes": sorted(result.covered_classes),
		"missing_classes": sorted(result.missing_classes),
		"level": result.level.value,
		"fresh": result.fresh,
		"counterexample": result.counterexample,
		"replay": result.replay,
		"detail": result.detail,
	}
	canonical = json.dumps(payload, sort_keys=True, separators=(",", ":"), allow_nan=False)
	return hashlib.sha256(canonical.encode("utf-8")).hexdigest()


def _required_tuple(required_ids) -> tuple[str, ...]:
	try:
		ids = tuple(sorted(set(required_ids)))
	except TypeError as exc:
		raise KernelError("required_ids must be an iterable of strings") from exc
	if not all(isinstance(law_id, str) for law_id in ids):
		raise KernelError("required_ids must be an iterable of strings")
	return ids


def _result_tuple(results, name: str) -> tuple[LawResult, ...]:
	try:
		items = tuple(results)
	except TypeError as exc:
		raise KernelError(f"{name} must be iterable") from exc
	if not all(isinstance(item, LawResult) for item in items):
		raise KernelError(f"{name} must contain LawResult values")
	return items


def _result_sort_key(result: LawResult) -> tuple:
	return (
		result.law_id,
		result.outcome.value,
		result.level.value,
		result.examples,
		tuple(sorted(result.covered_classes)),
		tuple(sorted(result.missing_classes)),
		result.fresh,
		result.counterexample or "",
		result.replay or "",
		result.evidence_sha256 or "",
		result.detail,
	)


def _required_results(verdict: RunVerdict) -> tuple[LawResult, ...]:
	required = set(verdict.required_ids)
	return tuple(result for result in verdict.results if result.law_id in required)


def _counted_results(verdict: RunVerdict) -> tuple[LawResult, ...]:
	return _required_results(verdict) + verdict.candidate_results


def _binding_to_json(binding: Binding) -> dict[str, Any]:
	return {
		"repository": binding.repository,
		"run_id": binding.run_id,
		"pr": binding.pr,
		"integration_tree": binding.integration_tree,
		"tooling_digest": binding.tooling_digest,
		"judge_manifest_digest": binding.judge_manifest_digest,
		"contract_revision": binding.contract_revision,
		"contract_digest": binding.contract_digest,
		"obligation": binding.obligation,
		"review_identity": binding.review_identity,
		"parent_pins": list(binding.parent_pins),
	}


def _result_to_json(result: LawResult) -> dict[str, Any]:
	return {
		"id": result.law_id,
		"outcome": result.outcome.value,
		"level": result.level.value,
		"examples": result.examples,
		"covered_classes": sorted(result.covered_classes),
		"missing_classes": sorted(result.missing_classes),
		"evidence_sha256": result.evidence_sha256,
		"fresh": result.fresh,
		"counterexample": result.counterexample,
		"replay": result.replay,
		"detail": result.detail,
		"duration_s": result.duration_s,
	}


def _json_ready(value):
	if isinstance(value, Enum):
		return value.value
	if isinstance(value, Mapping):
		return {str(key): _json_ready(item) for key, item in value.items()}
	if isinstance(value, (list, tuple)):
		return [_json_ready(item) for item in value]
	if isinstance(value, (frozenset, set)):
		return sorted(_json_ready(item) for item in value)
	return value


def _required_key(data: Mapping[str, Any], key: str):
	if key not in data:
		raise KernelError(f"verdict JSON missing {key}")
	return data[key]


def _list_value(value, name: str) -> list:
	if not isinstance(value, list):
		raise KernelError(f"{name} must be a list")
	return value


def _mapping_value(value, name: str) -> Mapping:
	if not isinstance(value, Mapping):
		raise KernelError(f"{name} must be an object")
	return value


def _str_tuple(value, name: str) -> tuple[str, ...]:
	items = _list_value(value, name)
	if not all(isinstance(item, str) for item in items):
		raise KernelError(f"{name} must contain strings")
	return tuple(items)


def _optional_str(value, name: str) -> str | None:
	if value is not None and not isinstance(value, str):
		raise KernelError(f"{name} must be a string or null")
	return value


def _optional_int(value, name: str) -> int | None:
	if value is None:
		return None
	if not isinstance(value, int) or isinstance(value, bool):
		raise KernelError(f"{name} must be an integer or null")
	return value


def _binding_from_json(value) -> Binding:
	data = _mapping_value(value, "binding")
	repository = _optional_str(data.get("repository"), "binding.repository")
	run_id = _optional_str(data.get("run_id"), "binding.run_id")
	pr = _optional_int(data.get("pr"), "binding.pr")
	integration_tree = _optional_str(data.get("integration_tree"), "binding.integration_tree")
	tooling_digest = _optional_str(data.get("tooling_digest"), "binding.tooling_digest")
	judge_manifest_digest = _optional_str(
		data.get("judge_manifest_digest"), "binding.judge_manifest_digest"
	)
	contract_revision = _optional_int(data.get("contract_revision"), "binding.contract_revision")
	contract_digest = _optional_str(data.get("contract_digest"), "binding.contract_digest")
	obligation = _optional_str(data.get("obligation"), "binding.obligation")
	review_identity = _optional_str(data.get("review_identity"), "binding.review_identity")
	parent_pins = tuple(_str_tuple(data.get("parent_pins", []), "binding.parent_pins"))
	return Binding(
		repository=repository,
		run_id=run_id,
		pr=pr,
		integration_tree=integration_tree,
		tooling_digest=tooling_digest,
		judge_manifest_digest=judge_manifest_digest,
		contract_revision=contract_revision,
		contract_digest=contract_digest,
		obligation=obligation,
		review_identity=review_identity,
		parent_pins=parent_pins,
	)


def _result_from_json(value) -> LawResult:
	data = _mapping_value(value, "result")
	try:
		law_id = _required_key(data, "id")
		outcome = Outcome(_required_key(data, "outcome"))
		level = Level(_required_key(data, "level"))
		examples = _required_key(data, "examples")
		covered_classes = frozenset(_str_tuple(_required_key(data, "covered_classes"), "covered_classes"))
		missing_classes = frozenset(_str_tuple(_required_key(data, "missing_classes"), "missing_classes"))
		evidence_sha256 = _optional_str(_required_key(data, "evidence_sha256"), "evidence_sha256")
		fresh = _required_key(data, "fresh")
		counterexample = _optional_str(_required_key(data, "counterexample"), "counterexample")
		replay = _optional_str(_required_key(data, "replay"), "replay")
		detail = data.get("detail", "")
		duration_s = data.get("duration_s", 0.0)
	except (KeyError, TypeError, ValueError) as exc:
		raise KernelError("invalid law result JSON") from exc
	if not isinstance(detail, str):
		raise KernelError("result detail must be a string")
	if not isinstance(duration_s, (int, float)) or isinstance(duration_s, bool):
		raise KernelError("result duration_s must be a finite non-negative number")
	try:
		duration_s = float(duration_s)
	except OverflowError as exc:
		raise KernelError("result duration_s must be a finite non-negative number") from exc
	if not 0 <= duration_s < math.inf:
		raise KernelError("result duration_s must be a finite non-negative number")
	if not isinstance(law_id, str):
		raise KernelError("result id must be a string")
	if not isinstance(examples, int) or isinstance(examples, bool) or examples < 0:
		raise KernelError("result examples must be a non-negative integer")
	if not isinstance(fresh, bool):
		raise KernelError("result fresh must be a boolean")
	return LawResult(
		law_id=law_id,
		outcome=outcome,
		examples=examples,
		covered_classes=covered_classes,
		missing_classes=missing_classes,
		level=level,
		fresh=fresh,
		counterexample=counterexample,
		replay=replay,
		evidence_sha256=evidence_sha256,
		detail=detail,
		duration_s=duration_s,
	)
