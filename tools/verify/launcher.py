"""Trusted launcher and worker orchestration for the verification kernel (ADR 0011 section 13)."""

from __future__ import annotations

import argparse
import importlib.util
import io
import json
import os
import re
import subprocess
import sys
import tempfile
import time
import tomllib
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, contextmanager
from contextvars import ContextVar, copy_context
from dataclasses import dataclass
from dataclasses import asdict, replace
from functools import partial
from pathlib import Path
from typing import Any

from verify.kernel.canaries import (
	CanaryCorpus,
	KillMatrix,
	_canary_from_mapping,
	assert_all_killed,
	corpus_from_pack,
	reject_duplicate_matrix_keys,
	run_canaries,
)
from verify.kernel.fixtures import load_fixtures, save_fixture
from verify.kernel.manifest import Manifest, manifest_from_git, manifest_from_worktree, verify_manifest
from verify.kernel.model import (
	CANDIDATE_NAMESPACE_PREFIX,
	Binding,
	KernelError,
	LawKind,
	LawResult,
	LawSpec,
	Outcome,
	RunVerdict,
	Tier,
	Verdict,
)
from verify.kernel.registry import Registry, candidate_registry, check_no_collisions
from verify.kernel.report import build_report
from verify.kernel.runner import run_law, run_laws
from verify.kernel.verdict import aggregate, evidence_digest
from verify.kernel.verdict import from_json as verdict_from_json
from verify.kernel.verdict import to_json as verdict_to_json
from verify.project import Project

VERIFY_DIR = Path(__file__).resolve().parent
TOOLS_DIR = VERIFY_DIR.parent
REPO_ROOT = TOOLS_DIR.parent
FIXTURES_DIR = VERIFY_DIR / "fixtures"
DEFAULT_TIMEOUT_S = 120.0
_ALWAYS_OFFLINE_PACKS = frozenset({"verify.packs.toyledger", "verify.packs.kernelself"})
_ISOLATE_WORKER_STORAGE = ContextVar("verify_isolate_worker_storage", default=False)
_PROJECT = ContextVar[Project | None]("verify_project", default=None)
_PORTABLE_VERIFIER_FILES = ("__init__.py", "__main__.py", "cli.py", "launcher.py", "project.py", "kernel/**")
_WORKER_PACK_ORIGINS = "EMBRYO_VERIFY_WORKER_PACK_ORIGINS"


@contextmanager
def _project_scope(project: Project | None):
	token = _PROJECT.set(project)
	try:
		yield
	finally:
		_PROJECT.reset(token)


def _repository_root() -> Path:
	project = _PROJECT.get()
	return REPO_ROOT if project is None else project.root


@dataclass(frozen=True)
class _ProcessOutcome:
	returncode: int | None
	timed_out: bool
	stdout: str
	stderr: str


@dataclass(frozen=True)
class _WorkerInventory:
	required_ids: tuple[str, ...] = ()
	law_ids: tuple[str, ...] = ()
	errors: tuple[str, ...] = ()
	# Set only by _read_inventory after validating the worker's complete record.
	valid: bool = False


def _compact_json(value: Any) -> str:
	return json.dumps(value, sort_keys=True, separators=(",", ":"), default=repr)


def _write_text(path: Path, text: str) -> None:
	try:
		path.parent.mkdir(parents=True, exist_ok=True)
		path.write_text(text, encoding="utf-8", newline="\n")
	except OSError as exc:
		raise KernelError(f"cannot write {path}: {exc}") from exc


def _inventory_path(out_path: Path) -> Path:
	return Path(str(out_path) + ".inventory")


def _write_inventory(out_path: Path, inventory: _WorkerInventory) -> None:
	payload = {
		"required_ids": list(inventory.required_ids),
		"law_ids": list(inventory.law_ids),
		"errors": list(inventory.errors),
	}
	_write_text(_inventory_path(out_path), json.dumps(payload, sort_keys=True, separators=(",", ":")))


def _read_inventory(out_path: Path) -> _WorkerInventory:
	try:
		payload = json.loads(_inventory_path(out_path).read_text(encoding="utf-8"))
	except (OSError, UnicodeError, json.JSONDecodeError):
		return _WorkerInventory()
	if not isinstance(payload, dict) or set(payload) != {"required_ids", "law_ids", "errors"}:
		return _WorkerInventory()
	for items in payload.values():
		if not isinstance(items, list) or any(not isinstance(item, str) or not item for item in items):
			return _WorkerInventory()
	required = payload["required_ids"]
	law_ids = payload["law_ids"]
	valid = (
		len(set(required)) == len(required)
		and len(set(law_ids)) == len(law_ids)
		and set(required) <= set(law_ids)
	)
	return _WorkerInventory(tuple(required), tuple(law_ids), tuple(payload["errors"]), valid)


def _read_verdict(path: Path) -> RunVerdict | None:
	try:
		text = path.read_text(encoding="utf-8")
	except OSError:
		return None
	try:
		return verdict_from_json(text)
	except KernelError:
		return None


def _with_evidence(result: LawResult) -> LawResult:
	if result.evidence_sha256:
		return result
	return replace(result, evidence_sha256=evidence_digest(result))


def _with_evidence_all(results: tuple[LawResult, ...]) -> tuple[LawResult, ...]:
	return tuple(_with_evidence(result) for result in results)


def _write_result_verdict(out_path: Path, required_ids: tuple[str, ...], results: tuple[LawResult, ...], tier: Tier) -> None:
	results = _with_evidence_all(results)
	_write_text(out_path, verdict_to_json(aggregate(required_ids, results, tier=tier)))


def _load_worker_pack(registry: Registry, pack: str) -> None:
	origins = json.loads(os.environ.get(_WORKER_PACK_ORIGINS, "{}"))
	origin = origins.get(pack)
	if origin is None:
		registry.load_pack(pack)
	else:
		registry.load_pack(pack, expected_origin=Path(origin))


def _load_registry_catching(registry: Registry, packs: tuple[str, ...]) -> tuple[tuple[str, ...], dict[str, str]]:
	errors = []
	packs_by_law: dict[str, str] = {}
	for pack in packs:
		try:
			_load_worker_pack(registry, pack)
		except BaseException as exc:  # worker boundary: pack SystemExit must become data, not a silent pass
			errors.append(f"{pack}: {exc.__class__.__name__}: {exc}")
		else:
			for spec in registry.laws():
				packs_by_law.setdefault(spec.id, pack)
	return tuple(errors), packs_by_law


