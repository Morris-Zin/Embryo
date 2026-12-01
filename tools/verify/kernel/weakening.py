"""Weakening reports and permanent hash-chained logs (ADR 0011 section 10).

The comparison inputs are produced by running the base and candidate judges
against the same frozen base corpus. This module only compares those frozen
results; it never trusts candidate-only evidence to erase a base obligation.
"""

from __future__ import annotations

import hashlib
import json
from collections.abc import Mapping
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from verify.kernel.model import KernelError, Level

COMPLETED_CELL_STATES = frozenset({"killed", "survived"})

CellKey = tuple[str, str]
CellEntry = tuple[str, str, str]
ObligationEntry = tuple[str, tuple[str, ...]]
LevelEntry = tuple[str, Level, Level]


def _canonical_json(value: Any) -> str:
	return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=True)


def _sha256_text(text: str) -> str:
	return hashlib.sha256(text.encode("utf-8")).hexdigest()


def _validate_matrix(name: str, matrix: Mapping[CellKey, str]) -> None:
	if not isinstance(matrix, Mapping):
		raise KernelError(f"{name} must be a mapping")
	for key, state in matrix.items():
		if (
			not isinstance(key, tuple)
			or len(key) != 2
			or not all(isinstance(part, str) for part in key)
		):
			raise KernelError(f"{name} keys must be (case_id, law_id) string tuples")
		if not isinstance(state, str):
			raise KernelError(f"{name} cell {key!r} must have a string state")


def _validate_obligations(name: str, obligations: Mapping[str, frozenset[str]]) -> None:
	if not isinstance(obligations, Mapping):
		raise KernelError(f"{name} must be a mapping")
	for law_id, classes in obligations.items():
		if not isinstance(law_id, str):
			raise KernelError(f"{name} law ids must be strings")
		if isinstance(classes, str) or not all(isinstance(item, str) for item in classes):
			raise KernelError(f"{name} required classes for {law_id!r} must be strings")


def _validate_levels(name: str, levels: Mapping[str, Level]) -> None:
	if not isinstance(levels, Mapping):
		raise KernelError(f"{name} must be a mapping")
	for law_id, level in levels.items():
		if not isinstance(law_id, str):
			raise KernelError(f"{name} law ids must be strings")
		if not isinstance(level, Level):
			raise KernelError(f"{name} level for {law_id!r} must be a Level")


@dataclass(frozen=True)
class WeakeningReport:
	"""A deterministic, conservative diff of candidate judge weakening."""

	lost_kills: tuple[CellKey, ...]
	missing_cells: tuple[CellKey, ...]
	non_terminal_cells: tuple[CellEntry, ...]
	narrowed_obligations: tuple[ObligationEntry, ...]
	level_drops: tuple[LevelEntry, ...]

	@property
	def is_clean(self) -> bool:
		return not (
			self.lost_kills
			or self.missing_cells
			or self.non_terminal_cells
			or self.narrowed_obligations
			or self.level_drops
		)

	def _object(self) -> dict[str, Any]:
		return {
			"lost_kills": [
				{"case_id": case_id, "law_id": law_id} for case_id, law_id in self.lost_kills
			],
			"missing_cells": [
				{"case_id": case_id, "law_id": law_id} for case_id, law_id in self.missing_cells
			],
			"non_terminal_cells": [
				{"case_id": case_id, "law_id": law_id, "state": state}
				for case_id, law_id, state in self.non_terminal_cells
			],
			"narrowed_obligations": [
				{"law_id": law_id, "removed_classes": list(removed_classes)}
				for law_id, removed_classes in self.narrowed_obligations
			],
			"level_drops": [
				{
					"law_id": law_id,
					"base_level": base_level.value,
					"candidate_level": candidate_level.value,
				}
				for law_id, base_level, candidate_level in self.level_drops
			],
		}

	def to_json(self) -> str:
		"""Serialize the report as canonical JSON (sorted keys, compact separators)."""
		return _canonical_json(self._object())

	def to_markdown(self) -> str:
		"""Render a deterministic human-readable report."""
		status = "clean" if self.is_clean else "weakened"
		lines = ["# Weakening report", "", f"Status: {status}"]
		sections = (
			("Lost kills", [f"- `{case_id}` / `{law_id}`" for case_id, law_id in self.lost_kills]),
			("Missing cells", [f"- `{case_id}` / `{law_id}`" for case_id, law_id in self.missing_cells]),
			(
				"Non-terminal cells",
				[
					f"- `{case_id}` / `{law_id}`: `{state}`"
					for case_id, law_id, state in self.non_terminal_cells
				],
			),
			(
				"Narrowed obligations",
				[
					f"- `{law_id}`: removed " + (", ".join(f"`{item}`" for item in removed) or "all coverage")
					for law_id, removed in self.narrowed_obligations
				],
			),
			(
				"Level drops",
				[
					f"- `{law_id}`: `{base.value}` -> `{candidate.value}`"
					for law_id, base, candidate in self.level_drops
				],
			),
		)
		for heading, entries in sections:
			if entries:
				lines.extend(["", f"## {heading}", *entries])
		return "\n".join(lines) + "\n"


