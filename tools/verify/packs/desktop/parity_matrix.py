"""Evidence model and validators for the desktop/web parity matrix.

The E2E runner is owned by another shard. This module treats it as an external
oracle: copy its inputs to a temporary workspace, invoke ``run.py matrix``
there, and validate only the JSON evidence it emits. The pure validators are
small and deterministic so offline tests can seed red cells without a browser,
bench or native process.
"""

from __future__ import annotations

import hashlib
import json
import shutil
import subprocess
import sys
import tempfile
from dataclasses import dataclass
from pathlib import Path
from typing import Any

ARCHETYPES = (
	"workspace",
	"list",
	"form",
	"report",
	"query-report",
	"tree",
	"dashboard",
	"kanban",
	"calendar",
	"print",
	"page",
)
ARCHETYPE_SET = frozenset(ARCHETYPES)
E2E_COVERAGE_CLASSES = frozenset(f"e2e:{archetype}" for archetype in ARCHETYPES)
CRAWLER_COVERAGE_CLASSES = frozenset(f"crawler:{archetype}" for archetype in ARCHETYPES)
_TARGET_STATUSES = frozenset({"PASS", "FAIL", "BLOCKED"})
_IGNORED_COPY_NAMES = {"__pycache__", ".pytest_cache", "test-results", "matrix"}


class MatrixInputError(ValueError):
	"""The matrix or crawler artifact does not have the required evidence shape."""


@dataclass(frozen=True)
class MatrixEvidence:
	"""One execution of the external matrix runner.

	``payload`` is ``None`` when the runner did not produce parseable JSON. Runner
	errors are evidence defects and therefore law failures, never silent passes.
	"""

	payload: dict[str, Any] | None
	returncode: int | None
	report_path: str = ""
	stdout_path: str = ""
	stderr_path: str = ""
	runner_errors: tuple[str, ...] = ()


@dataclass(frozen=True)
class MatrixRow:
	scenario: str
	archetype: str
	control: str
	action: str
	web_status: str
	native_status: str
	web_reason: str
	native_reason: str

	@property
	def control_key(self) -> tuple[str, str, str]:
		return (self.archetype, self.control, self.action)


@dataclass(frozen=True)
class MatrixEvaluation:
	rows: int
	archetypes: frozenset[str]
	control_actions: frozenset[tuple[str, str, str]]
	red_cells: tuple[str, ...]
	runner_errors: tuple[str, ...]


def _one_line(value: Any, limit: int = 240) -> str:
	text = " ".join(str(value).split())
	if len(text) <= limit:
		return text
	return text[: limit - 3] + "..."


def _target(row: dict[str, Any], target: str, label: str, errors: list[str]) -> tuple[str, str]:
	value = row.get(target)
	if not isinstance(value, dict):
		errors.append(f"{label}: missing object-valued {target} result")
		return "INVALID", ""
	status = value.get("status")
	if not isinstance(status, str) or not status:
		errors.append(f"{label}: missing {target} status")
		return "INVALID", ""
	return status, _one_line(value.get("failure_reason", ""))


def _parse_rows(payload: dict[str, Any]) -> tuple[tuple[MatrixRow, ...], tuple[str, ...]]:
	if not isinstance(payload, dict):
		raise MatrixInputError("matrix report must be a JSON object")
	if payload.get("schema") != 1:
		raise MatrixInputError("matrix report schema must be 1")
	raw_rows = payload.get("rows")
	if not isinstance(raw_rows, list):
		raise MatrixInputError("matrix report rows must be a list")

	rows = []
	errors = []
	for index, raw in enumerate(raw_rows, 1):
		label = f"row {index}"
		if not isinstance(raw, dict):
			errors.append(f"{label}: matrix row must be an object")
			continue
		scenario = raw.get("scenario")
		if isinstance(scenario, str) and scenario:
			label = scenario
		else:
			errors.append(f"row {index}: missing scenario name")
			scenario = label
		archetype = raw.get("archetype")
		if archetype not in ARCHETYPE_SET:
			errors.append(f"{label}: unknown or missing archetype {archetype!r}")
			archetype = ""
		control_action = raw.get("control_action")
		control = action = ""
		if not isinstance(control_action, str) or control_action.count("/") != 1:
			errors.append(f"{label}: control_action must be <control>/<action>")
		else:
			control, action = control_action.split("/", 1)
			if not control or not action:
				errors.append(f"{label}: control_action must have non-empty control and action")
		row_errors: list[str] = []
		web_status, web_reason = _target(raw, "web", label, row_errors)
		native_status, native_reason = _target(raw, "native", label, row_errors)
		errors.extend(row_errors)
		for target, status in (("web", web_status), ("native", native_status)):
			if status not in _TARGET_STATUSES:
				errors.append(f"{label}: unsupported {target} status {status!r}")
		rows.append(
			MatrixRow(
				scenario=scenario,
				archetype=str(archetype),
				control=control,
				action=action,
				web_status=web_status,
				native_status=native_status,
				web_reason=web_reason,
				native_reason=native_reason,
			)
		)
	return tuple(rows), tuple(errors)