def _registration_error_ids(packs: tuple[str, ...]) -> tuple[str, ...]:
	return tuple(f"{pack}.__registration__" for pack in packs) or ("__judge__",)


def _with_detail_versions(results: tuple[LawResult, ...], registry: Registry) -> tuple[LawResult, ...]:
	versions = {spec.id: spec.version for spec in registry.laws()}
	updated = []
	for result in results:
		detail = result.detail
		if detail:
			try:
				payload = json.loads(detail)
			except json.JSONDecodeError:
				payload = None
			if isinstance(payload, dict) and payload.get("law_id") in versions and "law_version" not in payload:
				payload["law_version"] = versions[payload["law_id"]]
				detail = _compact_json(payload)
		updated.append(replace(result, detail=detail))
	return tuple(updated)


def judge_main(args) -> int:
	"""Run only base packs in this worker and write a verdict JSON document."""
	tier = Tier(args.tier)
	packs = tuple(args.pack)
	registry = Registry()
	load_errors, packs_by_law = _load_registry_catching(registry, packs)
	replay_law_id = getattr(args, "replay_law", None)
	required_ids = (replay_law_id,) if replay_law_id is not None else tuple(sorted(registry.freeze(tier)))
	law_ids = tuple(spec.id for spec in registry.laws())
	out_path = Path(args.out)
	_write_inventory(out_path, _WorkerInventory(required_ids, law_ids, load_errors))

	if load_errors:
		terminal_ids = required_ids or _registration_error_ids(packs)
		detail = "; ".join(load_errors)
		results = tuple(
			LawResult(law_id=law_id, outcome=Outcome.ERROR, detail=detail)
			for law_id in terminal_ids
		)
		_write_result_verdict(out_path, terminal_ids, results, tier)
		return 0

	replay_prefix = _replay_prefix(args)
	if replay_law_id is None:
		fixtures = load_fixtures(args.fixtures, law_ids=set(law_ids))
		results = run_laws(
			registry,
			tier,
			packs_by_law=packs_by_law,
			replay_prefix=replay_prefix,
			seed=args.seed,
			fixtures=fixtures,
			budget_s=args.budget_s,
		)
	else:
		spec = registry.get(replay_law_id)
		results = (run_law(
			spec,
			registry.world(spec.world),
			tier=tier,
			pack=packs_by_law[replay_law_id],
			replay_prefix=replay_prefix,
			seed=args.seed,
			budget_s=args.budget_s,
			fixtures=load_fixtures(args.fixtures, law_ids={replay_law_id}),
		),)
	_write_result_verdict(out_path, required_ids, _with_detail_versions(tuple(results), registry), tier)
	return 0


def _dummy_law(ctx) -> None:
	ctx.check(True)


def _replay_prefix(args) -> tuple[str, ...] | None:
	descriptor = getattr(args, "replay_project", None)
	return ("embryo-verify", "--project", descriptor) if descriptor is not None else None


def _set_worker_replay_project(arguments: list[str]) -> None:
	project = _PROJECT.get()
	if project is not None:
		arguments.extend(["--replay-project", str(project.descriptor)])


def _rewrite_detail_law_id(detail: str, old_id: str, new_id: str) -> str:
	if not detail:
		return detail
	try:
		payload = json.loads(detail)
	except (TypeError, json.JSONDecodeError):
		return detail
	if not isinstance(payload, dict) or payload.get("law_id") != old_id:
		return detail
	payload["law_id"] = new_id
	return _compact_json(payload)


def _qualified_result(result: LawResult, namespace: str) -> LawResult:
	qualified_id = result.law_id if result.law_id.startswith(f"{namespace}/") else f"{namespace}/{result.law_id}"
	return replace(
		result,
		law_id=qualified_id,
		detail=_rewrite_detail_law_id(result.detail, result.law_id, qualified_id),
	)


def _validate_candidate_label(label: str) -> None:
	if re.fullmatch(r"[A-Za-z0-9._-]+", label) is None:
		raise KernelError("candidate label must match [A-Za-z0-9._-]+")


def candidate_main(args) -> int:
	"""Run one candidate pack in a namespace-isolated worker."""
	tier = Tier(args.tier)
	label = args.label
	_validate_candidate_label(label)
	registry = candidate_registry(label)
	load_errors, packs_by_law = _load_registry_catching(registry, (args.pack,))
	required_ids = tuple(sorted(registry.freeze(tier)))
	law_ids = tuple(spec.id for spec in registry.laws())
	out_path = Path(args.out)
	_write_inventory(out_path, _WorkerInventory(required_ids, law_ids, load_errors))

	collision_error = ""
	collisions: tuple[str, ...] = ()
	if not load_errors:
		base = Registry()
		for law_id in sorted(set(args.base_id)):
			base.register(LawSpec(id=law_id, kind=LawKind.INVARIANT, func=_dummy_law))
		collisions = tuple(sorted(set(args.base_id) & set(law_ids)))
		try:
			check_no_collisions(base, registry)
		except BaseException as exc:
			collision_error = str(exc)

	if load_errors:
		terminal_ids = required_ids or (f"{args.pack}.__registration__",)
		detail = "; ".join(load_errors)
		results = tuple(
			LawResult(law_id=law_id, outcome=Outcome.ERROR, detail=detail)
			for law_id in terminal_ids
		)
	elif collision_error:
		terminal_ids = collisions or ("__collision__",)
		results = tuple(
			LawResult(law_id=law_id, outcome=Outcome.ERROR, detail=collision_error)
			for law_id in terminal_ids
		)
	else:
		fixtures = load_fixtures(args.fixtures, law_ids={spec.id for spec in registry.laws()})
		terminal_ids = required_ids
		results = _with_detail_versions(
			tuple(
				run_laws(
					registry,
					tier,
					packs_by_law=packs_by_law,
					replay_prefix=_replay_prefix(args),
					seed=args.seed,
					fixtures=fixtures,
					budget_s=args.budget_s,
				)
			),
			registry,
		)

	qualified_results = tuple(_qualified_result(result, registry.namespace) for result in results)
	qualified_required = tuple(
		law_id if law_id.startswith(f"{registry.namespace}/") else f"{registry.namespace}/{law_id}"
		for law_id in terminal_ids
	)
	_write_result_verdict(out_path, qualified_required, qualified_results, tier)
	return 0


