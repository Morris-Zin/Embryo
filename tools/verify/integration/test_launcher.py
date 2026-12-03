from __future__ import annotations

import importlib.util
import json
import os
import shlex
import shutil
import subprocess
import sys
import tempfile
import textwrap
import unittest
from dataclasses import replace
from pathlib import Path
from threading import Barrier, current_thread
from unittest.mock import patch

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from verify.kernel.model import ExitCode, Outcome, Tier
from verify.kernel.verdict import from_json as verdict_from_json
from verify.kernel.verdict import to_json as verdict_to_json

REPO_ROOT = TOOLS_DIR.parent


PASS_PACK = """
from hypothesis import strategies as st

from verify.kernel.model import LawKind


class World:
	def reset(self):
		pass

	def snapshot(self):
		return {}


def register(registry):
	registry.register_world("world", World)

	@registry.law("pass.law", LawKind.INVARIANT, world="world")
	def law(ctx):
		ctx.draw(st.integers(min_value=0, max_value=1))
		ctx.check(True)
"""

FAIL_PACK = """
from hypothesis import strategies as st

from verify.kernel.model import LawKind


class World:
	def reset(self):
		pass

	def snapshot(self):
		return {}


def register(registry):
	registry.register_world("world", World)

	@registry.law("fail.law", LawKind.INVARIANT, world="world", version=2)
	def law(ctx):
		value = ctx.draw(st.integers(min_value=0, max_value=0))
		ctx.check(value != 0, "zero is forbidden")
"""

RAISE_PACK = """
from verify.kernel.model import LawKind


class World:
	def reset(self):
		pass

	def snapshot(self):
		return {}


def register(registry):
	registry.register_world("world", World)

	@registry.law("raise.law", LawKind.INVARIANT, world="world")
	def law(ctx):
		ctx.check(True)

	raise RuntimeError("register exploded")
"""

CRASH_PACK = """
import os

from verify.kernel.model import LawKind


class World:
	def reset(self):
		pass

	def snapshot(self):
		return {}


def register(registry):
	registry.register_world("world", World)

	@registry.law("crash.law", LawKind.INVARIANT, world="world")
	def law(ctx):
		os._exit(9)
"""

COLLISION_PACK = """
from verify.kernel.model import LawKind


class CandidateWorld:
	def reset(self):
		pass

	def snapshot(self):
		return {}


def register(registry):
	registry.register_world("candidate-world", CandidateWorld)

	@registry.law("pass.law", LawKind.INVARIANT, world="candidate-world")
	def law(ctx):
		ctx.check(True)
"""

CANARY_PACK = """
from verify.kernel.model import LawKind


class World:
	def reset(self):
		pass

	def snapshot(self):
		return {{}}


class CanaryWorld(World):
	def reset(self):
{reset_body}


def register(registry):
	registry.register_world("world", World)
	registry.register_world("defective-but-passing", CanaryWorld)

	@registry.law("survive.law", LawKind.INVARIANT, world="world")
	def law(ctx):
		ctx.check(True)
"""

SURVIVING_CANARIES = """
def canaries():
	return [
		{
			"case_id": "surviving-canary",
			"law_ids": ["survive.law"],
			"world": "defective-but-passing",
			"description": "a defective world that the law wrongly accepts",
		}
	]
"""


def write_pack(root: Path, name: str, source: str) -> None:
	path = root / name
	path.mkdir(parents=True)
	(path / "__init__.py").write_text(textwrap.dedent(source).lstrip(), encoding="utf-8", newline="\n")


def write_canaries(root: Path, pack_name: str, source: str) -> None:
	path = root / pack_name / "canaries"
	path.mkdir(parents=True)
	(path / "__init__.py").write_text(textwrap.dedent(source).lstrip(), encoding="utf-8", newline="\n")