def evaluate_matrix_payload(
	payload: dict[str, Any],
	*,
	inherited_errors: tuple[str, ...] = (),
	returncode: int | None = None,
) -> MatrixEvaluation:
	"""Validate matrix rows and classify red cells and runner errors."""

	rows, row_errors = _parse_rows(payload)
	errors = list(inherited_errors) + list(row_errors)
	if not rows:
		errors.append("matrix contains no scenarios")
	for row in rows:
		for target, status, reason in (
			("web", row.web_status, row.web_reason),
			("native", row.native_status, row.native_reason),
		):
			if status == "BLOCKED":
				suffix = f": {reason}" if reason else ""
				errors.append(f"{row.scenario}: {target} runner evidence is BLOCKED{suffix}")
	red_cells = tuple(
		f"{row.scenario} ({row.archetype} {row.control}/{row.action}): "
		f"web PASS, native FAIL — {row.native_reason or 'no failure reason recorded'}"
		for row in rows
		if row.web_status == "PASS" and row.native_status == "FAIL"
	)

	statuses = {row.web_status for row in rows} | {row.native_status for row in rows}
	if returncode is None:
		errors.append("matrix runner exit code is unavailable")
	elif returncode not in (0, 1, 2):
		errors.append(f"matrix runner exited with unexpected code {returncode}")
	elif returncode == 0 and statuses != {"PASS"}:
		errors.append("matrix runner exited 0 despite non-PASS rows")
	elif returncode == 1 and "FAIL" not in statuses:
		errors.append("matrix runner exited 1 without a FAIL row")
	elif returncode == 2 and "BLOCKED" not in statuses:
		errors.append("matrix runner exited 2 without a BLOCKED row")

	return MatrixEvaluation(
		rows=len(rows),
		archetypes=frozenset(row.archetype for row in rows if row.archetype in ARCHETYPE_SET),
		control_actions=frozenset(
			row.control_key for row in rows if row.archetype in ARCHETYPE_SET and row.control and row.action
		),
		red_cells=red_cells,
		runner_errors=tuple(errors),
	)


def evaluate_matrix_evidence(evidence: MatrixEvidence) -> MatrixEvaluation:
	"""Validate one subprocess result, failing closed when its report is absent."""

	if evidence.payload is None:
		raise MatrixInputError("matrix runner did not produce a parseable report")
	return evaluate_matrix_payload(
		evidence.payload,
		inherited_errors=evidence.runner_errors,
		returncode=evidence.returncode,
	)


def crawler_entries(payload: dict[str, Any]) -> frozenset[tuple[str, str, str]]:
	"""Extract observed ``(archetype, control, action)`` obligations."""

	if not isinstance(payload, dict):
		raise MatrixInputError("crawler coverage must be a JSON object")
	if payload.get("schema") != 1:
		raise MatrixInputError("crawler coverage schema must be 1")
	matrix = payload.get("matrix")
	if not isinstance(matrix, dict):
		raise MatrixInputError("crawler coverage matrix must be an object")
	errors = []
	entries = set()
	for archetype, raw_entries in matrix.items():
		if archetype not in ARCHETYPE_SET:
			errors.append(f"unknown crawler archetype {archetype!r}")
			continue
		if not isinstance(raw_entries, dict):
			errors.append(f"{archetype}: crawler entries must be an object")
			continue
		for key, detail in raw_entries.items():
			if not isinstance(key, str) or key.count("__") != 1:
				errors.append(f"{archetype}: invalid control/action key {key!r}")
				continue
			control, action = key.split("__", 1)
			if not control or not action:
				errors.append(f"{archetype}: empty control/action key {key!r}")
				continue
			if not isinstance(detail, dict) or type(detail.get("observed_count")) is not int or detail["observed_count"] <= 0:
				errors.append(f"{archetype} {control}/{action}: missing positive observed_count")
				continue
			entries.add((archetype, control, action))
	if errors:
		raise MatrixInputError("; ".join(errors))
	return frozenset(entries)


