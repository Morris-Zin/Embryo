"""Command-line interface for the verification kernel."""

from __future__ import annotations

import argparse
import importlib
import json
import sys
from pathlib import Path
from typing import Any

from verify.kernel.canaries import reject_duplicate_matrix_keys
from verify.kernel.model import ExitCode, KernelError, Level, Tier, Verdict
from verify.kernel.verdict import failure_text, one_line
from verify.kernel.weakening import append_log, compare
from verify.launcher import (
	candidate_main,
	judge_main,
	manifest_digest,
	replay_law,
	report_main,
	report_markdown,
	run_verification,
	save_proposed_fixtures,
)
from verify.project import load_project


def _emit_verdict(verdict, duration_s: float) -> int:
	print(one_line(verdict, duration_s))
	if verdict.verdict is not Verdict.PASS:
		text = failure_text(verdict)
		if text:
			print(text)
	return int(verdict.exit)


def _write_json(path: str, text: str) -> None:
	try:
		output = Path(path)
		output.parent.mkdir(parents=True, exist_ok=True)
		output.write_text(text, encoding="utf-8", newline="\n")
	except OSError as exc:
		raise KernelError(f"cannot write JSON output {path}: {exc}") from exc


def _cmd_run(args) -> int:
	project = load_project(args.project) if args.project is not None else None
	verdict, duration = run_verification(
		packs=tuple(args.pack),
		tier=Tier(args.tier),
		candidate_packs=tuple(args.candidate_pack),
		candidate_label=args.candidate_label,
		manifest_digest=args.manifest_digest,
		seed=args.seed,
		budget_s=args.budget_s,
		timeout_s=args.timeout_s,
		serial=args.serial,
		repository=args.repo,
		run_id=args.run_id,
		pr=args.pr,
		integration_tree=args.integration_tree,
		tooling_digest=args.tooling_digest,
		contract_revision=args.contract_revision,
		contract_digest=args.contract_digest,
		obligation=args.obligation,
		review_identity=args.review_identity,
		parent_pins=tuple(args.parent_pin),
		project=project,
	)
	if args.json:
		from verify.kernel.verdict import to_json

		_write_json(args.json, to_json(verdict))
	exit_code = _emit_verdict(verdict, duration)
	if args.propose_fixtures:
		try:
			save_proposed_fixtures(args.propose_fixtures, verdict)
		except KernelError as exc:
			print(f"verify: kernel error: {exc}", file=sys.stderr)
			return 3
	return exit_code


def _cmd_replay(args) -> int:
	project = load_project(args.project) if args.project is not None else None
	verdict, duration = replay_law(
		pack=args.pack,
		law_id=args.law,
		tier=Tier(args.tier),
		seed=args.seed,
		budget_s=args.budget_s,
		project=project,
	)
	return _emit_verdict(verdict, duration)


def _cmd_report(args) -> int:
	project = load_project(args.project) if args.project is not None else None
	print(report_markdown(args.verdict, tuple(args.pack), tuple(args.assumption), project=project), end="")
	return 0


def _cmd_manifest(args) -> int:
	project = load_project(args.project) if args.project is not None else None
	print(manifest_digest(args.rev, project=project))
	return 0


def _read_json(path: str, *, matrix: bool = False) -> Any:
	try:
		return json.loads(
			Path(path).read_text(encoding="utf-8"),
			object_pairs_hook=reject_duplicate_matrix_keys if matrix else None,
		)
	except OSError as exc:
		raise KernelError(f"cannot read JSON input {path}: {exc}") from exc
	except json.JSONDecodeError as exc:
		raise KernelError(f"invalid JSON in {path}: {exc}") from exc


def _decode_cell_key(value: Any) -> tuple[str, str] | None:
	if isinstance(value, (list, tuple)) and len(value) == 2 and all(isinstance(part, str) for part in value):
		return value[0], value[1]
	if not isinstance(value, str):
		return None
	try:
		decoded = json.loads(value)
	except json.JSONDecodeError:
		decoded = None
	if isinstance(decoded, list) and len(decoded) == 2 and all(isinstance(part, str) for part in decoded):
		return decoded[0], decoded[1]
	for separator in ("/", "\t"):
		if separator in value:
			case_id, law_id = value.split(separator, 1)
			if case_id and law_id:
				return case_id, law_id
	return None


def _matrix_state(value: Any) -> str | None:
	if isinstance(value, str):
		return value
	if isinstance(value, dict) and isinstance(value.get("state"), str):
		return value["state"]
	return None


def _merge_matrix(target: dict[tuple[str, str], str], key: tuple[str, str] | None, state: str | None) -> bool:
	if key is None or state is None:
		return False
	if key in target:
		raise KernelError(f"duplicate kill matrix cell {key!r}")
	target[key] = state
	return True