class LauncherTests(unittest.TestCase):
	def run_cli(self, args, *, env=None, cwd=REPO_ROOT):
		return subprocess.run(
			[sys.executable, "tools/verify", *args],
			cwd=cwd,
			env=env,
			stdin=subprocess.DEVNULL,
			capture_output=True,
			text=True,
			encoding="utf-8",
			errors="replace",
			timeout=30,
			check=False,
		)

	def env_with_pack(self, root: Path):
		env = os.environ.copy()
		existing = env.get("PYTHONPATH")
		env["PYTHONPATH"] = str(root) if not existing else str(root) + os.pathsep + existing
		return env

	def output(self, result) -> str:
		return result.stdout + result.stderr

	def run_canary_pack(self, *, reset_body="pass", canaries=SURVIVING_CANARIES, timeout_s=20):
		with tempfile.TemporaryDirectory() as directory:
			root = Path(directory)
			write_pack(root, "canarypack", CANARY_PACK.format(reset_body=textwrap.indent(reset_body, "\t\t")))
			write_canaries(root, "canarypack", canaries)
			return self.run_cli(
				["run", "--pack", "canarypack", "--tier", "edit", "--timeout-s", str(timeout_s)],
				env=self.env_with_pack(root),
			)

	def test_passing_temp_pack_exits_zero_and_json_round_trips(self):
		with tempfile.TemporaryDirectory() as directory:
			root = Path(directory)
			write_pack(root, "passpack", PASS_PACK)
			json_path = root / "verdict.json"
			result = self.run_cli(
				[
					"run",
					"--pack",
					"passpack",
					"--tier",
					"edit",
					"--timeout-s",
					"20",
					"--json",
					str(json_path),
				],
				env=self.env_with_pack(root),
			)

			self.assertEqual(result.returncode, 0, self.output(result))
			self.assertIn("verify: 1 laws pass", result.stdout)
			text = json_path.read_text(encoding="utf-8")
			verdict = verdict_from_json(text)
			self.assertEqual(verdict.exit, ExitCode.PASS)
			self.assertEqual(verdict.required_ids, ("pass.law",))
			self.assertEqual(verdict.results[0].outcome, Outcome.PASS)
			self.assertEqual(verdict_to_json(verdict), text)

	def test_toyledger_edit_tier_passes(self):
		result = self.run_cli(["run", "--pack", "verify.packs.toyledger", "--tier", "edit", "--serial"])

		self.assertEqual(result.returncode, 0, self.output(result))
		self.assertIn("verify: 3 laws pass", result.stdout)

	def test_failing_law_exits_one_prints_counterexample_and_proposes_fixture(self):
		with tempfile.TemporaryDirectory() as directory:
			root = Path(directory)
			write_pack(root, "passpack", PASS_PACK.replace('"world"', '"pass_world"'))
			write_pack(root, "failpack", FAIL_PACK)
			proposed = root / "proposed"
			env = self.env_with_pack(root)
			result = self.run_cli(
				[
					"run",
					"--pack",
					"passpack",
					"--pack",
					"failpack",
					"--tier",
					"pr",
					"--seed",
					"17",
					"--timeout-s",
					"20",
					"--propose-fixtures",
					str(proposed),
				],
				env=env,
			)

			self.assertEqual(result.returncode, 1, self.output(result))
			self.assertIn("fail.law (fail)", result.stdout)
			self.assertIn("  0", result.stdout)
			replay_line = next(line.strip() for line in result.stdout.splitlines() if line.strip().startswith("replay: "))
			command = shlex.split(replay_line.removeprefix("replay: "))
			self.assertEqual(
				command,
				["python", "tools/verify", "replay", "--pack", "failpack", "--tier", "pr", "--law", "fail.law", "--seed", "17"],
			)
			replay = self.run_cli(command[2:], env=env)
			self.assertEqual(replay.returncode, ExitCode.FAIL, self.output(replay))
			self.assertIn("fail.law (fail)", replay.stdout)
			self.assertIn("  0", replay.stdout)
			self.assertIn(replay_line, replay.stdout)
			fixtures = list(proposed.glob("*.json"))
			self.assertEqual(len(fixtures), 1)
			payload = json.loads(fixtures[0].read_text(encoding="utf-8"))
			self.assertEqual(payload["law_id"], "fail.law")
			self.assertEqual(payload["law_version"], 2)
			self.assertEqual(payload["drawn"], [0])

	def test_register_error_is_an_error_result_and_never_passes(self):
		with tempfile.TemporaryDirectory() as directory:
			root = Path(directory)
			write_pack(root, "raisepack", RAISE_PACK)
			json_path = root / "verdict.json"
			result = self.run_cli(
				["run", "--pack", "raisepack", "--tier", "edit", "--timeout-s", "20", "--json", str(json_path)],
				env=self.env_with_pack(root),
			)

			self.assertEqual(result.returncode, 1, self.output(result))
			verdict = verdict_from_json(json_path.read_text(encoding="utf-8"))
			self.assertEqual(verdict.results[0].law_id, "raise.law")
			self.assertIn(verdict.results[0].outcome, {Outcome.ERROR, Outcome.WORKER_DEATH})

	def test_worker_crash_is_worker_death_and_never_passes(self):
		with tempfile.TemporaryDirectory() as directory:
			root = Path(directory)
			write_pack(root, "crashpack", CRASH_PACK)
			json_path = root / "verdict.json"
			result = self.run_cli(
				["run", "--pack", "crashpack", "--tier", "edit", "--timeout-s", "20", "--json", str(json_path)],
				env=self.env_with_pack(root),
			)

			self.assertEqual(result.returncode, 1, self.output(result))
			verdict = verdict_from_json(json_path.read_text(encoding="utf-8"))
			self.assertEqual(verdict.results[0].law_id, "crash.law")
			self.assertEqual(verdict.results[0].outcome, Outcome.WORKER_DEATH)

	def test_candidate_collision_with_base_id_fails(self):
		with tempfile.TemporaryDirectory() as directory:
			root = Path(directory)
			write_pack(root, "passpack", PASS_PACK)
			write_pack(root, "collisionpack", COLLISION_PACK)
			json_path = root / "verdict.json"
			result = self.run_cli(
				[
					"run",
					"--pack",
					"passpack",
					"--candidate-pack",
					"collisionpack",
					"--tier",
					"edit",
					"--timeout-s",
					"20",
					"--json",
					str(json_path),
				],
				env=self.env_with_pack(root),
			)

			self.assertNotEqual(result.returncode, 0, self.output(result))
			verdict = verdict_from_json(json_path.read_text(encoding="utf-8"))
			self.assertEqual(len(verdict.candidate_results), 1)
			self.assertEqual(verdict.candidate_results[0].outcome, Outcome.ERROR)
			self.assertIn("collide with base", verdict.candidate_results[0].detail)

	def test_surviving_canary_exits_three(self):
		result = self.run_canary_pack()

		self.assertEqual(result.returncode, 3, self.output(result))
		self.assertIn("pinned canaries survived: surviving-canary", result.stdout)

	def test_zero_exit_during_canary_discovery_is_kernel_error(self):
		for source in (
			"import os\nos._exit(0)",
			"import os\ndef canaries():\n\tos._exit(0)",
		):
			with self.subTest(source=source):
				result = self.run_canary_pack(canaries=source)

				self.assertEqual(result.returncode, 3, self.output(result))
				self.assertIn("canary discovery worker exited 0 without a corpus inventory", result.stdout)

	def test_empty_canary_corpus_is_kernel_error(self):
		result = self.run_canary_pack(canaries="def canaries():\n\treturn []")

		self.assertEqual(result.returncode, 3, self.output(result))
		self.assertIn("canary corpus inventory must contain at least one cell", result.stdout)

	def test_invalid_candidate_label_is_kernel_error(self):
		for label in ("pr/1", "pr 1", ""):
			with self.subTest(label=label):
				result = self.run_cli([
					"run", "--pack", "verify.packs.toyledger", "--candidate-pack", "verify.packs.kernelself",
					"--tier", "edit", "--candidate-label", label,
				])

				self.assertEqual(result.returncode, 3, self.output(result))
				self.assertIn("candidate label must match [A-Za-z0-9._-]+", result.stderr)

	def test_candidate_label_with_leading_dash_reaches_worker(self):
		with tempfile.TemporaryDirectory() as directory:
			root = Path(directory)
			write_pack(root, "passpack", PASS_PACK)
			write_pack(root, "candidatepack", PASS_PACK.replace("pass.law", "candidate.law"))
			json_path = root / "verdict.json"
			result = self.run_cli(
				[
					"run", "--pack", "passpack", "--candidate-pack", "candidatepack",
					"--tier", "edit", "--candidate-label=-pr_1.2", "--json", str(json_path),
				],
				env=self.env_with_pack(root),
			)

			self.assertEqual(result.returncode, 0, self.output(result))
			verdict = verdict_from_json(json_path.read_text(encoding="utf-8"))
			self.assertEqual([row.law_id for row in verdict.candidate_results], ["candidate:-pr_1.2/candidate.law"])

	def test_zero_exit_in_canary_reset_is_kernel_error(self):
		result = self.run_canary_pack(reset_body="import os\nos._exit(0)")

		self.assertEqual(result.returncode, 3, self.output(result))
		self.assertIn("canary worker exited 0 without a kill matrix", result.stdout)

	def test_canary_timeout_is_kernel_error(self):
		# --timeout-s bounds both workers; 8 s lets the base judge finish on slow CI
		# runners while the canary world still sleeps far past it.
		result = self.run_canary_pack(reset_body="import time\ntime.sleep(60)", timeout_s=8)

		self.assertEqual(result.returncode, 3, self.output(result))
		self.assertIn("canary worker timed out", result.stdout)

	def test_canary_worker_matrix_must_match_frozen_corpus(self):
		killed = {"case_id": "surviving-canary", "law_id": "survive.law", "state": "killed"}
		extra = {**killed, "law_id": "extra.law"}
		for cells, diagnostic in (
			([], "missing cells [('surviving-canary', 'survive.law')]"),
			([killed, extra], "extra cells [('surviving-canary', 'extra.law')]"),
			([killed, killed], "duplicate kill-matrix cell: ('surviving-canary', 'survive.law')"),
		):
			with self.subTest(diagnostic=diagnostic):
				matrix_json = json.dumps({"cells": cells})
				canaries = SURVIVING_CANARIES + (
					"\nfrom verify.kernel.canaries import KillMatrix\n"
					f"KillMatrix.to_json = lambda self: {matrix_json!r}\n"
				)
				result = self.run_canary_pack(canaries=canaries)

				self.assertEqual(result.returncode, 3, self.output(result))
				self.assertIn(diagnostic, result.stdout)

	def test_rule_edit_check_delegates_to_s8(self):
		result = self.run_cli(["rule-edit-check", "--help"])

		self.assertIn(result.returncode, {0, 2}, self.output(result))

	def test_manifest_digest_mismatch_exits_three(self):
		with tempfile.TemporaryDirectory() as directory:
			root = Path(directory)
			write_pack(root, "passpack", PASS_PACK)
			result = self.run_cli(
				[
					"run",
					"--pack",
					"passpack",
					"--tier",
					"edit",
					"--manifest-digest",
					"0" * 64,
				],
				env=self.env_with_pack(root),
			)

			self.assertEqual(result.returncode, 3, self.output(result))
			self.assertIn("judge manifest digest mismatch", result.stdout)

	def test_report_refuses_to_describe_old_evidence_with_new_law_metadata(self):
		with tempfile.TemporaryDirectory() as directory:
			root = Path(directory)
			verify = root / "tools" / "verify"
			shutil.copytree(TOOLS_DIR / "verify", verify, ignore=shutil.ignore_patterns("__pycache__"))
			subprocess.run(["git", "init", "--quiet"], cwd=root, check=True)
			subprocess.run(["git", "add", "tools/verify"], cwd=root, check=True)
			subprocess.run(
				["git", "-c", "user.name=Test", "-c", "user.email=test@example.com", "-c", "commit.gpgsign=false",
				 "commit", "--quiet", "-m", "Test judge"],
				cwd=root,
				check=True,
			)
			pack = "verify.packs.toyledger"
			verdict = str(root / "verdict.json")
			run = self.run_cli(["run", "--tier", "edit", "--pack", pack, "--json", verdict], cwd=root)
			self.assertEqual(run.returncode, 0, self.output(run))
			report = ["report", "--pack", pack, "--verdict", verdict]
			before = self.run_cli(report, cwd=root)
			self.assertEqual(before.returncode, 0, self.output(before))
			self.assertIn("posted vouchers and ledger-wide balances conserve double entry", before.stdout)

			law = verify / "packs" / "toyledger" / "laws" / "double_entry.py"
			law.write_text(
				law.read_text(encoding="utf-8").replace(
					"posted vouchers and ledger-wide balances conserve double entry",
					"every voucher was independently reconciled against a bank statement",
				),
				encoding="utf-8",
			)
			after = self.run_cli(report, cwd=root)
			self.assertEqual(after.returncode, 3, self.output(after))
			self.assertIn("judge manifest digest mismatch", after.stderr)



