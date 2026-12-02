from __future__ import annotations

import copy
import json
import os
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from hypothesis import Phase

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from verify.kernel.canaries import Canary, CanaryCorpus, assert_all_killed, run_canaries
from verify.kernel.model import Outcome, Tier
from verify.kernel.registry import Registry
from verify.kernel.runner import run_law
from verify.packs.desktop import register
from verify.packs.desktop.canaries import canaries as desktop_canaries
from verify.packs.desktop.parity_matrix import (
	CRAWLER_COVERAGE_CLASSES,
	E2E_COVERAGE_CLASSES,
	MatrixEvidence,
	crawler_entries,
	evaluate_matrix_payload,
	fake_matrix_evidence,
	run_matrix_subprocess,
)
from verify.packs.desktop.worlds import (
	FakeCrawlerCoverageGapWorld,
	FakeDesktopPairWorld,
	FakeE2EMatrixRedCellWorld,
	LiveDesktopPairWorld,
)


def _run_desktop_law(law_id: str, world_factory):
	registry = Registry()
	register(registry)
	return run_law(
		registry.get(law_id),
		world_factory,
		tier=Tier.PR,
		max_examples=1,
		seed=0,
		phases=(Phase.generate,),
	)


class DesktopE2EMatrixLawTests(unittest.TestCase):
	def test_fake_matrix_passes_and_is_not_vacuous(self):
		result = _run_desktop_law("desktop.e2e_matrix", FakeDesktopPairWorld)
		self.assertEqual(result.outcome, Outcome.PASS, result.detail)
		self.assertEqual(result.examples, 1)
		self.assertEqual(result.covered_classes, E2E_COVERAGE_CLASSES)
		self.assertEqual(result.missing_classes, frozenset())

	def test_seeded_red_cell_canary_fails_with_cell_evidence(self):
		result = _run_desktop_law("desktop.e2e_matrix", FakeE2EMatrixRedCellWorld)
		self.assertEqual(result.outcome, Outcome.FAIL)
		self.assertIsNotNone(result.counterexample)
		self.assertIn("fake_form", result.counterexample)
		self.assertIn("seeded native red cell", result.counterexample)

	def test_missing_archetype_fails_closed(self):
		evidence = fake_matrix_evidence()
		payload = copy.deepcopy(evidence.payload)
		payload["rows"] = [row for row in payload["rows"] if row["archetype"] != "calendar"]

		class MissingArchetypeWorld(FakeDesktopPairWorld):
			def e2e_matrix_evidence(self):
				return MatrixEvidence(payload, 0, report_path="fake/matrix/latest.json")

		result = _run_desktop_law("desktop.e2e_matrix", MissingArchetypeWorld)
		self.assertEqual(result.outcome, Outcome.FAIL)
		self.assertIn("calendar", result.counterexample)
		self.assertIn("missing_archetypes", result.counterexample)

	def test_runner_error_fails_closed(self):
		class BrokenRunnerWorld(FakeDesktopPairWorld):
			def e2e_matrix_evidence(self):
				return MatrixEvidence(None, None, runner_errors=("matrix runner exploded",))

		result = _run_desktop_law("desktop.e2e_matrix", BrokenRunnerWorld)
		self.assertEqual(result.outcome, Outcome.FAIL)
		self.assertIn("matrix runner exploded", result.counterexample)

	def test_matrix_validator_accepts_web_failures_outside_the_oracle(self):
		evidence = fake_matrix_evidence()
		payload = copy.deepcopy(evidence.payload)
		payload["rows"][0]["web"]["status"] = "FAIL"
		payload["rows"][0]["web"]["failure_reason"] = "web oracle regression"
		payload["rows"][0]["native"]["status"] = "FAIL"
		payload["rows"][0]["native"]["failure_reason"] = "same web failure"
		evaluation = evaluate_matrix_payload(payload, returncode=1)
		self.assertEqual(evaluation.red_cells, ())
		self.assertEqual(evaluation.runner_errors, ())


class DesktopCrawlerCoverageLawTests(unittest.TestCase):
	def test_fake_crawler_coverage_passes_and_is_not_vacuous(self):
		result = _run_desktop_law("desktop.crawler_coverage", FakeDesktopPairWorld)
		self.assertEqual(result.outcome, Outcome.PASS, result.detail)
		self.assertEqual(result.examples, 1)
		self.assertEqual(result.covered_classes, CRAWLER_COVERAGE_CLASSES)
		self.assertEqual(result.missing_classes, frozenset())

	def test_seeded_uncovered_control_canary_fails(self):
		result = _run_desktop_law("desktop.crawler_coverage", FakeCrawlerCoverageGapWorld)
		self.assertEqual(result.outcome, Outcome.FAIL)
		self.assertIn("form button/save", result.counterexample)
		self.assertIn("uncovered_entries", result.counterexample)

	def test_malformed_crawler_coverage_fails_closed(self):
		class MalformedCoverageWorld(FakeDesktopPairWorld):
			def crawler_coverage_payload(self):
				return {"schema": 1, "matrix": {"form": {"button-save": {"observed_count": 1}}}}

		result = _run_desktop_law("desktop.crawler_coverage", MalformedCoverageWorld)
		self.assertEqual(result.outcome, Outcome.FAIL)
		self.assertIn("crawler coverage unavailable or malformed", result.counterexample)

	def test_matrix_runner_errors_also_fail_crawler_coverage(self):
		class BrokenMatrixWorld(FakeDesktopPairWorld):
			def e2e_matrix_evidence(self):
				return MatrixEvidence(None, None, runner_errors=("matrix report missing",))

		result = _run_desktop_law("desktop.crawler_coverage", BrokenMatrixWorld)
		self.assertEqual(result.outcome, Outcome.FAIL)
		self.assertIn("matrix report missing", result.counterexample)

	def test_committed_crawler_coverage_artifact_has_positive_observations(self):
		path = Path("desktop-frontend/oracle/crawler/coverage.json")
		payload = json.loads(path.read_text(encoding="utf-8"))
		entries = crawler_entries(payload)
		self.assertTrue(entries)
		self.assertTrue(all(len(entry) == 3 and all(entry) for entry in entries))


