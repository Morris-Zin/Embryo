"""Focused tests for the issue #22 shadow observation report."""

from __future__ import annotations

import io
import json
import sys
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parents[1]
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

from autoloop.shadow_report import (
    DEFAULT_VERIFIER_VERSION,
    ShadowObservation,
    aggregate,
    dedupe_observations,
    load_observations,
    main,
    parse_divergence_line,
    parse_text,
    render_markdown,
)

DIGEST_A = "a" * 64
DIGEST_B = "b" * 64


def sha(index: int) -> str:
    return f"{index:040x}"


def observation(index: int, **overrides) -> ShadowObservation:
    values = {
        "run_id": f"run-{index}",
        "pr": 100 + index,
        "head_sha": sha(index),
        "obligation": "integrated",
        "verifier_version": "verifier-v1",
        "legacy_verdict": True,
        "advisory_verdict": True,
        "reason": "advisory-pass",
        "artifact_url": f"https://github.com/Morris-Zin/Embryo/actions/runs/{index}/artifacts/{index}",
        "observed_at": f"2026-11-29T12:{index % 60:02d}:00Z",
    }
    values.update(overrides)
    return ShadowObservation(**values)


class ParseTests(unittest.TestCase):
    def test_exact_current_divergence_format(self):
        line = (
            "2026-11-29T12:00:00Z stderr SHADOW-DIVERGENCE integrated: "
            f"legacy=True verification=False digest={DIGEST_A}"
        )
        parsed = parse_divergence_line(line)
        self.assertEqual(
            parsed,
            {"obligation": "integrated", "legacy": True, "advisory": False, "digest": DIGEST_A},
        )
        self.assertIsNone(parse_divergence_line("SHADOW-DIVERGENCE integrated: legacy=true verification=False digest=" + DIGEST_A))

    def test_cli_json_correlates_divergence_and_legacy_flags(self):
        payload = {
            "run_id": "run-ci",
            "pr_number": 22,
            "head_sha": sha(22),
            "shadow_integrated": {
                "obligation": "integrated",
                "ok": False,
                "digest": DIGEST_A,
                "decisions": {
                    "a": {"failures": [{"reason": "missing-check", "detail": "fast_check.py absent"}]}
                },
            },
            "shadow_merge_eligibility": {
                "obligation": "merge_eligibility",
                "ok": True,
                "digest": DIGEST_B,
                "decisions": {},
            },
        }
        text = "\n".join(
            [
                json.dumps(payload, indent=2),
                f"SHADOW-DIVERGENCE integrated: legacy=True verification=False digest={DIGEST_A}",
                "python cli.py --legacy-finalize-result success",
            ]
        )
        observations = parse_text(text, default_observed_at="2026-11-29T12:00:00Z")
        self.assertEqual(len(observations), 2)
        integrated = next(item for item in observations if item.obligation == "integrated")
        merge = next(item for item in observations if item.obligation == "merge_eligibility")
        self.assertEqual(integrated.legacy_verdict, True)
        self.assertEqual(integrated.advisory_verdict, False)
        self.assertIn("missing-check", integrated.reason)
        self.assertEqual(merge.legacy_verdict, True)
        self.assertEqual(merge.advisory_verdict, True)
        self.assertEqual(integrated.verifier_version, DEFAULT_VERIFIER_VERSION)

    def test_unmatched_divergence_is_sparse_missing_evidence(self):
        observations = parse_text(
            f"SHADOW-DIVERGENCE merge_eligibility: legacy=False verification=True digest={DIGEST_B}",
            default_observed_at="2026-11-29T12:00:00Z",
        )
        self.assertEqual(len(observations), 1)
        item = observations[0]
        self.assertEqual(item.legacy_verdict, False)
        self.assertEqual(item.advisory_verdict, True)
        self.assertTrue(item.missing_evidence())
        self.assertFalse(item.complete())

    def test_directory_input_correlates_stdout_json_with_stderr_divergence(self):
        payload = {
            "run_id": "run-split",
            "pr_number": 23,
            "head_sha": sha(23),
            "artifact_url": "https://github.com/Morris-Zin/Embryo/actions/runs/23/artifacts/23",
            "observed_at": "2026-11-29T12:23:00Z",
            "shadow_integrated": {
                "obligation": "integrated",
                "ok": False,
                "digest": DIGEST_A,
                "decisions": {},
            },
        }
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "stdout.json").write_text(json.dumps(payload), encoding="utf-8")
            (root / "stderr.log").write_text(
                f"SHADOW-DIVERGENCE integrated: legacy=True verification=False digest={DIGEST_A}\n",
                encoding="utf-8",
            )
            observations = load_observations([root])
        self.assertEqual(len(observations), 1)
        self.assertEqual(observations[0].legacy_verdict, True)
        self.assertEqual(observations[0].advisory_verdict, False)
        self.assertTrue(observations[0].complete())

    def test_explicit_observation_json_round_trips(self):
        item = observation(7, legacy_verdict=False, advisory_verdict=False)
        observations = parse_text(json.dumps({"observations": [item.__dict__]}))
        self.assertEqual(observations, [item])