class OfflineSchedulingTests(unittest.TestCase):
	toy = "verify.packs.toyledger"
	erpnext = "verify.packs.erpnext"
	kernel = "verify.packs.kernelself"

	def worker_transport(self):
		from verify import launcher
		from verify.kernel.canaries import KillMatrix, corpus_from_pack
		from verify.kernel.model import LawResult

		run = subprocess.run
		ids = ("toy.cancel_inverse", "toy.double_entry", "toy.no_float_money")
		cells = {
			(case.case_id, law_id): "killed"
			for case in corpus_from_pack(self.toy).canaries()
			for law_id in case.law_ids
		}

		def transport(command, **kwargs):
			if command[0] != sys.executable:
				return run(command, **kwargs)
			phase = command[2]
			path = Path(command[command.index("--out") + 1])
			if phase == "_judge":
				launcher._write_inventory(path, launcher._WorkerInventory(ids, ids))
				rows = tuple(LawResult(law_id, Outcome.PASS, examples=1) for law_id in ids)
				launcher._write_result_verdict(path, ids, rows, Tier.EDIT)
			elif phase == "_discover_canaries":
				launcher._write_text(path, json.dumps(sorted(cells)))
			else:
				self.assertEqual(phase, "_canaries")
				launcher._write_text(path, KillMatrix(cells).to_json())
			return subprocess.CompletedProcess(command, 0, "", "")

		return transport

	def test_eligible_worker_launches_overlap_and_preserve_evidence(self):
		from verify import launcher

		barrier = Barrier(2, timeout=5)
		run_worker = launcher._run_worker_process
		caller = current_thread()
		dispatched = {}
		serial_threads = []
		worker_envs = []
		transport = self.worker_transport()

		def synchronized_worker(entrypoint, arguments, timeout_s):
			command = arguments[0]
			dispatched[command] = current_thread()
			if command in {"_judge", "_canaries"}:
				barrier.wait()
			return run_worker(entrypoint, arguments, timeout_s)

		def serial_worker(entrypoint, arguments, timeout_s):
			serial_threads.append(current_thread())
			return run_worker(entrypoint, arguments, timeout_s)

		def inspect_child_environment(command, **kwargs):
			if command[0] == sys.executable:
				env = kwargs["env"]
				storage = Path(env["HYPOTHESIS_STORAGE_DIRECTORY"])
				self.assertTrue(storage.is_dir())
				worker_envs.append((storage, env["PYTHONDONTWRITEBYTECODE"]))
			return transport(command, **kwargs)

		with (
			patch.object(launcher.os, "process_cpu_count", return_value=2, create=True),
			patch.object(launcher.subprocess, "run", inspect_child_environment),
		):
			with patch.object(launcher, "_run_worker_process", synchronized_worker):
				overlapped, _ = launcher.run_verification(packs=(self.toy,), tier=Tier.EDIT)
			with patch.object(launcher, "_run_worker_process", serial_worker):
				serial, _ = launcher.run_verification(packs=(self.toy,), tier=Tier.EDIT, serial=True)
				with patch.object(launcher.os, "process_cpu_count", return_value=1, create=True):
					single_cpu, _ = launcher.run_verification(packs=(self.toy,), tier=Tier.EDIT)

		self.assertEqual(overlapped.exit, ExitCode.PASS)
		self.assertIs(dispatched["_judge"], caller)
		self.assertIsNot(dispatched["_canaries"], caller)
		self.assertTrue(serial_threads)
		self.assertTrue(all(thread is caller for thread in serial_threads))
		self.assertEqual({flag for _, flag in worker_envs}, {"1"})
		self.assertGreaterEqual(len(worker_envs), 4)
		self.assertEqual(len({path for path, _ in worker_envs}), len(worker_envs))
		self.assertTrue(all(not path.exists() for path, _ in worker_envs))

		def without_durations(verdict):
			return replace(verdict, results=tuple(replace(row, duration_s=0) for row in verdict.results))

		self.assertEqual(without_durations(overlapped), without_durations(serial))
		self.assertEqual(without_durations(overlapped), without_durations(single_cpu))

	def test_both_overlapped_worker_failures_reach_the_verdict(self):
		from verify import launcher

		run_worker = launcher._run_worker_process

		def abnormal_worker(entrypoint, arguments, timeout_s):
			outcome = run_worker(entrypoint, arguments, timeout_s)
			if arguments[0] == "_judge":
				return replace(outcome, returncode=None, timed_out=True)
			if arguments[0] == "_canaries":
				return replace(outcome, returncode=9)
			return outcome

		with (
			patch.object(launcher.os, "process_cpu_count", return_value=2, create=True),
			patch.object(launcher, "_run_worker_process", abnormal_worker),
			patch.object(launcher.subprocess, "run", self.worker_transport()),
		):
			verdict, _ = launcher.run_verification(packs=(self.toy,), tier=Tier.EDIT)
			serial_verdict, _ = launcher.run_verification(packs=(self.toy,), tier=Tier.EDIT, serial=True)
		self.assertEqual(verdict.exit, ExitCode.KERNEL)
		self.assertEqual(set(row.outcome for row in verdict.results), {Outcome.WORKER_DEATH})
		self.assertEqual(len(verdict.results), 3)
		self.assertIn("canary worker exited 9", verdict.kernel_errors[0])
		self.assertEqual(verdict, serial_verdict)

	def test_candidate_custom_live_and_limited_invocations_stay_serial(self):
		from verify import launcher

		def eligible(**options):
			return launcher._isolated_offline_workers(**{
				"packs": (self.toy,),
				"tier": Tier.PR,
				"candidate_packs": (),
				"budget_s": None,
				"timeout_s": None,
				**options,
			})

		with patch.dict(os.environ, {"KHITMEE_VERIFY_BENCH_SITE": ""}):
			self.assertTrue(eligible(packs=(self.toy, self.kernel)))
			self.assertTrue(eligible(packs=(self.toy, self.erpnext), tier=Tier.EDIT))
			for options in (
				{"candidate_packs": ("candidate",)},
				{"packs": (self.toy, "custom")},
				{"packs": (self.toy, self.erpnext)},
				{"packs": ()},
				{"budget_s": 0},
				{"timeout_s": 0},
			):
				with self.subTest(options=options):
					self.assertFalse(eligible(**options))
			with patch.dict(os.environ, {"KHITMEE_VERIFY_BENCH_SITE": "configured"}):
				self.assertFalse(eligible(packs=(self.erpnext,), tier=Tier.EDIT))