def _parse_matrix_data(data: Any) -> dict[tuple[str, str], str]:
	if isinstance(data, dict) and len(data) == 1 and next(iter(data), None) in {"cells", "matrix", "kill_matrix"}:
		return _parse_matrix_data(next(iter(data.values())))

	matrix: dict[tuple[str, str], str] = {}
	if isinstance(data, dict):
		for raw_key, raw_value in data.items():
			if isinstance(raw_value, dict) and "state" not in raw_value:
				for law_id, state in raw_value.items():
					if not isinstance(law_id, str) or not _merge_matrix(matrix, (str(raw_key), law_id), _matrix_state(state)):
						raise KernelError("kill matrix nested entries must map law ids to string states")
				continue
			key = _decode_cell_key(raw_key)
			if not _merge_matrix(matrix, key, _matrix_state(raw_value)):
				raise KernelError("kill matrix keys must be (case_id, law_id) pairs with string states")
		return matrix

	if isinstance(data, list):
		for item in data:
			if isinstance(item, dict):
				case_id = item.get("case_id", item.get("case"))
				law_id = item.get("law_id", item.get("law"))
				state = item.get("state", item.get("cell", item.get("result")))
				key = (case_id, law_id) if isinstance(case_id, str) and isinstance(law_id, str) else None
			elif isinstance(item, (list, tuple)) and len(item) == 2:
				key = _decode_cell_key(item[0])
				state = item[1]
			elif isinstance(item, (list, tuple)) and len(item) == 3:
				key = _decode_cell_key(item[:2])
				state = item[2]
			else:
				key = None
				state = None
			if not _merge_matrix(matrix, key, _matrix_state(state)):
				raise KernelError("kill matrix entries must contain case_id, law_id and state")
		return matrix
	raise KernelError("kill matrix must be a JSON object or list")


def _load_matrix(path: str) -> dict[tuple[str, str], str]:
	return _parse_matrix_data(_read_json(path, matrix=True))


def _load_obligations(path: str | None) -> dict[str, frozenset[str]]:
	if path is None:
		return {}
	data = _read_json(path)
	if isinstance(data, dict) and set(data) == {"obligations"}:
		data = data["obligations"]
	result = {}
	if isinstance(data, dict):
		for law_id, classes in data.items():
			if not isinstance(law_id, str) or not isinstance(classes, list) or not all(isinstance(item, str) for item in classes):
				raise KernelError("coverage obligations must map law ids to lists of classes")
			result[law_id] = frozenset(classes)
		return result
	if isinstance(data, list):
		for item in data:
			if not isinstance(item, dict) or not isinstance(item.get("law_id"), str):
				raise KernelError("coverage obligation entries require a law_id")
			classes = item.get("required_classes", item.get("classes"))
			if not isinstance(classes, list) or not all(isinstance(cls, str) for cls in classes):
				raise KernelError("coverage obligation entries require string classes")
			result[item["law_id"]] = frozenset(classes)
		return result
	raise KernelError("coverage obligations must be a JSON object or list")


def _load_levels(path: str | None) -> dict[str, Level]:
	if path is None:
		return {}
	data = _read_json(path)
	if isinstance(data, dict) and set(data) == {"levels"}:
		data = data["levels"]
	if not isinstance(data, dict):
		raise KernelError("levels must be a JSON object mapping law ids to level names")
	result = {}
	for law_id, level in data.items():
		if not isinstance(law_id, str) or not isinstance(level, str):
			raise KernelError("levels must map law id strings to level strings")
		try:
			result[law_id] = Level(level)
		except ValueError as exc:
			raise KernelError(f"unknown assurance level {level!r}") from exc
	return result


def _cmd_weakening(args) -> int:
	report = compare(
		_load_matrix(args.base_matrix),
		_load_matrix(args.cand_matrix),
		_load_obligations(args.base_obligations),
		_load_obligations(args.cand_obligations),
		_load_levels(args.base_levels),
		_load_levels(args.cand_levels),
	)
	if args.json:
		_write_json(args.json, report.to_json() + "\n")
	if args.log:
		if not args.reason or not args.actor or args.pr is None:
			raise KernelError("--log requires --reason, --actor and --pr")
		append_log(args.log, report, reason=args.reason, actor=args.actor, pr=args.pr)
	print(report.to_markdown(), end="")
	if report.non_terminal_cells:
		return ExitCode.KERNEL
	return ExitCode.PASS if report.is_clean else ExitCode.FAIL


def _cmd_rule_edit(args) -> int:
	try:
		rule_edit = importlib.import_module("verify.rule_edit")
	except ModuleNotFoundError as exc:
		if exc.name == "verify.rule_edit":
			raise KernelError("verify.rule_edit is unavailable (awaiting shard S8)") from exc
		raise
	remainder = list(args.rule_edit_args)
	if remainder and remainder[0] == "--":
		remainder = remainder[1:]
	return int(rule_edit.main(remainder))