def _timeout_for(budget_s: float | None, timeout_s: float | None) -> float:
	if timeout_s is not None:
		return timeout_s
	if budget_s is not None:
		return max(10.0, budget_s + 20.0)
	return DEFAULT_TIMEOUT_S


def _subprocess_env() -> dict[str, str]:
	env = os.environ.copy()
	env.pop(_WORKER_PACK_ORIGINS, None)
	paths = [str(TOOLS_DIR)]
	project = _PROJECT.get()
	if project is not None:
		paths.append(str(project.root))
		env[_WORKER_PACK_ORIGINS] = _compact_json({
			name: str(project.root / pack.source) for name, pack in project.packs.items()
		})
	if existing := env.get("PYTHONPATH"):
		paths.append(existing)
	env["PYTHONPATH"] = os.pathsep.join(paths)
	return env


def _git_bytes(
	arguments: list[str], *, data: bytes | None = None, subject: str = "committed fixtures"
) -> bytes:
	try:
		completed = subprocess.run(
			["git", "--no-replace-objects", "--literal-pathspecs", *arguments],
			cwd=_repository_root(),
			stdin=subprocess.DEVNULL if data is None else None,
			input=data,
			capture_output=True,
			timeout=10,
			check=False,
		)
	except (OSError, subprocess.TimeoutExpired) as exc:
		raise KernelError(f"cannot inspect {subject}: {exc}") from exc
	if completed.returncode != 0:
		detail = completed.stderr.decode("utf-8", errors="replace").strip()
		raise KernelError(f"cannot inspect {subject}: git exited {completed.returncode}: {detail}")
	return completed.stdout


def _judge_commit() -> str:
	project = _PROJECT.get()
	if project is not None:
		return project.commit
	output = _git_bytes(["rev-parse", "--verify", "HEAD^{commit}"], subject="judge commit")
	return output.decode("ascii").strip()


def _committed_fixture_files(commit: str) -> tuple[tuple[str, str], ...]:
	project = _PROJECT.get()
	directory = "tools/verify/fixtures" if project is None else project.fixtures
	output = _git_bytes(["ls-tree", "-r", "-z", "--name-only", commit, "--", directory])
	prefix = f"{directory}/"
	files = []
	for raw_path in output.split(b"\0"):
		if not raw_path:
			continue
		try:
			git_path = raw_path.decode("utf-8")
		except UnicodeDecodeError as exc:
			raise KernelError("committed fixture path is not valid UTF-8") from exc
		if not git_path.startswith(prefix):
			continue
		name = git_path[len(prefix) :]
		if not name or "/" in name or not name.endswith(".json"):
			continue
		files.append((git_path, name))
	return tuple(sorted(files))


def _materialize_committed_fixtures(directory: Path, *, commit: str | None = None) -> None:
	try:
		directory.mkdir(parents=True, exist_ok=True)
	except OSError as exc:
		raise KernelError(f"cannot create committed fixture directory {directory}: {exc}") from exc
	commit = commit or _judge_commit()
	for git_path, name in _committed_fixture_files(commit):
		blob = _git_bytes(["show", f"{commit}:{git_path}"])
		try:
			(directory / name).write_bytes(blob)
		except OSError as exc:
			raise KernelError(f"cannot materialize committed fixture {git_path}: {exc}") from exc


def _coerce_output(value: Any) -> str:
	if value is None:
		return ""
	if isinstance(value, bytes):
		return value.decode("utf-8", errors="replace")
	return str(value)


def _run_worker_process(entrypoint: Path, arguments: list[str], timeout_s: float) -> _ProcessOutcome:
	command = [sys.executable, str(entrypoint), *arguments]
	env = _subprocess_env()
	with ExitStack() as storage:
		portable = _PROJECT.get() is not None
		if portable or _ISOLATE_WORKER_STORAGE.get():
			# Hypothesis also writes its source constants with database=None.
			directory = storage.enter_context(tempfile.TemporaryDirectory(prefix="verify-worker-storage-"))
			env["HYPOTHESIS_STORAGE_DIRECTORY"] = directory
			env["PYTHONDONTWRITEBYTECODE"] = "1"
			if portable:
				# A stale timestamp-based cache can disagree with the manifest's source bytes.
				env["PYTHONPYCACHEPREFIX"] = str(Path(directory) / "pycache")
		try:
			completed = subprocess.run(
				command,
				cwd=_repository_root(),
				env=env,
				stdin=subprocess.DEVNULL,
				capture_output=True,
				text=True,
				encoding="utf-8",
				errors="replace",
				timeout=timeout_s,
				check=False,
			)
		except subprocess.TimeoutExpired as exc:
			return _ProcessOutcome(
				returncode=None,
				timed_out=True,
				stdout=_coerce_output(exc.stdout),
				stderr=_coerce_output(exc.stderr),
			)
	return _ProcessOutcome(completed.returncode, False, completed.stdout, completed.stderr)


def _run_verify_process(arguments: list[str], timeout_s: float) -> _ProcessOutcome:
	"""Run a base or candidate judge through the verification CLI."""
	return _run_worker_process(VERIFY_DIR, arguments, timeout_s)


def _worker_detail(label: str, outcome: _ProcessOutcome) -> str:
	if outcome.timed_out:
		return f"{label} worker timed out"
	if outcome.returncode is None:
		return f"{label} worker did not complete"
	detail = f"{label} worker exited {outcome.returncode}"
	stderr = outcome.stderr.strip()
	if stderr:
		detail += f": {stderr.splitlines()[-1][:200]}"
	return detail