def format_entry(entry: tuple[str, str, str]) -> str:
	archetype, control, action = entry
	return f"{archetype} {control}/{action}"


def fake_matrix_evidence(defect: str = "") -> MatrixEvidence:
	"""Small deterministic matrix used by offline worlds and non-vacuity tests."""

	red_cell = defect == "e2e_red_cell"
	rows = []
	for archetype in ARCHETYPES:
		native_status = "FAIL" if red_cell and archetype == "form" else "PASS"
		rows.append(
			{
				"scenario": f"fake_{archetype.replace('-', '_')}",
				"archetype": archetype,
				"control_action": "route/open_route",
				"web": {"status": "PASS", "failure_reason": "", "screenshot": ""},
				"native": {
					"status": native_status,
					"failure_reason": "seeded native red cell" if native_status == "FAIL" else "",
					"screenshot": "fake-native.png" if native_status == "FAIL" else "",
				},
			}
		)
	web_pass = sum(row["web"]["status"] == "PASS" for row in rows)
	native_pass = sum(row["native"]["status"] == "PASS" for row in rows)
	both_pass = sum(row["web"]["status"] == row["native"]["status"] == "PASS" for row in rows)
	payload = {
		"schema": 1,
		"run": "fake-matrix",
		"summary": {"total": len(rows), "web_pass": web_pass, "native_pass": native_pass, "both_pass": both_pass},
		"rows": rows,
	}
	return MatrixEvidence(
		payload=payload,
		returncode=1 if red_cell else 0,
		report_path="fake/matrix/latest.json",
	)


def fake_crawler_coverage_payload(defect: str = "") -> dict[str, Any]:
	"""Coverage obligations matching :func:`fake_matrix_evidence` unless defective."""

	matrix = {
		archetype: {
			"route__open_route": {
				"example_doctypes": ["Item"],
				"example_routes": ["/app/item"],
				"observed_count": 1,
			}
		}
		for archetype in ARCHETYPES
	}
	if defect == "crawler_gap":
		matrix["form"]["button__save"] = {
			"example_doctypes": ["Item"],
			"example_routes": ["/app/item/new"],
			"observed_count": 1,
		}
	return {"schema": 1, "matrix": matrix, "route_attempts": {}, "scenarios": len(ARCHETYPES), "shortcut_registrations": {}}


def copy_input_tree(source: Path, destination: Path) -> None:
	"""Copy an oracle input tree without its generated evidence or caches."""

	def ignore(_directory: str, names: list[str]) -> set[str]:
		return {name for name in names if name in _IGNORED_COPY_NAMES or name.endswith(".pyc")}

	shutil.copytree(source, destination, ignore=ignore)


def stage_e2e_workspace(source_frontend: Path, destination: Path) -> Path:
	"""Mirror the read-only E2E runner inputs into a disposable tree."""

	e2e = source_frontend / "e2e"
	tools = source_frontend / "tools"
	crawler_scenarios = source_frontend / "oracle" / "crawler" / "scenarios"
	for required in (e2e, tools, crawler_scenarios):
		if not required.is_dir():
			raise MatrixInputError(f"required E2E input directory is missing: {required}")
	frontend = destination / "desktop-frontend"
	copy_input_tree(e2e, frontend / "e2e")
	copy_input_tree(tools, frontend / "tools")
	copy_input_tree(crawler_scenarios, frontend / "oracle" / "crawler" / "scenarios")
	return frontend / "e2e"