class WorkerDeathTests(unittest.TestCase):
	def test_abnormal_worker_cannot_vouch_for_its_passes(self):
		from verify.kernel.model import LawResult, Tier
		from verify.kernel.verdict import aggregate
		from verify.launcher import _fill_worker_death

		written = (
			LawResult(law_id="law.a", outcome=Outcome.PASS),
			LawResult(law_id="law.b", outcome=Outcome.FAIL, counterexample="x"),
		)
		results = _fill_worker_death(("law.a", "law.b", "law.c"), written, "base judge worker exited -9")
		by_id = {result.law_id: result.outcome for result in results}
		self.assertEqual(by_id, {"law.a": Outcome.WORKER_DEATH, "law.b": Outcome.FAIL, "law.c": Outcome.WORKER_DEATH})
		verdict = aggregate(("law.a", "law.b", "law.c"), results, tier=Tier.EDIT)
		self.assertNotEqual(verdict.exit, ExitCode.PASS)

	def test_all_pass_rows_from_abnormal_worker_still_fail(self):
		from verify.kernel.model import LawResult, Tier
		from verify.kernel.verdict import aggregate
		from verify.launcher import _fill_worker_death

		written = (LawResult(law_id="law.a", outcome=Outcome.PASS),)
		results = _fill_worker_death(("law.a",), written, "base judge worker exited 1")
		self.assertEqual(aggregate(("law.a",), results, tier=Tier.EDIT).exit, ExitCode.FAIL)