def compare(
	base_matrix: Mapping[CellKey, str],
	cand_matrix: Mapping[CellKey, str],
	base_obligations: Mapping[str, frozenset[str]],
	cand_obligations: Mapping[str, frozenset[str]],
	base_levels: Mapping[str, Level],
	cand_levels: Mapping[str, Level],
) -> WeakeningReport:
	"""Compare base and candidate judges over the same frozen base corpus.

	A missing candidate cell is both missing and, when the base cell was a kill,
	a lost kill. This overlap is deliberate: absence of candidate evidence must
	never make either category clean.
	"""
	_validate_matrix("base_matrix", base_matrix)
	_validate_matrix("cand_matrix", cand_matrix)
	_validate_obligations("base_obligations", base_obligations)
	_validate_obligations("cand_obligations", cand_obligations)
	_validate_levels("base_levels", base_levels)
	_validate_levels("cand_levels", cand_levels)

	base_keys = sorted(base_matrix)
	missing_cells = tuple(key for key in base_keys if key not in cand_matrix)
	lost_kills = tuple(
		key
		for key in base_keys
		if base_matrix[key] == "killed" and cand_matrix.get(key) != "killed"
	)
	non_terminal_cells = {
		(case_id, law_id, state)
		for matrix in (base_matrix, cand_matrix)
		for (case_id, law_id), state in matrix.items()
		if state not in COMPLETED_CELL_STATES
	}

	narrowed = []
	for law_id in sorted(base_obligations):
		base_required = frozenset(base_obligations[law_id])
		if law_id not in cand_obligations:
			narrowed.append((law_id, tuple(sorted(base_required))))
			continue
		removed = base_required - frozenset(cand_obligations[law_id])
		if removed:
			narrowed.append((law_id, tuple(sorted(removed))))

	level_drops = []
	for law_id in sorted(base_levels):
		base_level = base_levels[law_id]
		candidate_level = cand_levels.get(law_id, Level.UNVERIFIED)
		if candidate_level.rank > base_level.rank:
			level_drops.append((law_id, base_level, candidate_level))

	return WeakeningReport(
		lost_kills=lost_kills,
		missing_cells=missing_cells,
		non_terminal_cells=tuple(sorted(non_terminal_cells)),
		narrowed_obligations=tuple(narrowed),
		level_drops=tuple(level_drops),
	)


def _validate_log_line(line: str, line_number: int, expected_prev: str | None) -> str:
	try:
		entry = json.loads(line)
	except json.JSONDecodeError as exc:
		raise KernelError(f"weakening log line {line_number} is not valid JSON") from exc
	if not isinstance(entry, dict):
		raise KernelError(f"weakening log line {line_number} must be a JSON object")
	required = {"actor", "pr", "prev", "reason", "report", "report_digest"}
	if set(entry) != required:
		raise KernelError(f"weakening log line {line_number} has an invalid schema")
	if entry["prev"] != expected_prev:
		raise KernelError(f"weakening log line {line_number} has a broken hash chain")
	if not isinstance(entry["report"], dict):
		raise KernelError(f"weakening log line {line_number} report must be an object")
	if entry["report_digest"] != _sha256_text(_canonical_json(entry["report"])):
		raise KernelError(f"weakening log line {line_number} report digest mismatch")
	return _sha256_text(line)


def verify_log(path: str | Path) -> None:
	"""Validate every JSON line and prev-link in a weakening log."""
	log_path = Path(path)
	try:
		raw = log_path.read_bytes()
	except FileNotFoundError as exc:
		raise KernelError(f"weakening log does not exist: {log_path}") from exc
	except OSError as exc:
		raise KernelError(f"cannot read weakening log {log_path}: {exc}") from exc
	if not raw:
		return
	try:
		text = raw.decode("utf-8")
	except UnicodeDecodeError as exc:
		raise KernelError(f"weakening log {log_path} is not UTF-8") from exc
	if not text.endswith("\n"):
		raise KernelError("weakening log must end every entry with a newline")
	lines = text[:-1].split("\n")
	prev: str | None = None
	for index, line in enumerate(lines, start=1):
		if not line or line.endswith("\r"):
			raise KernelError(f"weakening log line {index} is malformed")
		prev = _validate_log_line(line, index, prev)


def append_log(path: str | Path, report: WeakeningReport, *, reason: str, actor: str, pr: int) -> str:
	"""Append one canonical JSON entry and return the digest of its line.

	The existing chain is verified before appending so a corrupt log cannot be
	extended silently. No timestamp is recorded: entries are deterministic apart
	from the caller-supplied actor, reason and PR number.
	"""
	if not isinstance(report, WeakeningReport):
		raise KernelError("report must be a WeakeningReport")
	if not isinstance(reason, str) or not reason:
		raise KernelError("reason must be a non-empty string")
	if not isinstance(actor, str) or not actor:
		raise KernelError("actor must be a non-empty string")
	if not isinstance(pr, int) or isinstance(pr, bool):
		raise KernelError("pr must be an integer")

	log_path = Path(path)
	prev: str | None = None
	if log_path.exists():
		verify_log(log_path)
		raw = log_path.read_bytes()
		if raw:
			last_line = raw.decode("utf-8")[:-1].split("\n")[-1]
			prev = _sha256_text(last_line)

	report_json = report.to_json()
	entry = {
		"actor": actor,
		"pr": pr,
		"prev": prev,
		"reason": reason,
		"report": json.loads(report_json),
		"report_digest": _sha256_text(report_json),
	}
	line = _canonical_json(entry)
	try:
		with log_path.open("a", encoding="utf-8", newline="\n") as handle:
			handle.write(line + "\n")
	except OSError as exc:
		raise KernelError(f"cannot append weakening log {log_path}: {exc}") from exc
	return _sha256_text(line)