def _pinned_law_ids(packs: tuple[str, ...], tier: Tier) -> tuple[str, ...]:
	"""Read the declared minimum without importing packs or discovery hooks."""
	project = _PROJECT.get()
	if project is not None:
		required = set()
		for pack in packs:
			ids = project.pack(pack).required_ids(tier)
			if not ids:
				raise KernelError(f"portable pack {pack!r} has no required laws for {tier.value}")
			if required.intersection(ids):
				raise KernelError(f"portable pack {pack!r} repeats another pack's required law")
			required.update(ids)
		return tuple(sorted(required))
	builtins = [pack for pack in packs if pack.startswith("verify.packs.")]
	if not builtins:
		return ()
	path = VERIFY_DIR / "packs" / "required-laws.toml"
	try:
		with path.open("rb") as handle:
			pinned = tomllib.load(handle)
	except (OSError, UnicodeError, ValueError) as exc:
		raise KernelError(f"cannot read pinned law inventory {path.name}: {exc}") from exc
	required = set()
	valid_groups = {"all_tiers", *(supported.value for supported in Tier)}
	for pack in builtins:
		groups = pinned.get(pack)
		if not isinstance(groups, dict) or not groups or set(groups) - valid_groups:
			raise KernelError(f"missing or invalid pinned law inventory for {pack}")
		for group, ids in groups.items():
			if not isinstance(ids, list) or not ids or not all(isinstance(law_id, str) and law_id for law_id in ids):
				raise KernelError(f"invalid law ids for {pack} in {group}")
			if group in ("all_tiers", tier.value):
				required.update(ids)
	return tuple(sorted(required))


def _worker_completion_error(verdict: RunVerdict, tier: Tier) -> str | None:
	if verdict.tier is not tier:
		return f"worker completed tier {verdict.tier.value}, expected {tier.value}"
	if verdict.kernel_errors:
		return "worker reported kernel errors: " + ", ".join(verdict.kernel_errors)
	if verdict.candidate_results:
		return "worker returned unexpected nested candidate results"
	return None


def _fill_worker_death(
	required_ids: tuple[str, ...],
	results: tuple[LawResult, ...],
	detail: str,
) -> tuple[LawResult, ...]:
	# A worker that died, timed out or exited non-zero cannot vouch for anything it
	# wrote: downgrade its PASS/INCONCLUSIVE rows to WORKER_DEATH, keep its failures
	# (they are still evidence of a defect), and synthesize WORKER_DEATH for gaps.
	completed = [
		result
		if result.outcome.is_failure
		else LawResult(law_id=result.law_id, outcome=Outcome.WORKER_DEATH, detail=f"{detail}; untrusted {result.outcome.value}")
		for result in results
	]
	seen = {result.law_id for result in completed}
	for law_id in required_ids:
		if law_id not in seen:
			completed.append(LawResult(law_id=law_id, outcome=Outcome.WORKER_DEATH, detail=detail))
	return _with_evidence_all(tuple(completed))


def _run_base_judge(
	packs: tuple[str, ...],
	tier: Tier,
	*,
	seed: int,
	budget_s: float | None,
	timeout_s: float | None,
	fixtures_dir: Path,
	pinned_ids: tuple[str, ...],
) -> tuple[tuple[str, ...], tuple[str, ...], tuple[LawResult, ...]]:
	with tempfile.TemporaryDirectory(prefix="verify-judge-") as directory:
		out_path = Path(directory) / "results.json"
		arguments = ["_judge", "--tier", tier.value, "--seed", str(seed), "--out", str(out_path)]
		arguments.extend(["--fixtures", str(fixtures_dir)])
		if budget_s is not None:
			arguments.extend(["--budget-s", str(budget_s)])
		for pack in packs:
			arguments.extend(["--pack", pack])
		_set_worker_replay_project(arguments)
		outcome = _run_verify_process(arguments, _timeout_for(budget_s, timeout_s))
		inventory = _read_inventory(out_path)
		verdict = _read_verdict(out_path)

		declared = set(inventory.required_ids)
		reported = set(verdict.required_ids) if verdict is not None else set()
		required_ids = tuple(sorted(declared | reported | set(pinned_ids))) or ("__judge__",)
		law_ids = tuple(sorted(set(inventory.law_ids) | set(required_ids)))
		if verdict is None or outcome.timed_out or outcome.returncode != 0:
			results = () if verdict is None else verdict.results
			results = _fill_worker_death(required_ids, tuple(results), _worker_detail("base judge", outcome))
		else:
			omitted = set(pinned_ids) - declared
			results = tuple(row for row in verdict.results if row.law_id not in omitted)
			results += tuple(
				LawResult(law_id=law_id, outcome=Outcome.MISSING, detail="required by the pinned pack inventory")
				for law_id in sorted(omitted)
			)
			# Registration failures can have synthetic worker error ids. A successful
			# worker, in contrast, must account for the same ids in both records.
			error = _worker_completion_error(verdict, tier)
			if error is None and verdict.verdict is Verdict.PASS and (not inventory.valid or declared != reported or inventory.errors):
				error = "base worker inventory disagrees with completion evidence"
			if error is not None:
				required_ids = tuple(sorted(set(required_ids) | {"__judge__"}))
				results += (LawResult(law_id="__judge__", outcome=Outcome.ERROR, detail=error),)
			results = _with_evidence_all(results)
		return required_ids, law_ids, tuple(results)


def _require_all_ids(
	inventory_ids: tuple[str, ...],
	verdict_ids: tuple[str, ...],
	results: tuple[LawResult, ...],
) -> tuple[LawResult, ...]:
	"""Synthesize MISSING rows for every required id a successful worker omitted.

	A worker that exits 0 can still drop rows (for example from an exit hook), and
	candidate results are not aggregated against a required-id list, so absence
	must become an explicit failing row here.
	"""
	present = {result.law_id for result in results}
	completed = list(results)
	for law_id in sorted(set(inventory_ids) | set(verdict_ids)):
		if law_id not in present:
			completed.append(
				LawResult(law_id=law_id, outcome=Outcome.MISSING, detail="worker exited 0 without a result for this law")
			)
	return tuple(completed)


def _candidate_worker_id(label: str, law_id: str) -> str:
	return f"{CANDIDATE_NAMESPACE_PREFIX}{label}/{law_id}"


