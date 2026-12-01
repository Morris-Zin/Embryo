"""Append-only regression fixtures for the verification kernel (ADR 0011 section 6)."""

from __future__ import annotations

import hashlib
import json
from collections.abc import Iterable
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from verify.kernel.codec import decode, encode
from verify.kernel.model import KernelError

_FIXTURE_KEYS = frozenset({"case_id", "law_id", "law_version", "drawn", "note"})


@dataclass(frozen=True)
class Fixture:
	case_id: str
	law_id: str
	law_version: int
	drawn: tuple[Any, ...]
	note: str = ""


def _canonical_json(value: Any) -> str:
	try:
		return json.dumps(value, sort_keys=True, separators=(",", ":"), allow_nan=False)
	except (TypeError, ValueError) as exc:
		raise KernelError(f"fixture value is not canonical JSON: {exc}") from exc


def case_id_for(law_id, drawn, *, encoded: bool = False) -> str:
	"""Return the stable case ID for a law ID and its drawn values.

	*drawn* holds raw values unless ``encoded=True`` says it is already the codec
	form (as the runner records it). The two are never guessed apart.
	"""
	if not isinstance(law_id, str) or not law_id:
		raise KernelError("fixture law_id must be a non-empty string")
	if encoded:
		if not isinstance(drawn, (tuple, list)):
			raise KernelError("fixture drawn values must be a tuple or list")
		return _case_id_from_encoded(law_id, tuple(drawn))
	return _case_id_from_encoded(law_id, _normalise_drawn(drawn))


def _case_id_from_encoded(law_id: str, drawn_json: tuple[Any, ...]) -> str:
	digest = hashlib.sha256(_canonical_json({"law_id": law_id, "drawn": tuple(drawn_json)}).encode("utf-8")).hexdigest()
	return f"fx-{digest[:16]}"


def _encoded_form(value: Any) -> Any:
	"""Return the canonical encoded form of a raw draw value.

	Raw values are always encoded, never guessed: a user dict shaped like a codec
	tag (``{"__t": "tuple", ...}``) must stay a dict. Callers holding already
	encoded draws (worker proposals) pass ``encoded=True`` to ``save_fixture``.
	"""
	return encode(value)


def _normalise_drawn(drawn) -> tuple[Any, ...]:
	if isinstance(drawn, (tuple, list)):
		return tuple(_encoded_form(value) for value in drawn)
	raise KernelError("fixture drawn values must be a tuple or list")


def _validate_encoded_drawn(drawn_json: list[Any], path: Path) -> None:
	for value in drawn_json:
		try:
			decoded = decode(value)
		except KernelError as exc:
			raise KernelError(f"invalid encoded fixture value in {path}: {exc}") from exc
		if encode(decoded) != value:
			raise KernelError(f"non-canonical encoded fixture value in {path}")


def _validate_fields(case_id, law_id, law_version, note) -> None:
	if not isinstance(case_id, str) or not case_id:
		raise KernelError("fixture case_id must be a non-empty string")
	if not isinstance(law_id, str) or not law_id:
		raise KernelError("fixture law_id must be a non-empty string")
	if not isinstance(law_version, int) or isinstance(law_version, bool):
		raise KernelError("fixture law_version must be an integer")
	if not isinstance(note, str):
		raise KernelError("fixture note must be a string")


def _payload(fixture: Fixture) -> dict[str, Any]:
	return {
		"case_id": fixture.case_id,
		"law_id": fixture.law_id,
		"law_version": fixture.law_version,
		"drawn": list(fixture.drawn),
		"note": fixture.note,
	}


def _reject_json_constant(value: str) -> None:
	raise ValueError(f"invalid JSON constant {value}")


def _load_fixture_file(path: Path, *, decode_types: bool = True) -> Fixture:
	try:
		text = path.read_text(encoding="utf-8")
	except OSError as exc:
		raise KernelError(f"cannot read fixture {path}: {exc}") from exc
	try:
		payload = json.loads(text, parse_constant=_reject_json_constant)
	except (json.JSONDecodeError, ValueError) as exc:
		raise KernelError(f"invalid fixture JSON in {path}: {exc}") from exc
	if not isinstance(payload, dict) or set(payload) != _FIXTURE_KEYS:
		raise KernelError(f"invalid fixture schema in {path}")
	case_id = payload["case_id"]
	law_id = payload["law_id"]
	law_version = payload["law_version"]
	drawn_json = payload["drawn"]
	note = payload["note"]
	_validate_fields(case_id, law_id, law_version, note)
	if not isinstance(drawn_json, list):
		raise KernelError(f"fixture drawn values in {path} must be a list")
	if decode_types:
		_validate_encoded_drawn(drawn_json, path)
	fixture = Fixture(
		case_id=case_id,
		law_id=law_id,
		law_version=law_version,
		drawn=tuple(drawn_json),
		note=note,
	)
	# With decode_types, the drawn values were just proven canonical, so hashing the
	# stored form equals case_id_for(). Without it, they cannot be re-encoded (pack
	# dataclasses may be unregistered here), so hash the stored form directly.
	expected = _case_id_from_encoded(fixture.law_id, fixture.drawn)
	if fixture.case_id != expected:
		raise KernelError(f"fixture case_id mismatch in {path}: {fixture.case_id} != {expected}")
	return fixture