def build_parser() -> argparse.ArgumentParser:
	parser = argparse.ArgumentParser(prog="embryo-verify")
	parser.add_argument("--project", type=Path, help="tracked portable project descriptor in its Git checkout")
	subparsers = parser.add_subparsers(dest="command", required=True)

	run = subparsers.add_parser("run", help="run the trusted verification launcher")
	run.add_argument("--tier", required=True, choices=[tier.value for tier in Tier])
	run.add_argument("--pack", action="append", default=[])
	run.add_argument("--candidate-pack", action="append", default=[])
	run.add_argument("--candidate-label")
	run.add_argument("--manifest-digest")
	run.add_argument("--json")
	run.add_argument("--seed", type=int, default=0)
	run.add_argument("--budget-s", type=float)
	run.add_argument("--timeout-s", type=float)
	run.add_argument("--serial", action="store_true", help="run law and canary workers sequentially")
	run.add_argument("--propose-fixtures")
	run.add_argument("--integration-tree")
	run.add_argument("--tooling-digest")
	run.add_argument("--contract-digest")
	run.add_argument("--contract-revision", type=int)
	run.add_argument("--obligation")
	run.add_argument("--pr", type=int)
	run.add_argument("--repo")
	run.add_argument("--run-id")
	run.add_argument("--review-identity")
	run.add_argument("--parent-pin", action="append", default=[])
	run.set_defaults(func=_cmd_run)

	replay = subparsers.add_parser("replay", help="replay one law")
	replay.add_argument("--pack", required=True)
	replay.add_argument("--law", required=True)
	replay.add_argument("--seed", type=int, default=0)
	replay.add_argument("--tier", choices=[tier.value for tier in Tier], default=Tier.EDIT.value)
	replay.add_argument("--budget-s", type=float)
	replay.set_defaults(func=_cmd_replay)

	report = subparsers.add_parser("report", help="render an assurance report")
	report.add_argument("--verdict", required=True)
	report.add_argument("--pack", action="append", default=[])
	report.add_argument("--assumption", action="append", default=[])
	report.set_defaults(func=_cmd_report)

	weakening = subparsers.add_parser("weakening", help="compare base and candidate kill matrices")
	weakening.add_argument("--base-matrix", required=True)
	weakening.add_argument("--cand-matrix", "--candidate-matrix", dest="cand_matrix", required=True)
	weakening.add_argument("--base-obligations")
	weakening.add_argument("--cand-obligations", "--candidate-obligations", dest="cand_obligations")
	weakening.add_argument("--base-levels")
	weakening.add_argument("--cand-levels", "--candidate-levels", dest="cand_levels")
	weakening.add_argument("--json")
	weakening.add_argument("--strict", action="store_true", help="compatibility flag (always enabled)")
	weakening.add_argument("--log")
	weakening.add_argument("--reason")
	weakening.add_argument("--actor")
	weakening.add_argument("--pr", type=int)
	weakening.set_defaults(func=_cmd_weakening)

	manifest = subparsers.add_parser("manifest", help="print the judge inventory digest")
	manifest.add_argument("--rev")
	manifest.set_defaults(func=_cmd_manifest)

	rule_edit = subparsers.add_parser("rule-edit-check", help="check judge-side edit authorization")
	rule_edit.add_argument("rule_edit_args", nargs=argparse.REMAINDER)
	rule_edit.set_defaults(func=_cmd_rule_edit)

	judge = subparsers.add_parser("_judge", help=argparse.SUPPRESS)
	judge.add_argument("--pack", action="append", required=True)
	judge.add_argument("--tier", required=True, choices=[tier.value for tier in Tier])
	judge.add_argument("--seed", type=int, default=0)
	judge.add_argument("--budget-s", type=float)
	judge.add_argument("--fixtures", required=True)
	judge.add_argument("--out", required=True)
	judge.add_argument("--replay-law")
	judge.add_argument("--replay-project")
	judge.set_defaults(func=judge_main)

	candidate = subparsers.add_parser("_candidate", help=argparse.SUPPRESS)
	candidate.add_argument("--pack", required=True)
	candidate.add_argument("--label", required=True)
	candidate.add_argument("--base-id", action="append", default=[])
	candidate.add_argument("--tier", required=True, choices=[tier.value for tier in Tier])
	candidate.add_argument("--seed", type=int, default=0)
	candidate.add_argument("--budget-s", type=float)
	candidate.add_argument("--fixtures", required=True)
	candidate.add_argument("--out", required=True)
	candidate.add_argument("--replay-project")
	candidate.set_defaults(func=candidate_main)

	report_worker = subparsers.add_parser("_report", help=argparse.SUPPRESS)
	report_worker.add_argument("--pack", action="append", required=True)
	report_worker.add_argument("--verdict", required=True)
	report_worker.add_argument("--out", required=True)
	report_worker.add_argument("--assumption", action="append", default=[])
	report_worker.set_defaults(func=report_main)

	return parser


def main(argv: list[str] | None = None) -> int:
	parser = build_parser()
	args = parser.parse_args(argv)
	if args.command in {"run", "report"} and args.project is None and not args.pack:
		parser.error(f"{args.command} requires --pack when --project is absent")
	if args.command == "rule-edit-check" and args.project is not None:
		parser.error("rule-edit-check requires the Embryo repository adapter")
	try:
		return int(args.func(args))
	except KernelError as exc:
		print(f"verify: kernel error: {exc}", file=sys.stderr)
		return 3
	except Exception as exc:
		print(f"verify: kernel error: unexpected {exc.__class__.__name__}: {exc}", file=sys.stderr)
		return 3


if __name__ == "__main__":
	raise SystemExit(main())
