"""Produce a PR disclosure using the base corpus and two judge revisions."""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import inspect
import json
import os
import subprocess
import sys
import sysconfig
import tempfile
from collections.abc import Mapping, Sequence
from dataclasses import asdict
from html import escape
from pathlib import Path

# The workflow runs this script from the selected judge checkout with -I.
if __name__ == "__main__":
	sys.path.insert(0, str(Path.cwd() / "tools"))

from verify.kernel.canaries import Canary, CanaryCorpus, KillMatrix, corpus_from_pack, run_canaries
from verify.kernel.fixtures import load_fixtures
from verify.kernel.manifest import classify_changes, manifest_from_git, requires_rule_edit
from verify.kernel.model import KernelError, Level, Outcome, Tier
from verify.kernel.registry import Registry
from verify.kernel.runner import run_law
from verify.kernel.weakening import compare

TIER = Tier.EDIT
SEED = 0
WORKER_TIMEOUT = 120


def _git(repo: Path, *args: str) -> str:
	return subprocess.run(
		["git", *args], cwd=repo, stdin=subprocess.DEVNULL, capture_output=True,
		text=True, encoding="utf-8", check=True, timeout=60,
	).stdout.strip()


def _module_exists(name: str) -> bool:
	try:
		return importlib.util.find_spec(name) is not None
	except ModuleNotFoundError as exc:
		if exc.name and name.startswith(f"{exc.name}."):
			return False
		raise


def _base_corpus(packs: Sequence[str]) -> CanaryCorpus:
	corpus = CanaryCorpus(
		case
		for pack in packs
		if _module_exists(f"{pack}.canaries")
		for case in corpus_from_pack(pack).canaries()
	)
	if not corpus.canaries():
		raise KernelError("the base judge has no pinned canaries")
	return corpus


def _fixture_outcomes(registry: Registry, directory: Path) -> KillMatrix:
	outcomes = KillMatrix()
	if not directory.is_dir():
		return outcomes
	laws = {spec.id: spec for spec in registry.laws()}
	for fixture in load_fixtures(directory, decode_types=False):
		spec = laws.get(fixture.law_id)
		if spec is None:
			outcomes[fixture.case_id, fixture.law_id] = Outcome.MISSING.value
			continue
		state = Outcome.SKIPPED
		if TIER in spec.tiers and not (spec.needs_bench or spec.live):
			state = Outcome.ERROR
			if spec.world is not None:
				try:
					factory = registry.world(spec.world)
				except KernelError:
					pass
				else:
					state = run_law(spec, factory, tier=TIER, seed=SEED, max_examples=0, fixtures=(fixture,)).outcome
		outcomes[fixture.case_id, fixture.law_id] = state.value
	return outcomes


def _installed_roots() -> tuple[Path, ...]:
	paths = sysconfig.get_paths()
	return tuple(
		Path(paths[key]).resolve() for key in ("stdlib", "platstdlib", "purelib", "platlib") if paths.get(key)
	)


class _UnknownIdentity(Exception):
	"""A canary world's implementation cannot be pinned down."""


def _is_pack_code(obj) -> bool:
	"""True for code under review (anything outside the stdlib and installed packages)."""
	try:
		source_file = inspect.getsourcefile(obj)
	except TypeError:
		return False  # builtins
	if source_file is None:
		return False
	path = Path(source_file).resolve()
	return not any(path.is_relative_to(root) for root in _installed_roots())


def _code_objects(obj):
	if inspect.isclass(obj):
		for value in vars(obj).values():
			if isinstance(value, (staticmethod, classmethod)):
				value = value.__func__
			if isinstance(value, property):
				yield from (accessor.__code__ for accessor in (value.fget, value.fset, value.fdel) if accessor)
			elif inspect.isfunction(value):
				yield value.__code__
	elif inspect.isfunction(obj):
		yield obj.__code__


def _nested_names(code) -> set[str]:
	names = set(code.co_names)
	for constant in code.co_consts:
		if inspect.iscode(constant):
			names |= _nested_names(constant)
	return names


def _bound_values(factory) -> list[str]:
	values = []
	for value in (*(factory.__defaults__ or ()), *(factory.__kwdefaults__ or {}).values()):
		values.append(repr(value))
	for cell in factory.__closure__ or ():
		try:
			values.append(repr(cell.cell_contents))
		except ValueError:
			values.append("<empty cell>")
	return values