def _run_candidate_pack(
	pack: str,
	label: str,
	base_law_ids: tuple[str, ...],
	tier: Tier,
	*,
	seed: int,
	budget_s: float | None,
	timeout_s: float | None,
	fixtures_dir: Path,
) -> tuple[LawResult, ...]:
	with tempfile.TemporaryDirectory(prefix="verify-candidate-") as directory:
		out_path = Path(directory) / "results.json"
		arguments = [
			"_candidate",
			"--pack",
			pack,
			f"--label={label}",
			"--tier",
			tier.value,
			"--seed",
			str(seed),
			"--out",
			str(out_path),
			"--fixtures",
			str(fixtures_dir),
		]
		if budget_s is not None:
			arguments.extend(["--budget-s", str(budget_s)])
		for law_id in sorted(set(base_law_ids)):
			arguments.extend(["--base-id", law_id])
		_set_worker_replay_project(arguments)
		outcome = _run_verify_process(arguments, _timeout_for(budget_s, timeout_s))
		inventory = _read_inventory(out_path)
		verdict = _read_verdict(out_path)

		worker_id = _candidate_worker_id(label, "__worker__")
		inventory_ids = tuple(_candidate_worker_id(label, law_id) for law_id in inventory.required_ids)
		if verdict is None or outcome.timed_out or outcome.returncode != 0:
			results = () if verdict is None else verdict.results
			# Abnormal termination must always leave a failing row, even for a pack
			# that declared (or claimed) zero laws in this tier.
			required_ids = inventory_ids or (verdict.required_ids if verdict is not None else ()) or (worker_id,)
			return _fill_worker_death(required_ids, tuple(results), _worker_detail("candidate judge", outcome))
		results = tuple(verdict.results)
		completion_error = _worker_completion_error(verdict, tier)
		if completion_error is None and verdict.verdict is Verdict.PASS and inventory.errors:
			completion_error = "candidate worker inventory reports errors: " + ", ".join(inventory.errors)
		if completion_error is not None:
			error = LawResult(law_id=worker_id, outcome=Outcome.ERROR, detail=completion_error)
			return _with_evidence_all((*results, error))
		if not inventory.valid:
			# A successful worker must declare its laws; an absent or malformed
			# inventory cannot be told apart from rows dropped on the way out.
			error = LawResult(
				law_id=worker_id,
				outcome=Outcome.ERROR,
				detail="candidate worker exited 0 without a valid law inventory",
			)
			return _with_evidence_all((*results, error))
		if set(inventory_ids) != set(verdict.required_ids):
			results = (
				*results,
				LawResult(
					law_id=worker_id,
					outcome=Outcome.ERROR,
					detail=(
						"candidate verdict required ids disagree with the worker's law inventory: "
						f"inventory {sorted(inventory_ids)}, verdict {sorted(verdict.required_ids)}"
					),
				),
			)
		return _with_evidence_all(_require_all_ids(inventory_ids, verdict.required_ids, results))


def _discover_canary_cells(pack: str) -> list[tuple[str, str]] | None:
	"""Run in the discovery worker, where find_spec can import pack code."""
	spec = importlib.util.find_spec(pack)
	if spec is None or spec.submodule_search_locations is None:
		return None
	if importlib.util.find_spec(f"{pack}.canaries") is None:
		return None
	corpus = corpus_from_pack(pack)
	return sorted((case.case_id, law_id) for case in corpus.canaries() for law_id in case.law_ids)


def _canaries_main() -> int:
	parser = argparse.ArgumentParser()
	subparsers = parser.add_subparsers(dest="command", required=True)
	discover = subparsers.add_parser("_discover_canaries")
	run = subparsers.add_parser("_canaries")
	for worker in (discover, run):
		worker.add_argument("--canary-pack", required=True)
		worker.add_argument("--out", type=Path, required=True)
	run.add_argument("--pack", action="append", required=True)
	run.add_argument("--tier", required=True, choices=[tier.value for tier in Tier])
	run.add_argument("--seed", type=int, required=True)
	run.add_argument("--corpus-json", type=Path)
	args = parser.parse_args()

	if args.command == "_discover_canaries":
		_write_text(args.out, _compact_json(_discover_canary_cells(args.canary_pack)))
		return 0

	registry = Registry()
	load_errors, _ = _load_registry_catching(registry, tuple(args.pack))
	if load_errors:
		raise KernelError("; ".join(load_errors))
	if args.corpus_json is None:
		corpus = corpus_from_pack(args.canary_pack)
	else:
		entries = json.loads(args.corpus_json.read_text(encoding="utf-8"), object_pairs_hook=reject_duplicate_matrix_keys)
		if not isinstance(entries, list) or not entries:
			raise KernelError("portable canary worker requires a nonempty descriptor list")
		corpus = CanaryCorpus(_canary_from_mapping(entry, str(args.corpus_json)) for entry in entries)
	matrix = run_canaries(corpus, registry, tier=Tier(args.tier), seed=args.seed)
	_write_text(args.out, matrix.to_json())
	return 0


def _canary_worker_output(
	arguments: list[str],
	timeout_s: float,
	*,
	worker: str,
	artifact: str,
) -> str:
	with tempfile.TemporaryDirectory(prefix="verify-canaries-") as directory:
		out_path = Path(directory) / "out.json"
		outcome = _run_worker_process(
			VERIFY_DIR / "launcher.py", [*arguments, "--out", str(out_path)], timeout_s
		)
		if outcome.timed_out or outcome.returncode != 0:
			raise KernelError(_worker_detail(worker, outcome))
		try:
			return out_path.read_text(encoding="utf-8")
		except FileNotFoundError as exc:
			raise KernelError(f"{worker} worker exited 0 without a {artifact}") from exc
		except (OSError, UnicodeError) as exc:
			raise KernelError(f"cannot read {worker} worker {artifact}: {exc}") from exc


def _canary_inventory(pack: str, timeout_s: float) -> set[tuple[str, str]]:
	inventory_json = _canary_worker_output(
		["_discover_canaries", "--canary-pack", pack], timeout_s, worker="canary discovery", artifact="corpus inventory"
	)
	try:
		cells = json.loads(inventory_json)
	except json.JSONDecodeError as exc:
		raise KernelError(f"invalid canary corpus inventory JSON: {exc}") from exc
	if cells is None:
		return set()  # No canary module.
	if not isinstance(cells, list) or not cells:
		raise KernelError("canary corpus inventory must contain at least one cell")
	expected = set()
	for cell in cells:
		if (
			not isinstance(cell, list)
			or len(cell) != 2
			or not all(isinstance(part, str) and part for part in cell)
		):
			raise KernelError("canary corpus inventory cells must contain a case_id and law_id")
		key = (cell[0], cell[1])
		if key in expected:
			raise KernelError(f"duplicate canary corpus inventory cell: {key!r}")
		expected.add(key)
	return expected


