"""Produce a PR disclosure using the base corpus and two judge revisions."""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import os
import subprocess
import sys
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


def _judge(packs: Sequence[str], corpus: CanaryCorpus, fixtures: Path) -> dict:
	registry = Registry()
	for pack in packs:
		if _module_exists(pack):
			registry.load_pack(pack)
	laws = registry.laws()
	return {
		"canaries": run_canaries(corpus, registry, tier=TIER, seed=SEED).to_json(),
		"fixtures": _fixture_outcomes(registry, fixtures).to_json(),
		"obligations": {spec.id: sorted(spec.required_classes) for spec in laws},
		"levels": {spec.id: spec.max_level.value for spec in laws},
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


def _matrix_table(title: str, base: Mapping[tuple[str, str], str], head: Mapping[tuple[str, str], str]) -> str:
	if not base and not head:
		return f"\n## {title}\n\nNo cases.\n"
	lines = [f"\n## {title}\n", "| Case | Law | Base | Candidate |", "| --- | --- | --- | --- |"]
	for key in sorted(base.keys() | head.keys()):
		case_id, law_id = key
		values = (case_id, law_id, base.get(key, "missing"), head.get(key, "missing"))
		lines.append("| " + " | ".join(map(_code, values)) + " |")
	return "\n".join(lines) + "\n"


def _render(base: dict, head: dict) -> str:
	base_canaries = KillMatrix.from_json(base["canaries"])
	head_canaries = KillMatrix.from_json(head["canaries"])
	report = compare(
		base_canaries, head_canaries,
		{key: frozenset(value) for key, value in base["obligations"].items()},
		{key: frozenset(value) for key, value in head["obligations"].items()},
		{key: Level(value) for key, value in base["levels"].items()},
		{key: Level(value) for key, value in head["levels"].items()},
	)
	return (
		report.to_markdown()
		+ _matrix_table("Canary kill matrix", base_canaries, head_canaries)
		+ _matrix_table(
			"Regression fixture outcomes", KillMatrix.from_json(base["fixtures"]), KillMatrix.from_json(head["fixtures"]),
		)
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
			f"- Report digest `{digest}`\n- Judge-side paths {_code(json.dumps(paths))}\n"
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