def _world_identity(factory) -> list[str]:
	"""Source text that determines what a canary factory builds.

	Factories are often thin wrappers (``lambda variant=variant: World(variant)``
	in a pack's __init__), so the factory's own file says nothing about the
	defect. The identity is the factory's source and bound values, the source of
	every repo-defined class in the built world's MRO, and, transitively, the
	repo-defined functions and classes their code refers to by global name. Law
	modules are not reached unless the world calls into them. Any repo object
	whose source cannot be read makes the identity unknown (incomparable).
	"""
	if not inspect.isfunction(factory) and not inspect.isclass(factory):
		raise _UnknownIdentity(f"unsupported factory type {type(factory).__name__}")
	parts = [inspect.getsource(factory)]
	if inspect.isfunction(factory):
		parts.extend(_bound_values(factory))
	world = factory()
	pending = [factory, *(cls for cls in type(world).__mro__ if _is_pack_code(cls))]
	seen: set[int] = set()
	while pending:
		obj = pending.pop()
		if id(obj) in seen:
			continue
		seen.add(id(obj))
		if obj is not factory:
			parts.append(f"{obj.__module__}.{obj.__qualname__}\0{inspect.getsource(obj)}")
		module_globals = vars(inspect.getmodule(obj) or object())
		for code in _code_objects(obj):
			for name in sorted(_nested_names(code)):
				target = module_globals.get(name)
				if (inspect.isfunction(target) or inspect.isclass(target)) and _is_pack_code(target):
					pending.append(target)
	return parts


def _canary_world_digest(registry: Registry, world_name: str) -> str | None:
	try:
		parts = _world_identity(registry.world(world_name))
	except Exception:  # any failure means the identity is unknown: incomparable
		return None
	digest = hashlib.sha256()
	for part in parts:
		digest.update(part.encode("utf-8") + b"\0\0")
	return digest.hexdigest()


def _judge(packs: Sequence[str], corpus: CanaryCorpus, fixtures: Path) -> dict:
	registry = Registry()
	for pack in packs:
		if _module_exists(pack):
			registry.load_pack(pack)
	laws = registry.laws()
	return {
		"canary_worlds": {case.case_id: _canary_world_digest(registry, case.world) for case in corpus.canaries()},
		"canaries": run_canaries(corpus, registry, tier=TIER, seed=SEED).to_json(),
		"fixtures": _fixture_outcomes(registry, fixtures).to_json(),
		"obligations": {spec.id: sorted(spec.required_classes) for spec in laws},
		"levels": {spec.id: spec.max_level.value for spec in laws},
		"tiers": {spec.id: sorted(tier.value for tier in spec.tiers) for spec in laws},
	}


def _worker(fixtures: Path, output: Path) -> None:
	data = json.load(sys.stdin)
	corpus = CanaryCorpus(Canary(**case) for case in data["canaries"])
	output.write_text(json.dumps(_judge(data["packs"], corpus, fixtures)), encoding="utf-8")


def _candidate_judge(repo: Path, head: str, packs: Sequence[str], corpus: CanaryCorpus, fixtures: Path) -> dict:
	data = json.dumps({"packs": packs, "canaries": [asdict(case) for case in corpus.canaries()]})
	with tempfile.TemporaryDirectory(prefix="verify-weakening-") as directory:
		worktree = Path(directory) / "head"
		output = Path(directory) / "matrix.json"
		_git(repo, "worktree", "add", "--detach", str(worktree), head)
		try:
			result = subprocess.run(
				[sys.executable, "-IB", str(Path(__file__).resolve()), "_judge", str(fixtures), str(output)],
				cwd=worktree, input=data,
				stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True, encoding="utf-8",
				errors="replace", timeout=WORKER_TIMEOUT, check=False,
			)
			if result.returncode:
				detail = result.stderr.strip().splitlines()[-1:] or ["no diagnostic"]
				raise KernelError(f"candidate worker exited {result.returncode}: {detail[0][:300]!r}")
			return json.loads(output.read_text(encoding="utf-8"))
		finally:
			_git(repo, "worktree", "remove", "--force", str(worktree))


def _code(value: str) -> str:
	escaped = escape(value).replace("|", "&#124;").replace("\n", "&#10;")
	return f"<code>{escaped}</code>"


def _matrix_table(
	title: str,
	base: Mapping[tuple[str, str], str],
	head: Mapping[tuple[str, str], str],
	*,
	world_evidence: Mapping[tuple[str, str], tuple[str, str, str]] | None = None,
) -> str:
	if not base and not head:
		return f"\n## {title}\n\nNo cases.\n"
	columns = ("Case", "Law", "Base", "Candidate")
	if world_evidence is not None:
		columns += ("Base world SHA-256", "Candidate world SHA-256", "Comparison")
	lines = [f"\n## {title}\n", "| " + " | ".join(columns) + " |", "|" + " --- |" * len(columns)]
	for key in sorted(base.keys() | head.keys()):
		case_id, law_id = key
		values = (case_id, law_id, base.get(key, "missing"), head.get(key, "missing"))
		if world_evidence is not None:
			values += world_evidence[key]
		lines.append("| " + " | ".join(map(_code, values)) + " |")
	return "\n".join(lines) + "\n"


def _removed_tier_memberships(base_tiers: dict, head_tiers: dict) -> dict[str, list[str]]:
	"""Tiers in which a base law is no longer required by the candidate.

	Narrowing a law's tiers (for example dropping PR) removes it from those tiers'
	required inventories even when its canaries, coverage and level are unchanged,
	so it is a weakening the owner must see.
	"""
	removed = {}
	for law_id, tiers in base_tiers.items():
		lost = sorted(set(tiers) - set(head_tiers.get(law_id, ())))
		if lost:
			removed[law_id] = lost
	return removed