class DesktopMatrixCanaryTests(unittest.TestCase):
	def test_pinned_fake_matrix_canaries_are_killed(self):
		pinned = {entry["case_id"]: entry for entry in desktop_canaries()}
		selected = (
			pinned["desktop-e2e-matrix-red-cell"],
			pinned["desktop-crawler-coverage-gap"],
		)
		corpus = CanaryCorpus(Canary(**entry) for entry in selected)
		registry = Registry()
		register(registry)
		matrix = run_canaries(corpus, registry, tier=Tier.PR, seed=0)
		assert_all_killed(matrix)
		self.assertEqual(matrix["desktop-e2e-matrix-red-cell", "desktop.e2e_matrix"], "killed")
		self.assertEqual(matrix["desktop-crawler-coverage-gap", "desktop.crawler_coverage"], "killed")


class DesktopLiveMatrixWiringTests(unittest.TestCase):
	def test_live_world_reads_crawler_coverage_artifact(self):
		payload = LiveDesktopPairWorld().crawler_coverage_payload()
		self.assertEqual(payload.get("schema"), 1)
		self.assertIn("matrix", payload)

	def test_live_matrix_evidence_is_cached_per_input_fingerprint(self):
		fake = fake_matrix_evidence()
		with tempfile.TemporaryDirectory() as directory:
			env_file = Path(directory) / "khitmee.env"
			env_file.write_text(
				"KHITMEE_ERP_URL=http://127.0.0.1:18086\n"
				"KHITMEE_ERP_USER=oracle-user\n"
				"KHITMEE_ERP_PASS=test-only-credential\n",
				encoding="utf-8",
			)
			environment = {
				"KHITMEE_VERIFY_ENV_FILE": str(env_file),
				"KHITMEE_ERP_URL": "http://127.0.0.1:18086",
			}
			with (
				mock.patch.dict(os.environ, environment, clear=True),
				mock.patch("verify.packs.desktop.worlds._E2E_MATRIX_CACHE", {}),
				mock.patch("verify.packs.desktop.worlds.tree_input_digest", return_value="matrix-inputs") as fingerprint,
				mock.patch("verify.packs.desktop.worlds.run_matrix_subprocess", return_value=fake) as runner,
			):
				first = LiveDesktopPairWorld().e2e_matrix_evidence()
				second = LiveDesktopPairWorld().e2e_matrix_evidence()
		self.assertIs(first, fake)
		self.assertIs(second, fake)
		fingerprint.assert_called_once()
		runner.assert_called_once()
		self.assertEqual(runner.call_args.kwargs["credentials"], env_file)
		self.assertEqual(runner.call_args.kwargs["base_url"], "http://127.0.0.1:18086")

	def test_matrix_screenshot_root_is_outside_the_staged_tree(self):
		with tempfile.TemporaryDirectory() as directory:
			root = Path(directory)
			module = "verify.packs.desktop.parity_matrix"
			with (
				mock.patch(f"{module}.stage_e2e_workspace", side_effect=lambda _, dest: dest / "desktop-frontend/e2e"),
				mock.patch(f"{module}.subprocess.run", return_value=mock.Mock(returncode=2, stdout="", stderr="")) as run,
			):
				run_matrix_subprocess(
					root, credentials=root / "credentials", native_exe=root / "native.exe",
					base_url="http://127.0.0.1:18087", artifact_root=root,
				)
			command = run.call_args.args[0]
			self.assertEqual(Path(command[command.index("--out") + 1]), run.call_args.kwargs["cwd"] / "r")

	def test_live_matrix_without_credentials_fails_closed(self):
		with tempfile.TemporaryDirectory() as directory:
			missing = Path(directory) / "missing-khitmee.env"
			with mock.patch.dict(os.environ, {"KHITMEE_VERIFY_ENV_FILE": str(missing)}, clear=True):
				evidence = LiveDesktopPairWorld().e2e_matrix_evidence()
		self.assertIsNone(evidence.payload)
		self.assertIn("no khitmee.env credential file", evidence.runner_errors[0])


if __name__ == "__main__":
	unittest.main()