def _committed_canary_inventory(pack: str, commit: str) -> set[tuple[str, str]]:
	"""Read declared cells from a frozen Git tree without running pack discovery code."""
	name = pack.removeprefix("verify.packs.")
	if not re.fullmatch(r"[a-zA-Z0-9_]+", name):
		raise KernelError(f"invalid first-party canary pack {pack!r}")
	corpus = _read_committed_canaries(pack, commit, f"tools/verify/packs/{name}/canaries")
	return {(case.case_id, law_id) for case in corpus.canaries() for law_id in case.law_ids}


def committed_canaries(project: Project, pack: str) -> CanaryCorpus:
	"""Read a portable pack's descriptors without importing project code."""
	with _project_scope(project):
		return _read_committed_canaries(pack, project.commit, project.pack(pack).canaries)


def _read_committed_canaries(pack: str, commit: str, directory: str) -> CanaryCorpus:
	prefix = directory.encode("utf-8") + b"/"
	listing = _git_bytes(["ls-tree", "-rz", commit, "--", directory], subject="committed canaries")
	objects = []
	for entry in listing.split(b"\0"):
		if not entry:
			continue
		header, separator, path = entry.partition(b"\t")
		if not separator or not path.startswith(prefix):
			raise KernelError(f"malformed Git tree entry for {pack} canaries")
		leaf = path[len(prefix) :]
		if b"/" in leaf or not leaf.endswith(b".json"):
			continue
		mode, kind, oid = header.split()
		if kind != b"blob" or mode not in (b"100644", b"100755"):
			raise KernelError(f"canary descriptor must be a regular file: {path!r}")
		objects.append((path, oid))
	if not objects:
		raise KernelError(f"no committed canary descriptors for {pack}")
	data = b"".join(oid + b"\n" for _, oid in objects)
	archive = io.BytesIO(_git_bytes(["cat-file", "--batch"], data=data, subject="committed canaries"))
	corpus = CanaryCorpus()
	for path, oid in objects:
		header = archive.readline().split()
		if len(header) != 3 or header[:2] != [oid, b"blob"] or not header[2].isdigit():
			raise KernelError(f"cannot read committed canary descriptor {path!r}")
		size = int(header[2])
		content = archive.read(size)
		if len(content) != size or archive.read(1) != b"\n":
			raise KernelError(f"truncated committed canary descriptor {path!r}")
		try:
			entry = json.loads(content, object_pairs_hook=reject_duplicate_matrix_keys)
			corpus.add(_canary_from_mapping(entry, path.decode("utf-8")))
		except (KernelError, UnicodeError, json.JSONDecodeError) as exc:
			raise KernelError(f"invalid committed canary descriptor {path!r}: {exc}") from exc
	if archive.read(1):
		raise KernelError(f"unexpected committed canary data for {pack}")
	return corpus


def _run_canary_worker(
	pack: str,
	packs: tuple[str, ...],
	tier: Tier,
	seed: int,
	timeout_s: float,
	*,
	corpus: CanaryCorpus | None = None,
) -> KillMatrix:
	arguments = ["_canaries", "--canary-pack", pack, "--tier", tier.value, "--seed", str(seed)]
	for base_pack in packs:
		arguments.extend(["--pack", base_pack])
	with ExitStack() as files:
		if corpus is not None:
			directory = files.enter_context(tempfile.TemporaryDirectory(prefix="verify-pinned-corpus-"))
			path = Path(directory) / "descriptors.json"
			_write_text(path, _compact_json([asdict(case) for case in corpus.canaries()]))
			arguments.extend(["--corpus-json", str(path)])
		matrix_json = _canary_worker_output(arguments, timeout_s, worker="canary", artifact="kill matrix")
	return KillMatrix.from_json(matrix_json)


def _canary_errors(
	packs: tuple[str, ...], tier: Tier, seed: int, *, budget_s: float | None, timeout_s: float | None,
	commit: str | None = None,
) -> tuple[str, ...]:
	errors = []
	timeout = _timeout_for(budget_s, timeout_s)
	project = _PROJECT.get()
	for pack in packs:
		try:
			pinned = project is not None or pack.startswith("verify.packs.")
			if project is not None:
				corpus = committed_canaries(project, pack)
				expected = {(case.case_id, law_id) for case in corpus.canaries() for law_id in case.law_ids}
				matrix = _run_canary_worker(pack, packs, tier, seed, timeout, corpus=corpus)
			elif pinned:
				if commit is None:
					commit = _judge_commit()
				expected = _committed_canary_inventory(pack, commit)
				matrix = _run_canary_worker(pack, packs, tier, seed, timeout)
			else:
				expected = _canary_inventory(pack, timeout)
				if not expected:
					continue
				matrix = _run_canary_worker(pack, packs, tier, seed, timeout)
			missing = sorted(expected - matrix.keys())
			extra = sorted(matrix.keys() - expected)
			if missing or extra:
				raise KernelError(f"canary worker returned an incomplete kill matrix: missing cells {missing}, extra cells {extra}")
			if pinned:
				incomplete = sorted((key, state) for key, state in matrix.items() if state not in ("killed", "survived"))
				if incomplete:
					raise KernelError(f"canary worker returned nonterminal or invalid observations: {incomplete}")
			assert_all_killed(matrix)
		except Exception as exc:
			errors.append(f"canary verification failed for {pack}: {exc}")
	return tuple(errors)


def _judge_manifest(project: Project | None, rev: str | None = None) -> Manifest:
	if project is None:
		return manifest_from_worktree(REPO_ROOT) if rev is None else manifest_from_git(REPO_ROOT, rev)
	host = manifest_from_worktree(project.root, project.inventory)
	for path, (mode, _) in host.entries.items():
		location = project.root / path
		if mode == "120000" or location.resolve() != location:
			raise KernelError(f"portable judge inventory does not support symlinked files: {path}")
	verifier = manifest_from_worktree(VERIFY_DIR, _PORTABLE_VERIFIER_FILES)
	return Manifest({
		**{f"project/{path}": entry for path, entry in host.entries.items()},
		**{f"verifier/{path}": entry for path, entry in verifier.entries.items()},
	})