def _removed_tiers_table(removed: dict[str, list[str]]) -> str:
	if not removed:
		return ""
	rows = "".join(f"| {_code(law_id)} | {', '.join(tiers)} |\n" for law_id, tiers in sorted(removed.items()))
	return "\n### Removed tier obligations\n\n| Law | No longer required in |\n|---|---|\n" + rows


def _render(base: dict, head: dict) -> str:
	base_canaries = KillMatrix.from_json(base["canaries"])
	head_canaries = KillMatrix.from_json(head["canaries"])
	base_worlds = base["canary_worlds"]
	head_worlds = head["canary_worlds"]
	world_evidence = {}
	incomparable = set()
	for key in base_canaries.keys() | head_canaries.keys():
		base_digest = base_worlds.get(key[0])
		head_digest = head_worlds.get(key[0])
		comparison = "comparable"
		if not base_digest or base_digest != head_digest:
			comparison = "incomparable"
			incomparable.add(key)
		world_evidence[key] = (base_digest or "unavailable", head_digest or "unavailable", comparison)
	report = compare(
		{key: state for key, state in base_canaries.items() if key not in incomparable},
		{key: state for key, state in head_canaries.items() if key not in incomparable},
		{key: frozenset(value) for key, value in base["obligations"].items()},
		{key: frozenset(value) for key, value in head["obligations"].items()},
		{key: Level(value) for key, value in base["levels"].items()},
		{key: Level(value) for key, value in head["levels"].items()},
	)
	base_fixtures = KillMatrix.from_json(base["fixtures"])
	head_fixtures = KillMatrix.from_json(head["fixtures"])
	completed = {Outcome.PASS.value, Outcome.FAIL.value}
	fixture_issues = any(
		base_fixtures.get(key) not in completed
		or head_fixtures.get(key) not in completed
		or (base_fixtures[key] == Outcome.PASS.value and head_fixtures[key] != Outcome.PASS.value)
		for key in base_fixtures.keys() | head_fixtures.keys()
	)
	removed_tiers = _removed_tier_memberships(base.get("tiers", {}), head.get("tiers", {}))
	markdown = report.to_markdown()
	if report.is_clean and (incomparable or fixture_issues or removed_tiers):
		markdown = markdown.replace("Status: clean\n", "Status: weakened\n", 1)
	return (
		markdown
		+ _removed_tiers_table(removed_tiers)
		+ _matrix_table("Canary kill matrix", base_canaries, head_canaries, world_evidence=world_evidence)
		+ _matrix_table("Regression fixture outcomes", base_fixtures, head_fixtures)
	)


def main(argv: Sequence[str] | None = None) -> int:
	"""Run from the detached base checkout and write the report for owner review."""
	parser = argparse.ArgumentParser(prog="weakening-ci")
	parser.add_argument("--head", required=True)
	parser.add_argument("--out", type=Path, required=True)
	args = parser.parse_args(argv)
	repo = Path.cwd()
	try:
		base = _git(repo, "rev-parse", "HEAD")
		head = _git(repo, "rev-parse", "--verify", "--end-of-options", f"{args.head}^{{commit}}")
		merge_base = _git(repo, "merge-base", base, head)
		base_manifest = manifest_from_git(repo, merge_base)
		head_manifest = manifest_from_git(repo, head)
		paths = requires_rule_edit(classify_changes(base_manifest, head_manifest))
		if not paths:
			print("weakening: n/a")
			return 0
		pack_root = repo / "tools/verify/packs"
		packs = [
			f"verify.packs.{path.name}"
			for path in sorted(pack_root.iterdir())
			if (path / "__init__.py").is_file()
		]
		corpus = _base_corpus(packs)
		fixtures = repo / "tools/verify/fixtures"
		base_result = _judge(packs, corpus, fixtures)
		head_result = _candidate_judge(repo, head, packs, corpus, fixtures)
		body = _render(base_result, head_result)
		digest = hashlib.sha256(body.encode("utf-8")).hexdigest()
		report = body + (
			f"\n## Revisions and log entry\n\n- Base `{base}`\n- Candidate `{head}`\n"
			f"- `report_sha256` `{digest}`\n- Judge-side paths {_code(json.dumps(paths))}\n"
			"\nThis PR job executes candidate code. Treat the matrix as a disclosure for owner review.\n"
		)
		args.out.write_text(report, encoding="utf-8", newline="\n")
		if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
			with Path(summary).open("a", encoding="utf-8", newline="\n") as handle:
				handle.write(report)
		print("weakening: report produced")
		return 0
	except (KernelError, OSError, subprocess.SubprocessError, ValueError, KeyError, TypeError) as exc:
		detail = " ".join(str(exc).splitlines())
		print(f"weakening: could not produce report: {detail}")
		return 1


if __name__ == "__main__":
	if sys.argv[1:2] == ["_judge"]:
		_worker(Path(sys.argv[2]), Path(sys.argv[3]))
	else:
		raise SystemExit(main())