class ProposedFixtureTests(unittest.TestCase):
	def test_candidate_proposal_is_saved_under_the_unqualified_law_id(self):
		from verify.kernel.fixtures import load_fixtures
		from verify.kernel.model import LawResult, RunVerdict, Tier, Verdict
		from verify.launcher import save_proposed_fixtures

		tagged = [{"__t": "dataclass", "type": "cand.pack.Op", "fields": {"n": 1}}]
		detail = json.dumps({"law_id": "candidate:pr7/cand.law", "drawn": tagged})
		failing = LawResult(law_id="candidate:pr7/cand.law", outcome=Outcome.FAIL, detail=detail)
		verdict = RunVerdict(verdict=Verdict.FAIL, tier=Tier.EDIT, exit=ExitCode.FAIL, required_ids=(), results=(), candidate_results=(failing,))
		with tempfile.TemporaryDirectory() as directory:
			(saved,) = save_proposed_fixtures(directory, verdict)
			self.assertEqual(saved.law_id, "cand.law")
			self.assertEqual(list(saved.drawn), tagged)
			(loaded,) = load_fixtures(directory, decode_types=False)
			self.assertEqual(loaded.law_id, "cand.law")



class CandidateCompletenessTests(unittest.TestCase):
	def test_successful_candidate_worker_cannot_omit_a_required_law(self):
		from verify.kernel.model import LawResult, Tier
		from verify.kernel.verdict import aggregate
		from verify.launcher import _require_all_ids

		rows = (LawResult(law_id="candidate:pr7/kept", outcome=Outcome.PASS, examples=1),)
		completed = _require_all_ids(("candidate:pr7/kept", "candidate:pr7/dropped"), ("candidate:pr7/kept",), rows)
		by_id = {row.law_id: row.outcome for row in completed}
		self.assertEqual(by_id["candidate:pr7/dropped"], Outcome.MISSING)
		self.assertTrue(Outcome.MISSING.is_failure)
		verdict = aggregate((), (), tier=Tier.EDIT, candidate_results=completed)
		self.assertNotEqual(verdict.exit, ExitCode.PASS)