def tree_input_digest(*roots: Path) -> str:
	"""Digest source inputs so retries in one worker share exactly equivalent evidence."""

	digest = hashlib.sha256()
	for root in roots:
		if not root.is_dir():
			raise MatrixInputError(f"matrix input tree is missing: {root}")
		for path in sorted(item for item in root.rglob("*") if item.is_file()):
			relative = path.relative_to(root).as_posix()
			if any(part in _IGNORED_COPY_NAMES for part in path.parts) or relative.endswith(".pyc"):
				continue
			digest.update(str(root).encode("utf-8", errors="replace") + b"\0")
			digest.update(relative.encode("utf-8") + b"\0")
			digest.update(hashlib.sha256(path.read_bytes()).digest())
	return digest.hexdigest()


def _write_redacted(path: Path, text: str, secrets: tuple[str, ...]) -> None:
	for secret in secrets:
		if secret:
			text = text.replace(secret, "<redacted>")
	path.write_text(text, encoding="utf-8", errors="replace")


def run_matrix_subprocess(
	source_frontend: Path,
	*,
	credentials: Path,
	native_exe: Path,
	base_url: str,
	artifact_root: Path,
	env: dict[str, str] | None = None,
	timeout_s: int = 3600,
) -> MatrixEvidence:
	"""Run ``desktop-frontend/e2e/run.py matrix`` in a copied workspace.

	The copy is essential: the runner intentionally writes ``matrix/latest.*`` and
	``test-results``, while this pack is only allowed to consume the runner read-only.
	"""

	try:
		workspace = Path(tempfile.mkdtemp(prefix="e2e-matrix-", dir=artifact_root))
		mirror = stage_e2e_workspace(source_frontend, workspace / "inputs")
	except (OSError, MatrixInputError) as exc:
		return MatrixEvidence(None, None, runner_errors=(f"cannot stage E2E matrix inputs: {_one_line(exc)}",))

	report = mirror / "matrix" / "latest.json"
	stdout_path = workspace / "matrix.stdout.log"
	stderr_path = workspace / "matrix.stderr.log"
	command = [
		sys.executable,
		str(mirror / "run.py"),
		"matrix",
		"--credentials",
		str(credentials),
		"--native-exe",
		str(native_exe),
		"--url",
		base_url,
		# The runner's default adds a second workspace and timestamp prefix.
		# Long crawler scenario names then overflow Windows screenshot paths.
		"--out",
		str(workspace / "r"),
	]
	secrets = tuple(
		value
		for key in ("KHITMEE_ERP_PASS", "KHITMEE_ERP_PASSWORD", "ERPNEXT_PASSWORD", "ADMIN_PASSWORD")
		if (value := (env or {}).get(key))
	)
	try:
		completed = subprocess.run(
			command,
			cwd=workspace,
			env=env,
			stdin=subprocess.DEVNULL,
			capture_output=True,
			text=True,
			encoding="utf-8",
			errors="replace",
			timeout=timeout_s,
			check=False,
		)
	except subprocess.TimeoutExpired:
		return MatrixEvidence(
			None,
			None,
			report_path=str(report),
			runner_errors=(f"matrix runner exceeded {timeout_s}s",),
		)
	except OSError as exc:
		return MatrixEvidence(
			None,
			None,
			report_path=str(report),
			runner_errors=(f"matrix runner could not start: {_one_line(exc)}",),
		)

	_write_redacted(stdout_path, completed.stdout or "", secrets)
	_write_redacted(stderr_path, completed.stderr or "", secrets)
	errors = []
	payload = None
	if not report.is_file():
		tail = _one_line((completed.stderr or completed.stdout or "no runner output").strip() or "no runner output")
		errors.append(f"matrix report was not written (last output: {tail})")
	else:
		try:
			loaded = json.loads(report.read_text(encoding="utf-8"))
			if not isinstance(loaded, dict):
				errors.append("matrix report top level is not an object")
			else:
				payload = loaded
		except (OSError, UnicodeError, json.JSONDecodeError) as exc:
			errors.append(f"matrix report is not valid JSON: {_one_line(exc)}")
	return MatrixEvidence(
		payload,
		completed.returncode,
		report_path=str(report),
		stdout_path=str(stdout_path),
		stderr_path=str(stderr_path),
		runner_errors=tuple(errors),
	)