class DedupeAndAggregateTests(unittest.TestCase):
    def test_dedupe_uses_frozen_identity_and_prefers_complete_retry(self):
        sparse = observation(1, artifact_url="", reason="missing-evidence: no artifact")
        complete = observation(1)
        other_head = observation(1, head_sha=sha(99))
        result = dedupe_observations([sparse, complete, other_head])
        self.assertEqual(len(result), 2)
        self.assertIn(complete, result)
        self.assertIn(other_head, result)
        self.assertNotIn(sparse, result)

    def test_aggregate_counts_coverage_directions_errors_and_missing_evidence(self):
        items = [
            observation(1),
            observation(2, advisory_verdict=False, reason="advisory-failure[a]: defect"),
            observation(3, legacy_verdict=False, advisory_verdict=True),
            observation(4, advisory_verdict=None, reason="error: verifier exploded"),
            observation(5, artifact_url="", reason="missing-evidence: no artifact"),
        ]
        rows = aggregate(items)
        self.assertEqual(len(rows), 1)
        row = rows[0]
        self.assertEqual(row["distinct_runs"], 5)
        self.assertEqual(row["distinct_eligible_runs"], 3)
        self.assertAlmostEqual(row["coverage"], 0.6)
        self.assertEqual(row["agree_count"], 1)
        self.assertEqual(row["legacy_pass_advisory_block"], 1)
        self.assertEqual(row["legacy_block_advisory_pass"], 1)
        self.assertEqual(row["errors"], 1)
        self.assertEqual(row["missing_evidence"], 1)
        self.assertEqual(row["promotion"]["status"], "observing")

    def test_promotion_threshold_requires_twenty_consecutive_complete_runs(self):
        items = [observation(index) for index in range(1, 21)]
        rows = aggregate(items, {"integrated": ["defect-a", "defect-b"]})
        promotion = rows[0]["promotion"]
        self.assertEqual(rows[0]["consecutive_eligible_runs"], 20)
        self.assertEqual(promotion["status"], "eligible_for_owner_approval")
        self.assertEqual(promotion["reasons"], [])

        nineteen = aggregate(items[:-1], {"integrated": ["defect-a", "defect-b"]})[0]["promotion"]
        self.assertEqual(nineteen["status"], "observing")
        self.assertIn("20 distinct consecutive eligible runs", nineteen["reasons"][0])

    def test_incomplete_run_breaks_the_consecutive_streak(self):
        items = [observation(index) for index in range(1, 21)]
        items[10] = observation(11, artifact_url="", reason="missing-evidence: artifact absent")
        row = aggregate(items, {"integrated": ["defect-a", "defect-b"]})[0]
        self.assertEqual(row["consecutive_eligible_runs"], 9)
        self.assertEqual(row["promotion"]["status"], "observing")

    def test_late_incomplete_run_resets_an_earlier_twenty_run_streak(self):
        items = [observation(index) for index in range(1, 21)]
        items.append(observation(21, artifact_url="", reason="missing-evidence: artifact absent"))
        row = aggregate(items, {"integrated": ["defect-a", "defect-b"]})[0]
        self.assertEqual(row["consecutive_eligible_runs"], 0)
        self.assertEqual(row["promotion"]["status"], "observing")

    def test_forward_divergences_not_adjudicated_as_defects_count_as_false_blocks(self):
        items = [observation(index) for index in range(1, 21)]
        items[3] = observation(4, advisory_verdict=False, reason="advisory-failure[a]: true defect")
        items[4] = observation(5, advisory_verdict=False, reason="advisory-failure[a]: false block")
        row = aggregate(items, {"integrated": ["defect-a", "defect-b"]})[0]
        self.assertEqual(row["legacy_pass_advisory_block"], 2)
        self.assertEqual(row["promotion"]["false_blocks"], 0)
        self.assertEqual(row["promotion"]["status"], "eligible_for_owner_approval")

        row = aggregate(items, {"integrated": ["defect-a"]})[0]
        self.assertEqual(row["promotion"]["false_blocks"], 1)
        self.assertEqual(row["promotion"]["status"], "observing")


class RenderAndCliTests(unittest.TestCase):
    def test_markdown_renders_issue_22_table(self):
        row = aggregate([observation(1)], {"integrated": ["defect-a"]})[0]
        markdown = render_markdown([row])
        self.assertIn("issue #22", markdown)
        self.assertIn("Legacy pass / advisory block", markdown)
        self.assertIn("verifier-v1", markdown)
        self.assertIn("observing", markdown)

    def test_cli_reads_directories_and_outputs_json_or_markdown(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            nested = root / "nested"
            nested.mkdir()
            (nested / "observation.json").write_text(
                json.dumps({"observations": [observation(1).__dict__]}), encoding="utf-8"
            )
            loaded = load_observations([root])
            self.assertEqual(len(loaded), 1)

            output = io.StringIO()
            with redirect_stdout(output):
                status = main(["--input", str(root)])
            self.assertEqual(status, 0)
            payload = json.loads(output.getvalue())
            self.assertEqual(payload["table"][0]["distinct_runs"], 1)

            output = io.StringIO()
            with redirect_stdout(output):
                status = main(["--input", str(root), "--markdown"])
            self.assertEqual(status, 0)
            self.assertIn("Autoloop shadow verification report", output.getvalue())

    def test_cli_rejects_missing_input_cleanly(self):
        error = io.StringIO()
        with tempfile.TemporaryDirectory() as temporary, redirect_stderr(error):
            status = main(["--input", str(Path(temporary) / "missing")])
        self.assertEqual(status, 2)
        self.assertIn("input does not exist", error.getvalue())


if __name__ == "__main__":
    unittest.main()