def _manifest_digest_or_error(manifest_digest: str | None) -> tuple[str | None, tuple[str, ...]]:
	try:
		project = _PROJECT.get()
		manifest = _judge_manifest(project)
		if manifest_digest is not None:
			verify_manifest(manifest_digest, manifest)
		if project is not None:
			committed = manifest_from_git(project.root, project.commit, project.pinned_inputs)
			actual = manifest_from_worktree(project.root, project.pinned_inputs)
			if committed.entries != actual.entries:
				raise KernelError("project descriptor, fixtures or canaries differ from their committed versions")
		return manifest.digest, ()
	except KernelError as exc:
		return None, (str(exc),)


def _isolated_offline_workers(
	packs: tuple[str, ...],
	tier: Tier,
	*,
	candidate_packs: tuple[str, ...],
	budget_s: float | None,
	timeout_s: float | None,
) -> bool:
	if _PROJECT.get() is not None or candidate_packs or budget_s is not None or timeout_s is not None or not packs:
		return False
	erpnext_offline = tier is Tier.EDIT and not os.environ.get("KHITMEE_VERIFY_BENCH_SITE")
	return all(
		pack in _ALWAYS_OFFLINE_PACKS or (erpnext_offline and pack == "verify.packs.erpnext")
		for pack in packs
	)


def run_verification(
	*,
	packs: tuple[str, ...] = (),
	tier: Tier,
	candidate_packs: tuple[str, ...] = (),
	candidate_label: str | None = None,
	manifest_digest: str | None = None,
	seed: int = 0,
	budget_s: float | None = None,
	timeout_s: float | None = None,
	serial: bool = False,
	repository: str | None = None,
	run_id: str | None = None,
	pr: int | None = None,
	integration_tree: str | None = None,
	tooling_digest: str | None = None,
	contract_revision: int | None = None,
	contract_digest: str | None = None,
	obligation: str | None = None,
	review_identity: str | None = None,
	parent_pins: tuple[str, ...] = (),
	project: Project | None = None,
) -> tuple[RunVerdict, float]:
	"""Run the launcher subprocesses, with optional serial scheduling for offline packs."""
	with _project_scope(project):
		start = time.monotonic()
		tier = Tier(tier)
		if project is not None and not packs:
			packs = tuple(project.packs)
		label = candidate_label if candidate_label is not None else (f"pr{pr}" if pr is not None else "candidate")
		_validate_candidate_label(label)
		kernel_errors: list[str] = []
		required_ids: tuple[str, ...] = ()
		base_results: tuple[LawResult, ...] = ()
		candidate_results: list[LawResult] = []

		actual_manifest_digest, manifest_errors = _manifest_digest_or_error(manifest_digest)
		kernel_errors.extend(manifest_errors)
		if not kernel_errors:
			with (
				tempfile.TemporaryDirectory(prefix="verify-committed-fixtures-") as fixture_directory,
				ExitStack() as workers,
			):
				fixtures_dir = Path(fixture_directory)
				try:
					pinned_ids = _pinned_law_ids(packs, tier)
					commit = _judge_commit()
					_materialize_committed_fixtures(fixtures_dir, commit=commit)
					load_fixtures(fixtures_dir, decode_types=False)
				except KernelError as exc:
					kernel_errors.append(str(exc))

				if not kernel_errors:
					canary_errors = partial(_canary_errors, packs, tier, seed, budget_s=budget_s, timeout_s=timeout_s, commit=commit)
					if _isolated_offline_workers(
						packs, tier, candidate_packs=candidate_packs, budget_s=budget_s, timeout_s=timeout_s,
					):
						workers.callback(_ISOLATE_WORKER_STORAGE.reset, _ISOLATE_WORKER_STORAGE.set(True))
						process_cpu_count = getattr(os, "process_cpu_count", os.cpu_count)
						if not serial and (process_cpu_count() or 1) > 1:
							# Each supervisor still waits for its own independent worker artifacts.
							supervisor = workers.enter_context(ThreadPoolExecutor(max_workers=1))
							canary_errors = supervisor.submit(copy_context().run, canary_errors).result
					required_ids, base_law_ids, base_results = _run_base_judge(
						packs,
						tier,
						seed=seed,
						budget_s=budget_s,
						timeout_s=timeout_s,
						fixtures_dir=fixtures_dir,
						pinned_ids=pinned_ids,
					)
					for pack in candidate_packs:
						candidate_results.extend(
							_run_candidate_pack(
								pack,
								label,
								base_law_ids,
								tier,
								seed=seed,
								budget_s=budget_s,
								timeout_s=timeout_s,
								fixtures_dir=fixtures_dir,
							)
						)
					seen_candidates: set[str] = set()
					duplicates = sorted(
						result.law_id
						for result in candidate_results
						if result.law_id in seen_candidates or seen_candidates.add(result.law_id)
					)
					if duplicates:
						kernel_errors.append(f"duplicate candidate result ids: {', '.join(duplicates)}")
					kernel_errors.extend(canary_errors())

		binding = Binding(
			repository=repository,
			run_id=run_id,
			pr=pr,
			integration_tree=integration_tree,
			tooling_digest=tooling_digest,
			judge_manifest_digest=manifest_digest or actual_manifest_digest,
			contract_revision=contract_revision,
			contract_digest=contract_digest,
			obligation=obligation,
			review_identity=review_identity,
			parent_pins=tuple(parent_pins),
		)
		verdict = aggregate(
			required_ids,
			base_results,
			tier=tier,
			binding=binding,
			candidate_results=tuple(candidate_results),
			kernel_errors=tuple(kernel_errors),
		)
		return verdict, time.monotonic() - start