class BaseWorkerEvidenceTests(unittest.TestCase):
	def run_base(self, *, inventory, reported, worker_tier=None, kernel_errors=()):
		from unittest.mock import patch

		from verify import launcher
		from verify.kernel.model import LawResult, Tier

		packs = ("verify.packs.toyledger",)

		def transport(arguments, timeout_s):
			path = Path(arguments[arguments.index("--out") + 1])
			if inventory is not None:
				launcher._write_inventory(path, launcher._WorkerInventory(inventory, inventory))
			rows = tuple(LawResult(law_id=law_id, outcome=Outcome.PASS, examples=1) for law_id in reported)
			verdict = launcher.aggregate(reported, rows, tier=worker_tier or Tier.EDIT, kernel_errors=kernel_errors)
			launcher._write_text(path, launcher.verdict_to_json(verdict))
			return launcher._ProcessOutcome(0, False, "", "")

		with tempfile.TemporaryDirectory() as directory, patch.object(launcher, "_run_verify_process", transport):
			ids, _, rows = launcher._run_base_judge(
				packs, Tier.EDIT, seed=0, budget_s=None, timeout_s=5, fixtures_dir=Path(directory),
				pinned_ids=launcher._pinned_law_ids(packs, Tier.EDIT),
			)
		return launcher.aggregate(ids, rows, tier=Tier.EDIT)

	def test_agreement_between_worker_records_cannot_erase_a_pinned_law(self):
		kept = ("toy.double_entry", "toy.no_float_money")
		verdict = self.run_base(inventory=kept, reported=kept)
		self.assertEqual(verdict.exit, ExitCode.FAIL)
		omitted = {row.law_id: row for row in verdict.results}["toy.cancel_inverse"]
		self.assertEqual(omitted.outcome, Outcome.MISSING)
		self.assertIn("pinned pack inventory", omitted.detail)
		all_laws = ("toy.cancel_inverse", *kept)
		self.assertEqual(self.run_base(inventory=all_laws, reported=all_laws).exit, ExitCode.PASS)

	def test_base_worker_needs_a_matching_inventory_for_success(self):
		all_laws = ("toy.cancel_inverse", "toy.double_entry", "toy.no_float_money")
		for inventory, reported in ((None, all_laws), (all_laws, (*all_laws, "toy.extra"))):
			with self.subTest(inventory=inventory, reported=reported):
				verdict = self.run_base(inventory=inventory, reported=reported)
				self.assertEqual(verdict.exit, ExitCode.FAIL)
				judge = {row.law_id: row for row in verdict.results}["__judge__"]
				self.assertEqual(judge.outcome, Outcome.ERROR)

	def test_base_worker_failure_and_requested_tier_are_preserved(self):
		from verify.kernel.model import Tier

		all_laws = ("toy.cancel_inverse", "toy.double_entry", "toy.no_float_money")
		for options in ({"kernel_errors": ("canary did not complete",)}, {"worker_tier": Tier.PR}):
			with self.subTest(options=options):
				verdict = self.run_base(inventory=all_laws, reported=all_laws, **options)
				self.assertEqual(verdict.exit, ExitCode.FAIL)
				self.assertIn("__judge__", verdict.required_ids)