def load_fixtures(directory, *, decode_types: bool = True, law_ids=None) -> tuple[Fixture, ...]:
	"""Load fixtures in *directory*, sorted by case ID.

	Every fixture's schema, case ID and uniqueness are always checked over its
	stored encoded form. Typed values are decoded (and must be canonical) only when
	``decode_types`` is true, and then only for fixtures whose law ID is in
	``law_ids`` (all fixtures when ``law_ids`` is None). Pack dataclasses register
	only in the process that loads the pack, so a worker must not decode fixtures
	that belong to another pack's laws. With ``law_ids``, only matching fixtures
	are returned.
	"""
	root = Path(directory)
	if not root.is_dir():
		raise KernelError(f"fixture directory does not exist: {root}")
	fixtures = [_load_fixture_file(path, decode_types=False) for path in root.glob("*.json") if path.is_file()]
	fixtures.sort(key=lambda fixture: fixture.case_id)
	seen: set[str] = set()
	for fixture in fixtures:
		if fixture.case_id in seen:
			raise KernelError(f"duplicate fixture case_id: {fixture.case_id}")
		seen.add(fixture.case_id)
	if law_ids is not None:
		wanted = frozenset(law_ids)
		fixtures = [fixture for fixture in fixtures if fixture.law_id in wanted]
	if decode_types:
		for fixture in fixtures:
			_validate_encoded_drawn(list(fixture.drawn), root / f"{fixture.case_id}.json")
	return tuple(fixtures)


def save_fixture(directory, law_id, law_version, drawn, note="", *, encoded: bool = False) -> Fixture:
	"""Append a fixture, refusing to replace any existing fixture with the same case ID.

	``encoded=True`` means *drawn* is already the codec-encoded form (as a worker
	records it). It is stored as-is: a process that has not loaded the owning pack
	cannot decode pack dataclasses, and re-encoding a tagged value would turn it
	into a plain dict.
	"""
	if not isinstance(note, str):
		raise KernelError("fixture note must be a string")
	if not isinstance(law_version, int) or isinstance(law_version, bool):
		raise KernelError("fixture law_version must be an integer")
	if not isinstance(law_id, str) or not law_id:
		raise KernelError("fixture law_id must be a non-empty string")
	if encoded:
		if not isinstance(drawn, (tuple, list)):
			raise KernelError("fixture drawn values must be a tuple or list")
		drawn_tuple = tuple(drawn)
		_canonical_json(list(drawn_tuple))
		case_id = _case_id_from_encoded(law_id, drawn_tuple)
	else:
		drawn_tuple = _normalise_drawn(drawn)
		case_id = _case_id_from_encoded(law_id, drawn_tuple)
	fixture = Fixture(case_id=case_id, law_id=law_id, law_version=law_version, drawn=drawn_tuple, note=note)
	root = Path(directory)
	path = root / f"{case_id}.json"
	if path.exists():
		existing = _load_fixture_file(path, decode_types=not encoded)
		if _canonical_json(_payload(existing)) != _canonical_json(_payload(fixture)):
			raise KernelError(f"append-only fixture already exists with different content: {case_id}")
		return fixture
	root.mkdir(parents=True, exist_ok=True)
	text = json.dumps(_payload(fixture), sort_keys=True, indent=2, allow_nan=False) + "\n"
	try:
		path.write_text(text, encoding="utf-8")
	except OSError as exc:
		raise KernelError(f"cannot write fixture {path}: {exc}") from exc
	return fixture


def _index_fixtures(fixtures: Iterable[Fixture], label: str) -> dict[str, str]:
	indexed: dict[str, str] = {}
	for fixture in fixtures:
		if not isinstance(fixture, Fixture):
			raise KernelError(f"{label} fixture set contains a non-Fixture value")
		encoded = _canonical_json(_payload(fixture))
		if fixture.case_id in indexed and indexed[fixture.case_id] != encoded:
			raise KernelError(f"conflicting duplicate fixture case_id in {label}: {fixture.case_id}")
		indexed[fixture.case_id] = encoded
	return indexed


def diff_fixture_sets(base: Iterable[Fixture], candidate: Iterable[Fixture]) -> dict:
	"""Return sorted case IDs added, removed or modified in *candidate* relative to *base*."""
	base_index = _index_fixtures(base, "base")
	candidate_index = _index_fixtures(candidate, "candidate")
	base_ids = set(base_index)
	candidate_ids = set(candidate_index)
	return {
		"added": sorted(candidate_ids - base_ids),
		"removed": sorted(base_ids - candidate_ids),
		"modified": sorted(
			case_id
			for case_id in base_ids & candidate_ids
			if base_index[case_id] != candidate_index[case_id]
		),
	}