def replay_law(
	*,
	pack: str,
	law_id: str,
	tier: Tier,
	seed: int = 0,
	budget_s: float | None = None,
	project: Project | None = None,
) -> tuple[RunVerdict, float]:
	"""Replay one base law, isolating portable project imports in a worker."""
	start = time.monotonic()
	tier = Tier(tier)
	if project is not None:
		return _replay_project_law(project, pack, law_id, tier, seed, budget_s), time.monotonic() - start
	registry = Registry()
	registry.load_pack(pack)
	spec = registry.get(law_id)
	if spec.world is None:
		raise KernelError(f"missing world for law {law_id!r}")
	world_factory = registry.world(spec.world)
	with tempfile.TemporaryDirectory(prefix="verify-committed-fixtures-") as fixture_directory:
		fixtures_dir = Path(fixture_directory)
		_materialize_committed_fixtures(fixtures_dir)
		result = run_law(
			spec,
			world_factory,
			tier=tier,
			pack=pack,
			seed=seed,
			budget_s=budget_s,
			fixtures=load_fixtures(fixtures_dir, law_ids={law_id}),
		)
	verdict = aggregate((law_id,), (_with_evidence(result),), tier=tier)
	return verdict, time.monotonic() - start


def _replay_project_law(
	project: Project, pack: str, law_id: str, tier: Tier, seed: int, budget_s: float | None,
) -> RunVerdict:
	project.pack(pack)
	with _project_scope(project), tempfile.TemporaryDirectory(prefix="verify-replay-") as directory:
		digest, errors = _manifest_digest_or_error(None)
		if errors:
			raise KernelError("; ".join(errors))
		root = Path(directory)
		fixtures = root / "fixtures"
		_materialize_committed_fixtures(fixtures, commit=project.commit)
		out_path = root / "verdict.json"
		arguments = [
			"_judge", "--pack", pack, "--tier", tier.value, "--seed", str(seed),
			"--fixtures", str(fixtures), "--out", str(out_path), "--replay-law", law_id,
		]
		_set_worker_replay_project(arguments)
		if budget_s is not None:
			arguments.extend(["--budget-s", str(budget_s)])
		outcome = _run_verify_process(arguments, _timeout_for(budget_s, None))
		if outcome.timed_out or outcome.returncode != 0:
			raise KernelError(_worker_detail("replay", outcome))
		verdict = _read_verdict(out_path)
		if verdict is None or verdict.required_ids != (law_id,):
			raise KernelError("replay worker did not return a verdict for the requested law")
		if error := _worker_completion_error(verdict, tier):
			raise KernelError(error)
		return replace(verdict, binding=Binding(judge_manifest_digest=digest))


def load_registry_for_packs(packs: tuple[str, ...]) -> Registry:
	registry = Registry()
	for pack in packs:
		_load_worker_pack(registry, pack)
	return registry


def _read_report_input(verdict_path: str) -> str:
	try:
		return Path(verdict_path).read_text(encoding="utf-8")
	except OSError as exc:
		raise KernelError(f"cannot read verdict {verdict_path}: {exc}") from exc


def report_main(args) -> int:
	"""Render report metadata in the portable project's import process."""
	verdict = verdict_from_json(_read_report_input(args.verdict))
	report = build_report(verdict, load_registry_for_packs(tuple(args.pack)), assumptions=tuple(args.assumption))
	_write_text(Path(args.out), report.to_markdown())
	return 0


def report_markdown(
	verdict_path: str, packs: tuple[str, ...], assumptions: tuple[str, ...], *, project: Project | None = None,
) -> str:
	text = _read_report_input(verdict_path)
	verdict = verdict_from_json(text)
	judge_digest = verdict.binding.judge_manifest_digest
	if judge_digest is not None:
		verify_manifest(judge_digest, _judge_manifest(project))
	else:
		assumptions = (*assumptions, "The verdict lacks a judge manifest. Law descriptions come from the current checkout.")
	if project is not None:
		return _project_report(project, text, packs or tuple(project.packs), assumptions)
	report = build_report(verdict, load_registry_for_packs(packs), assumptions=assumptions)
	return report.to_markdown()


def _project_report(project: Project, text: str, packs: tuple[str, ...], assumptions: tuple[str, ...]) -> str:
	for pack in packs:
		project.pack(pack)
	with _project_scope(project), tempfile.TemporaryDirectory(prefix="verify-report-") as directory:
		verdict_path = Path(directory) / "verdict.json"
		out_path = Path(directory) / "report.md"
		_write_text(verdict_path, text)
		arguments = ["_report", "--verdict", str(verdict_path), "--out", str(out_path)]
		for pack in packs:
			arguments.extend(["--pack", pack])
		for assumption in assumptions:
			arguments.append(f"--assumption={assumption}")
		outcome = _run_verify_process(arguments, DEFAULT_TIMEOUT_S)
		if outcome.timed_out or outcome.returncode != 0:
			raise KernelError(_worker_detail("report", outcome))
		try:
			return out_path.read_text(encoding="utf-8")
		except (OSError, UnicodeError) as exc:
			raise KernelError(f"cannot read portable report worker output: {exc}") from exc


def manifest_digest(rev: str | None = None, *, project: Project | None = None) -> str:
	if project is not None and rev is not None:
		raise KernelError("portable manifests describe the selected checkout; use that checkout's project descriptor")
	return _judge_manifest(project, rev).digest


def _unqualified_law_id(law_id: str) -> str:
	"""Strip a candidate worker namespace (``candidate:<label>/``) from a law id.

	Candidate law ids are run unqualified inside their worker and cannot collide
	with base ids, so the committed fixture must use the unqualified id to be
	replayed on the next run.
	"""
	if law_id.startswith(CANDIDATE_NAMESPACE_PREFIX):
		_namespace, separator, local_id = law_id.partition("/")
		if separator and local_id:
			return local_id
	return law_id


def save_proposed_fixtures(directory: str, verdict: RunVerdict) -> tuple:
	"""Save fixture proposals embedded in failing results' detail JSON."""
	saved = []
	for result in (*verdict.results, *verdict.candidate_results):
		if result.outcome is not Outcome.FAIL or not result.detail:
			continue
		try:
			payload = json.loads(result.detail)
		except json.JSONDecodeError:
			continue
		if not isinstance(payload, dict) or not isinstance(payload.get("law_id"), str) or not isinstance(payload.get("drawn"), list):
			continue
		version = payload.get("law_version", 1)
		if not isinstance(version, int) or isinstance(version, bool):
			version = 1
		saved.append(
			save_fixture(
				directory,
				_unqualified_law_id(payload["law_id"]),
				version,
				tuple(payload["drawn"]),
				note="proposed by verify run",
				encoded=True,
			)
		)
	return tuple(saved)


if __name__ == "__main__":
	raise SystemExit(_canaries_main())