class CandidateWorkerOutputTests(unittest.TestCase):
	def run_candidate(self, *, returncode, inventory, verdict_ids=(), rows=(), kernel_errors=(), inventory_errors=()):
		from unittest.mock import patch

		from verify import launcher
		from verify.kernel.model import Tier

		def transport(arguments, timeout_s):
			path = Path(arguments[arguments.index("--out") + 1])
			if inventory is not None:
				launcher._write_inventory(path, launcher._WorkerInventory(tuple(inventory), tuple(inventory), inventory_errors))
			verdict = launcher.aggregate(verdict_ids, rows, tier=Tier.EDIT, kernel_errors=kernel_errors)
			launcher._write_text(path, launcher.verdict_to_json(verdict))
			return launcher._ProcessOutcome(returncode, False, "", "")

		with tempfile.TemporaryDirectory() as directory, patch.object(launcher, "_run_verify_process", transport):
			return launcher._run_candidate_pack(
				"cand", "lbl", (), Tier.EDIT, seed=0, budget_s=None, timeout_s=5, fixtures_dir=Path(directory)
			)

	def test_crash_after_an_empty_verdict_still_fails(self):
		results = self.run_candidate(returncode=1, inventory=[])
		self.assertTrue(results)
		self.assertTrue(all(result.outcome.is_failure for result in results))

	def test_successful_worker_without_inventory_fails(self):
		results = self.run_candidate(returncode=0, inventory=None)
		self.assertTrue(any(result.outcome is Outcome.ERROR for result in results))

	def test_inventory_and_verdict_must_agree(self):
		from verify.kernel.model import LawResult

		row = LawResult(law_id="candidate:lbl/a", outcome=Outcome.PASS, examples=3)
		results = self.run_candidate(returncode=0, inventory=["a", "b"], verdict_ids=["candidate:lbl/a"], rows=[row])
		outcomes = {result.law_id: result.outcome for result in results}
		self.assertEqual(outcomes["candidate:lbl/b"], Outcome.MISSING)
		self.assertEqual(outcomes["candidate:lbl/__worker__"], Outcome.ERROR)

	def test_declared_zero_laws_with_clean_exit_is_accepted(self):
		self.assertEqual(self.run_candidate(returncode=0, inventory=[]), ())

	def test_kernel_failure_cannot_become_an_empty_success(self):
		(result,) = self.run_candidate(returncode=0, inventory=[], kernel_errors=("canary did not complete",))
		self.assertEqual(result.outcome, Outcome.ERROR)
		self.assertIn("canary did not complete", result.detail)

	def test_registration_error_cannot_become_an_empty_success(self):
		(result,) = self.run_candidate(returncode=0, inventory=[], inventory_errors=("pack setup failed",))
		self.assertEqual(result.outcome, Outcome.ERROR)
		self.assertIn("pack setup failed", result.detail)


if __name__ == "__main__":
	unittest.main()
