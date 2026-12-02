"""Tests for ADR 0012: lesson schema v2, consolidation and the guard ladder."""

from __future__ import annotations

from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

TOOLS = Path(__file__).resolve().parents[1]
if str(TOOLS) not in sys.path:
    sys.path.insert(0, str(TOOLS))

from autoloop.cli import main as cli_main
from autoloop.consolidate import apply, consolidation_due, plan
from autoloop.guard import GuardError
from autoloop.guards import attach_guard, lesson_status, plan_guard, verify_guard, verify_lessons
from autoloop.lessons import iter_lessons, lesson_id, matching_lessons, normalize_lesson, record_lesson

V1 = {
    "run_id": "run-a",
    "kind": "process",
    "summary": "Never merge shard branches into the integration branch by hand; use check --all-shards.",
    "evidence": "manual merge broke shard diffs",
    "applies_to": ["apps/**"],
    "created_at": "2026-11-28T11:59:12Z",
    "draft": False,
}


class Repo:
    def __init__(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        self.git("init", "-q")
        self.git("config", "user.email", "t@example.com")
        self.git("config", "user.name", "t")
        (self.root / "apps").mkdir()
        (self.root / "apps" / "app.py").write_text("x = 1\n", encoding="utf-8")
        (self.root / ".autoloop" / "lessons").mkdir(parents=True)
        self.git("add", "-A")
        self.git("commit", "-qm", "init")

    def git(self, *args):
        return subprocess.run(["git", *args], cwd=self.root, check=True, capture_output=True, text=True).stdout

    def lesson_file(self, name, data):
        path = self.root / ".autoloop" / "lessons" / name
        path.write_text(json.dumps(data), encoding="utf-8")
        return path

    def close(self):
        self._tmp.cleanup()


class LessonSchemaTests(unittest.TestCase):
    def setUp(self):
        self.repo = Repo()
        self.addCleanup(self.repo.close)

    def test_v1_lessons_read_as_active_v2_with_stable_id(self):
        lesson = normalize_lesson(V1)
        self.assertEqual(lesson["status"], "active")
        self.assertEqual(lesson["guards"], [])
        self.assertEqual(lesson["id"], lesson_id(V1["run_id"], V1["summary"], V1["created_at"]))
        self.assertTrue(lesson["theme_derived"])
        self.assertEqual(len(lesson["occurrences"]), 1)

    def test_record_lesson_writes_v2_and_reports_consolidation_due(self):
        result = record_lesson(
            self.repo.root, "run-a", kind="review_finding", summary="Keep money as Decimal",
            evidence="float drift", applies_to=["apps/**"], created_at="2026-12-01T00:00:00Z",
            theme="Float Money", invariant="Money is never a float",
        )
        self.assertEqual(result["schema"], 2)
        self.assertEqual(result["theme"], "float-money")
        self.assertIn("consolidation_due", result)

    def test_briefs_hide_superseded_and_rank_unguarded_first(self):
        self.repo.lesson_file("a.json", {**V1, "summary": "guarded one", "schema": 2, "status": "guarded",
                                         "guards": [{"type": "static_rule", "ref": "r.py::x", "status": "proven"}]})
        self.repo.lesson_file("b.json", {**V1, "summary": "unguarded one"})
        self.repo.lesson_file("c.json", {**V1, "summary": "old one", "schema": 2, "status": "superseded"})
        summaries = [lesson["summary"] for lesson in matching_lessons(self.repo.root, ["apps/x.py"])]
        self.assertEqual(summaries, ["unguarded one", "guarded one"])
        guarded = matching_lessons(self.repo.root, [])[1]
        self.assertEqual(guarded["guarded_by"], "static_rule r.py::x")
        self.assertEqual(len(matching_lessons(self.repo.root, [], include_all=True)), 3)
        self.assertEqual([l["summary"] for l in matching_lessons(self.repo.root, [], unguarded_only=True)], ["unguarded one"])

    def test_brief_cli_ranks_published_invariants_then_names_guards(self):
        self.repo.lesson_file("recurring.json", {
            **V1, "id": "L-recurring", "invariant": "Repeatable\n  instruction.",
            "occurrences": [{}, {}], "summary": "Long evidence-bearing explanation",
        })
        self.repo.lesson_file("recent.json", {
            **V1, "id": "L-recent", "summary": "Use the v1 summary.", "created_at": "2026-12-02T00:00:00Z",
        })
        self.repo.lesson_file("guarded.json", {
            **V1, "id": "L-guarded", "status": "guarded", "applies_to": ["docs/**"],
            "guards": [{"type": "static_rule", "status": "proven", "ref": "desktop.py::polling"}],
        })
        for status in ("superseded", "retired"):
            self.repo.lesson_file(f"{status}.json", {**V1, "id": f"L-{status}", "status": status})
        self.repo.lesson_file("unmatched.json", {**V1, "id": "L-unmatched", "applies_to": ["other/**"]})
        drafts = self.repo.root / ".autoloop/tmp/lessons"
        drafts.mkdir(parents=True)
        (drafts / "draft.json").write_text(json.dumps({**V1, "id": "L-draft", "draft": True}), encoding="utf-8")

        command = ["--repo", str(self.repo.root), "brief", "--paths", "apps/*.py", "--paths", "docs/**"]
        with redirect_stdout(StringIO()) as stdout:
            self.assertEqual(cli_main(command), 0)
        self.assertEqual(stdout.getvalue().splitlines(), [
            "MUST FOLLOW (Autoloop lessons)",
            "- L-recurring Repeatable instruction.",
            "- L-recent Use the v1 summary.",
            "- L-guarded guarded by static_rule polling",
        ])
        with redirect_stdout(StringIO()) as stdout:
            self.assertEqual(cli_main([*command, "--max", "1"]), 0)
        self.assertEqual(stdout.getvalue().splitlines()[1:], [
            "- L-recurring Repeatable instruction.",
            "- 2 more matching lessons. Increase --max to include them.",
        ])
        with redirect_stderr(StringIO()) as stderr:
            self.assertNotEqual(cli_main([*command, "--max", "0"]), 0)
        self.assertIn("positive integer", stderr.getvalue())

    def test_brief_cli_includes_a_block_when_no_lessons_match(self):
        self.repo.lesson_file("lesson.json", V1)
        with redirect_stdout(StringIO()) as stdout:
            self.assertEqual(cli_main(["--repo", str(self.repo.root), "brief", "--paths", "docs/**"]), 0)
        self.assertEqual(stdout.getvalue().splitlines(), [
            "MUST FOLLOW (Autoloop lessons)", "- No published lessons match these paths.",
        ])


class ConsolidationTests(unittest.TestCase):
    def setUp(self):
        self.repo = Repo()
        self.addCleanup(self.repo.close)

    def test_duplicate_lessons_cluster_and_apply_supersedes_without_deleting(self):
        self.repo.lesson_file("a.json", V1)
        self.repo.lesson_file("b.json", {**V1, "run_id": "run-b", "created_at": "2026-11-29T00:00:00Z",
                                         "summary": "Never merge shard branches into integration by hand; use check --all-shards instead."})
        self.repo.lesson_file("c.json", {**V1, "summary": "Profit rounding follows ERPNext System Settings", "applies_to": ["apps/**"]})
        data = plan(self.repo.root)
        self.assertEqual(len(data["clusters"]), 1)
        cluster = data["clusters"][0]
        self.assertEqual(len(cluster["sources"]), 2)
        self.assertEqual(len(cluster["canonical"]["occurrences"]), 2)
        self.assertTrue(any("cluster" in item for item in data["escalate"]))

        result = apply(self.repo.root, data, now="2026-12-01T00:00:00Z")
        self.assertEqual(len(result["written"]), 1)
        statuses = {path.name: lesson["status"] for path, lesson in iter_lessons(self.repo.root, drafts=False)}
        self.assertEqual(statuses["a.json"], "superseded")
        self.assertEqual(statuses["b.json"], "superseded")
        self.assertEqual(statuses["c.json"], "active")
        self.assertEqual(len(statuses), 4)  # nothing deleted, one canonical added

        again = apply(self.repo.root, data, now="2026-12-01T00:00:00Z")
        self.assertTrue(again["already_applied"])

    def test_two_clusters_with_the_same_wording_never_overwrite_each_other(self):
        for name in ("a", "b", "c", "d"):
            self.repo.lesson_file(f"{name}.json", {**V1, "summary": f"lesson {name}", "run_id": f"run-{name}"})
        ids = {path.stem: lesson["id"] for path, lesson in iter_lessons(self.repo.root, drafts=False)}
        canonical = {"kind": "process", "summary": "same words", "applies_to": ["apps/**"], "occurrences": [], "guards": []}
        data = plan(self.repo.root)
        data["clusters"] = [
            {"sources": [ids["a"], ids["b"]], "canonical": dict(canonical)},
            {"sources": [ids["c"], ids["d"]], "canonical": dict(canonical)},
        ]
        result = apply(self.repo.root, data, now="2026-12-01T00:00:00Z")
        self.assertEqual(len(set(result["written"])), 2)

    def test_invalid_later_cluster_writes_nothing(self):
        self.repo.lesson_file("a.json", V1)
        self.repo.lesson_file("b.json", {**V1, "summary": "another", "run_id": "run-b"})
        ids = [lesson["id"] for _path, lesson in iter_lessons(self.repo.root, drafts=False)]
        data = plan(self.repo.root)
        data["clusters"] = [
            {"sources": ids, "canonical": {"kind": "process", "summary": "ok", "applies_to": ["apps/**"]}},
            {"sources": ["L-unknown00000", ids[0]], "canonical": {"kind": "process", "summary": "bad", "applies_to": ["apps/**"]}},
        ]
        with self.assertRaises(GuardError):
            apply(self.repo.root, data)
        self.assertEqual({lesson["status"] for _path, lesson in iter_lessons(self.repo.root, drafts=False)}, {"active"})

    def test_concurrent_appliers_apply_the_plan_exactly_once(self):
        import threading

        self.repo.lesson_file("a.json", V1)
        self.repo.lesson_file("b.json", {**V1, "run_id": "run-b", "created_at": "2026-11-29T00:00:00Z",
                                         "summary": "Never merge shard branches into integration by hand; use check --all-shards instead."})
        data = plan(self.repo.root)
        self.assertEqual(len(data["clusters"]), 1)
        results, errors = [], []
        with tempfile.TemporaryDirectory() as locks:
            def worker():
                try:
                    results.append(apply(self.repo.root, data, now="2026-12-01T00:00:00Z", lock_dir=Path(locks)))
                except Exception as exc:
                    errors.append(exc)

            threads = [threading.Thread(target=worker) for _ in range(4)]
            for thread in threads:
                thread.start()
            for thread in threads:
                thread.join()
        self.assertEqual(sum(1 for result in results if result.get("applied")), 1, (results, errors))
        canonical = [path for path, _lesson in iter_lessons(self.repo.root, drafts=False) if path.name.startswith("consolidated-")]
        self.assertEqual(len(canonical), 1)

    def test_stale_plan_is_refused(self):
        self.repo.lesson_file("a.json", V1)
        self.repo.lesson_file("b.json", {**V1, "run_id": "run-b", "summary": V1["summary"] + " Always."})
        data = plan(self.repo.root)
        self.repo.lesson_file("c.json", {**V1, "summary": "a new lesson arrived"})
        with self.assertRaises(GuardError):
            apply(self.repo.root, data)

    def test_lessons_for_deleted_paths_are_retirement_candidates(self):
        self.repo.lesson_file("gone.json", {**V1, "applies_to": ["removed/**"]})
        data = plan(self.repo.root)
        self.assertEqual([item["file"].split("/")[-1] for item in data["retire"]], ["gone.json"])
        apply(self.repo.root, data, now="2026-12-01T00:00:00Z")
        (lesson,) = [lesson for _path, lesson in iter_lessons(self.repo.root, drafts=False)]
        self.assertEqual(lesson["status"], "retired")
        self.assertTrue(lesson["retired_reason"])

    def test_due_counts_new_lessons_against_the_marker(self):
        for index in range(8):
            self.repo.lesson_file(f"l{index}.json", {**V1, "summary": f"lesson number {index} about topic {index}"})
        self.assertTrue(consolidation_due(self.repo.root)["due"])
        apply(self.repo.root, plan(self.repo.root), now="2026-12-01T00:00:00Z")
        self.assertFalse(consolidation_due(self.repo.root)["due"])
        (self.repo.root / ".autoloop" / "learning.json").write_text(json.dumps({"consolidate_every_lessons": 1}), encoding="utf-8")
        self.repo.lesson_file("new.json", {**V1, "summary": "one more"})
        self.assertTrue(consolidation_due(self.repo.root)["due"])

    def test_reworded_lessons_are_offered_as_review_candidates(self):
        self.repo.lesson_file("a.json", V1)
        self.repo.lesson_file("b.json", {
            **V1, "evidence": "review of the integration step on run b",
            "summary": "Correction: integration means the coordinator merges each shard's recorded commit",
        })
        data = plan(self.repo.root)
        self.assertEqual(data["clusters"], [])
        self.assertEqual(len(data["candidates"]), 1)


class GuardTests(unittest.TestCase):
    def setUp(self):
        self.repo = Repo()
        self.addCleanup(self.repo.close)

    def test_plan_picks_the_strongest_feasible_guard(self):
        cases = {
            "A retried background claim without a fence token posts twice": "model_check",
            "Our Gross Profit must match the ERPNext oracle": "differential",
            "Cancel must be the inverse of submit for every voucher": "property_law",
            "Do not convert money with float": "type_or_units",
            "Kernel modules must not import frappe": "static_rule",
            "The 1.005 input produced the wrong total": "unit_test",
        }
        for summary, expected in cases.items():
            with self.subTest(summary=summary):
                self.assertEqual(plan_guard({"kind": "review_finding", "summary": summary})["type"], expected)
        self.assertEqual(plan_guard({"kind": "process", "summary": "anything"})["type"], "process_guard")
        # A perf insight is a measurement, even when it mentions locks.
        self.assertEqual(plan_guard({"kind": "perf_insight", "summary": "throughput bounded by a lock"})["type"], "none")

    def test_attach_a_passing_test_guard_marks_the_lesson_guarded(self):
        tests = self.repo.root / "apps" / "test_thing.py"
        tests.write_text("import unittest\nclass T(unittest.TestCase):\n    def test_ok(self):\n        self.assertTrue(True)\n", encoding="utf-8")
        path = self.repo.lesson_file("a.json", V1)
        lesson = normalize_lesson(V1)
        result = attach_guard(self.repo.root, lesson["id"], guard_type="unit_test", ref="apps/test_thing.py::T.test_ok")
        self.assertEqual(result["guard"]["status"], "proven")
        self.assertEqual(result["status"], "guarded")
        stored = json.loads(path.read_text(encoding="utf-8"))
        self.assertEqual(stored["schema"], 2)
        self.assertEqual(stored["summary"], V1["summary"])  # v1 fields preserved

    def test_guard_that_stops_working_is_a_regression(self):
        tests = self.repo.root / "apps" / "test_thing.py"
        tests.write_text("import unittest\nclass T(unittest.TestCase):\n    def test_ok(self):\n        self.assertTrue(True)\n", encoding="utf-8")
        self.repo.lesson_file("a.json", V1)
        attach_guard(self.repo.root, "a.json", guard_type="unit_test", ref="apps/test_thing.py::T.test_ok")
        tests.write_text("import unittest\nclass T(unittest.TestCase):\n    def test_ok(self):\n        self.fail('broken')\n", encoding="utf-8")
        result = verify_lessons(self.repo.root)
        self.assertEqual(len(result["regressions"]), 1)
        (lesson,) = [lesson for _path, lesson in iter_lessons(self.repo.root, drafts=False)]
        self.assertEqual(lesson["status"], "active")

    def test_none_guard_needs_a_reason_and_never_counts_as_guarded(self):
        self.repo.lesson_file("a.json", V1)
        with self.assertRaises(Exception):
            attach_guard(self.repo.root, "a.json", guard_type="none")
        result = attach_guard(self.repo.root, "a.json", guard_type="none", why_not="needs a human judgement")
        self.assertEqual(result["status"], "active")
        self.assertEqual(lesson_status({"guards": [{"type": "none", "status": "proven"}]}), "active")

    def test_a_guard_that_can_no_longer_be_checked_is_a_regression_not_a_crash(self):
        tests = self.repo.root / "apps" / "test_thing.py"
        tests.write_text("import unittest\nclass T(unittest.TestCase):\n    def test_ok(self):\n        self.assertTrue(True)\n", encoding="utf-8")
        self.repo.lesson_file("a.json", V1)
        self.repo.lesson_file("b.json", {**V1, "summary": "second lesson", "run_id": "run-b"})
        attach_guard(self.repo.root, "a.json", guard_type="unit_test", ref="apps/test_thing.py::T.test_ok")
        attach_guard(self.repo.root, "b.json", guard_type="unit_test", ref="apps/test_thing.py::T.test_ok")
        tests.unlink()
        result = verify_lessons(self.repo.root)
        self.assertEqual(len(result["regressions"]), 2)
        self.assertEqual({lesson["status"] for _path, lesson in iter_lessons(self.repo.root, drafts=False)}, {"active"})

    def test_executable_refs_must_be_test_files(self):
        (self.repo.root / "apps" / "tool.py").write_text("print('x')\n", encoding="utf-8")
        with self.assertRaises(Exception):
            verify_guard(self.repo.root, {"type": "unit_test", "ref": "apps/tool.py::T.test"})

    def test_refs_outside_the_repo_are_refused(self):
        for guard in (
            {"type": "property_law", "ref": "tools/verify/packs/x/canaries/../../../../../../etc/passwd"},
            {"type": "type_or_units", "ref": "../outside.py"},
            {"type": "unit_test", "ref": "../outside.py::T.test"},
        ):
            with self.subTest(guard=guard), self.assertRaises(Exception):
                verify_guard(self.repo.root, guard)

    def test_model_check_without_runner_is_not_proven(self):
        self.assertEqual(verify_guard(self.repo.root, {"type": "model_check", "ref": "Spec"})["status"], "active")


if __name__ == "__main__":
    unittest.main()
