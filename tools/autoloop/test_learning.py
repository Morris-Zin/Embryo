"""Tests for ADR 0012: lesson schema v2, consolidation and the guard ladder."""

from __future__ import annotations

from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
from functools import cache
import importlib.util
import io
import json
import os
import py_compile
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

TOOLS = Path(__file__).resolve().parents[1]
if str(TOOLS) not in sys.path:
    sys.path.insert(0, str(TOOLS))

from autoloop._test_repo import RepoTemplate
from autoloop.cli import main as cli_main
from autoloop.consolidate import apply, consolidation_due, plan
from autoloop.guard import GuardError, _GIT_BIN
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


def _git(root, *args):
    return subprocess.run([_GIT_BIN, *args], cwd=root, check=True, capture_output=True, text=True).stdout


@cache
def _repo_template():
    with tempfile.TemporaryDirectory(prefix="autoloop-learning-template-") as temp:
        root = Path(temp)
        _git(root, "init", "-q", "--template=")
        with (root / ".git/config").open("ab") as config:
            config.write(b"\n[user]\n\temail = t@example.com\n\tname = t\n[maintenance]\n\tauto = false\n")
        (root / "apps").mkdir()
        (root / "apps" / "app.py").write_text("x = 1\n", encoding="utf-8")
        (root / ".autoloop" / "lessons").mkdir(parents=True)
        _git(root, "add", "-A")
        _git(root, "commit", "-qm", "init")
        return RepoTemplate.read(root)


class Repo:
    def __init__(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        _repo_template().copy_to(self.root)

    def git(self, *args):
        return _git(self.root, *args)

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
            "occurrences": [{"run_id": "run-a"}, {"run_id": "run-b"}], "summary": "Long evidence-bearing explanation",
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

    def test_recurrence_counts_runs_instead_of_repeated_notes(self):
        def occurrence(run_id, evidence):
            return {"run_id": run_id, "evidence": evidence, "created_at": V1["created_at"]}

        repeated = {**V1, "summary": "Capture the worker stderr", "evidence": "truncated error output"}
        distinct = {**V1, "summary": "Preserve integer interval bounds", "evidence": "endpoint overlap"}
        self.repo.lesson_file("repeated.json", {
            **repeated, "occurrences": [occurrence("run-a", str(index)) for index in range(3)],
        })
        self.repo.lesson_file("distinct.json", {
            **distinct, "occurrences": [occurrence("run-a", "zero"), occurrence("run-b", "one")],
        })

        brief = matching_lessons(self.repo.root, ["apps/app.py"])
        self.assertEqual([entry["summary"] for entry in brief], [distinct["summary"], repeated["summary"]])
        self.assertEqual([len(entry["occurrences"]) for entry in brief], [2, 3])
        self.assertEqual(
            [(item["id"], item["occurrences"], item["runs"]) for item in plan(self.repo.root)["escalate"]],
            [(brief[0]["id"], 2, 2)],
        )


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

    def test_consolidation_keeps_unguarded_sources_visible(self):
        guarded = {**V1, "theme": "integrity", "status": "guarded", "guards": [
            {"type": "unit_test", "ref": "apps/test_one.py::T.test_case", "status": "proven"},
        ]}
        unguarded = {**V1, "run_id": "run-b", "theme": "integrity", "summary": V1["summary"] + " Repeated."}
        self.repo.lesson_file("a.json", guarded)
        self.repo.lesson_file("b.json", unguarded)
        data = plan(self.repo.root)
        self.assertEqual(data["clusters"], [])
        self.assertEqual(len(data["blocked"]), 1)
        data["clusters"] = [{"sources": data["blocked"][0]["sources"], "canonical": {"summary": "Combined"}}]
        with self.assertRaisesRegex(GuardError, "sources still lack their own guards"):
            apply(self.repo.root, data)
        self.assertEqual([lesson["run_id"] for lesson in matching_lessons(self.repo.root, [], unguarded_only=True)], ["run-b"])

    def test_consolidation_recomputes_guard_and_occurrence_evidence_from_sources(self):
        self.repo.lesson_file("a.json", {**V1, "theme": "integrity"})
        self.repo.lesson_file("b.json", {**V1, "theme": "integrity", "run_id": "run-b", "evidence": "second input"})
        data = plan(self.repo.root)
        data["clusters"][0]["canonical"].update({
            "summary": "Combined", "occurrences": [], "applies_to": ["elsewhere/**"],
            "guards": [{"type": "unit_test", "ref": "unchecked", "status": "proven"}],
        })
        apply(self.repo.root, data)
        (lesson,) = matching_lessons(self.repo.root, [], unguarded_only=True)
        self.assertEqual(lesson["summary"], "Combined")
        self.assertEqual(lesson["guards"], [])
        self.assertEqual(lesson["applies_to"], ["apps/**"])
        self.assertEqual(len(lesson["occurrences"]), 2)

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


class GroupingTests(unittest.TestCase):
    def setUp(self):
        self.repo = Repo()
        self.addCleanup(self.repo.close)

    def test_bridge_creates_a_review_suggestion_without_merging_unrelated_ends(self):
        summaries = (
            "Worker lease renewal heartbeat",
            "Worker lease renewal heartbeat receipt validation replay fence",
            "Receipt validation replay fence",
        )
        for index, summary in enumerate(summaries):
            self.repo.lesson_file(f"{index}.json", {
                **V1, "summary": summary, "evidence": "example", "run_id": f"run-{index}",
                "created_at": f"2026-11-28T12:00:0{index}Z",
            })
        ids = {path.stem: lesson["id"] for path, lesson in iter_lessons(self.repo.root, drafts=False)}
        data = plan(self.repo.root)
        self.assertEqual([cluster["sources"] for cluster in data["clusters"]], [[ids["0"], ids["1"]]])
        suggestions = {frozenset(pair["sources"]): pair["reason"] for pair in data["candidates"]}
        self.assertIn(frozenset({ids["1"], ids["2"]}), suggestions)

    def test_same_theme_and_opposite_invariants_are_for_review(self):
        self.repo.lesson_file("a.json", {**V1, "theme": "retry", "invariant": "Retry exactly once"})
        self.repo.lesson_file("b.json", {
            **V1, "run_id": "run-b", "theme": "retry", "invariant": "Never retry",
        })
        data = plan(self.repo.root)
        self.assertEqual(data["clusters"], [])
        (suggestion,) = data["candidates"]
        self.assertIn("different invariants", suggestion["reason"])

    def test_same_theme_and_disjoint_scope_are_for_review(self):
        self.repo.lesson_file("a.json", {**V1, "theme": "retry", "applies_to": ["apps/one/**"]})
        self.repo.lesson_file("b.json", {
            **V1, "run_id": "run-b", "theme": "retry", "applies_to": ["apps/two/**"],
        })
        data = plan(self.repo.root)
        self.assertEqual(data["clusters"], [])
        (suggestion,) = data["candidates"]
        self.assertIn("disjoint scopes", suggestion["reason"])

    def test_overlapping_scope_sets_cannot_combine_guarded_recurrence(self):
        paths = [f"apps/{name}.py" for name in ("ship", "stock", "returns")]
        for path in paths:
            (self.repo.root / path).touch()
        self.repo.git("add", "apps")
        for index in range(len(paths)):
            self.repo.lesson_file(f"{index}.json", {
                **V1, "run_id": f"run-{index}", "applies_to": [paths[index], paths[(index + 1) % len(paths)]],
                "theme": "posting", "invariant": "Every accepted posting is recorded once", "status": "guarded",
                "guards": [{"type": "unit_test", "ref": "apps/test_posting.py::T.test_case", "status": "proven"}],
            })
        data = plan(self.repo.root)
        self.assertEqual(data["clusters"], [])
        self.assertEqual(data["retire"], [])
        self.assertEqual([pair["reason"] for pair in data["candidates"]], ["lessons have different scopes"] * 3)

    def test_same_normalized_scope_can_consolidate(self):
        self.repo.lesson_file("a.json", {**V1, "applies_to": ["./apps/ship.py", r"apps\stock.py"]})
        self.repo.lesson_file("b.json", {
            **V1, "run_id": "run-b", "applies_to": ["apps/stock.py", "apps/ship.py", "apps/stock.py"],
        })
        (cluster,) = plan(self.repo.root)["clusters"]
        self.assertEqual(cluster["canonical"]["applies_to"], ["apps/ship.py", "apps/stock.py"])

    def test_shared_theme_without_matching_claims_is_for_review(self):
        self.repo.lesson_file("a.json", {**V1, "theme": "verification", "summary": "Worker lease renewal heartbeat"})
        self.repo.lesson_file("b.json", {
            **V1, "run_id": "run-b", "theme": "verification", "summary": "Receipt validation replay fence",
        })
        data = plan(self.repo.root)
        self.assertEqual(data["clusters"], [])
        (suggestion,) = data["candidates"]
        self.assertIn("shared theme", suggestion["reason"])


class GuardTests(unittest.TestCase):
    def setUp(self):
        self.repo = Repo()
        self.addCleanup(self.repo.close)

    def _toy_canary(self):
        verify = self.repo.root / "tools" / "verify"
        for path in ("kernel", "packs/toyledger"):
            shutil.copytree(TOOLS / "verify" / path, verify / path, ignore=shutil.ignore_patterns("__pycache__"))
        self.repo.lesson_file("a.json", V1)
        return verify, "tools/verify/packs/toyledger/canaries/toyledger-unbalanced-post.json"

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

    def test_skipped_or_expected_to_fail_tests_do_not_prove_guards(self):
        tests = self.repo.root / "apps" / "test_thing.py"
        tests.write_text(
            "import unittest\n"
            "class T(unittest.TestCase):\n"
            "    @unittest.skip('fixture unavailable')\n"
            "    def test_skipped(self): self.fail('unreachable')\n"
            "    @unittest.expectedFailure\n"
            "    def test_expected_failure(self): self.fail('known defect')\n",
            encoding="utf-8",
        )
        for name in ("test_skipped", "test_expected_failure"):
            with self.subTest(name=name):
                guard = {"type": "unit_test", "ref": f"apps/test_thing.py::T.{name}"}
                self.assertEqual(verify_guard(self.repo.root, guard)["status"], "active")

    @unittest.skipUnless(importlib.util.find_spec("hypothesis"), "requires verification kernel dependencies")
    def test_canary_guard_requires_the_law_to_pass_on_the_clean_world(self):
        verify, ref = self._toy_canary()
        attached = attach_guard(self.repo.root, "a.json", guard_type="property_law", ref=ref, run=True)
        self.assertEqual(attached["status"], "guarded")

        (verify / "packs" / "toyledger" / "laws" / "double_entry.py").write_text(
            "from verify.kernel.model import LawKind\n"
            "def double_entry(ctx):\n"
            "    ctx.check(False, 'overbroad assertion')\n"
            "def register(registry):\n"
            "    registry.law('toy.double_entry', LawKind.INVARIANT, world='toyledger')(double_entry)\n",
            encoding="utf-8",
        )
        result = verify_lessons(self.repo.root, run=True)
        self.assertEqual(result["results"][0]["status"], "active")
        self.assertEqual(result["results"][0]["checks"]["toy.double_entry"]["control"], "fail")
        self.assertEqual(len(result["regressions"]), 1)
        self.assertEqual(matching_lessons(self.repo.root, [], unguarded_only=True)[0]["status"], "active")

    @unittest.skipUnless(importlib.util.find_spec("hypothesis"), "requires verification kernel dependencies")
    def test_canary_guard_replays_the_same_checked_case_in_both_worlds(self):
        verify, ref = self._toy_canary()
        (verify / "packs" / "toyledger" / "laws" / "double_entry.py").write_text(
            "from hypothesis import strategies as st\n"
            "from verify.kernel.model import LawKind\n"
            "from verify.packs.toyledger.strategies import BALANCED_VOUCHER\n"
            "def double_entry(ctx):\n"
            "    mode = ctx.draw(st.integers(0, 2))\n"
            "    ctx.world.post(ctx.draw(BALANCED_VOUCHER))\n"
            "    balance = sum(ctx.world.balances().values(), 0)\n"
            "    if mode == 0 and not balance:\n"
            "        ctx.reject('balanced input falls outside this condition')\n"
            "    ctx.check(mode != 0 or balance == 0)\n"
            "def register(registry):\n"
            "    registry.law('toy.double_entry', LawKind.INVARIANT, world='toyledger')(double_entry)\n",
            encoding="utf-8",
        )
        outcome = verify_guard(self.repo.root, {"type": "property_law", "ref": ref}, run=True)
        self.assertEqual(outcome["status"], "active", outcome)
        checks = outcome["checks"]["toy.double_entry"]
        self.assertEqual(checks["control"], "pass")
        self.assertEqual(checks["replay"]["defective"], "fail")
        self.assertEqual(checks["replay"]["control"], "vacuous")

    @unittest.skipUnless(importlib.util.find_spec("hypothesis"), "requires verification kernel dependencies")
    def test_guard_never_replaces_its_archived_case_with_a_new_canary_at_the_same_path(self):
        _verify, ref = self._toy_canary()
        attached = attach_guard(self.repo.root, "a.json", guard_type="property_law", ref=ref, run=True)
        self.assertEqual(attached["status"], "guarded")
        preview = verify_lessons(self.repo.root, wanted="a.json")
        self.assertEqual(preview["regressions"], [])
        self.assertTrue(preview["results"][0]["skipped"])

        old = verify_lessons(self.repo.root, wanted="a.json", run=True, probe_seed=1)
        self.assertEqual(old["probe_failures"], [])
        replacement = {
            "case_id": "different-canary", "law_ids": ["toy.no_float_money"],
            "world": "toyledger.float_rounding", "description": "Different fault specimen",
        }
        (self.repo.root / ref).write_text(json.dumps(replacement), encoding="utf-8")
        result = verify_lessons(self.repo.root, wanted="a.json", run=True)
        self.assertEqual(len(result["regressions"]), 1)
        self.assertIn("archived canary source changed", result["results"][0]["detail"])
        attached_again = attach_guard(self.repo.root, "a.json", guard_type="property_law", ref=ref, run=True)
        self.assertEqual(attached_again["status"], "active")
        self.assertEqual(attached_again["guard"]["witness"], attached["guard"]["witness"])

    @unittest.skipUnless(importlib.util.find_spec("hypothesis"), "requires verification kernel dependencies")
    def test_deleted_witness_cannot_be_rediscovered_as_a_fresh_guard(self):
        _verify, ref = self._toy_canary()
        attached = attach_guard(self.repo.root, "a.json", guard_type="property_law", ref=ref, run=True)
        self.assertEqual(attached["status"], "guarded")
        commitment = attached["guard"]["witness"]["sha256"]
        path = self.repo.root / attached["file"]
        damaged = json.loads(path.read_text(encoding="utf-8"))
        del damaged["guards"][0]["witness"]
        path.write_text(json.dumps(damaged), encoding="utf-8")

        checked = verify_lessons(self.repo.root, wanted="a.json", run=True)
        self.assertEqual(len(checked["regressions"]), 1, checked)
        self.assertEqual(checked["results"][0]["status"], "active")
        repeated = verify_lessons(self.repo.root, wanted="a.json", run=True)
        self.assertEqual(repeated["results"][0]["status"], "active")
        attached_again = attach_guard(self.repo.root, "a.json", guard_type="property_law", ref=ref, run=True)
        self.assertEqual(attached_again["status"], "active")
        self.assertEqual(attached_again["guard"]["archive_sha256"], commitment)
        self.assertNotIn("witness", attached_again["guard"])

    @unittest.skipUnless(importlib.util.find_spec("hypothesis"), "requires verification kernel dependencies")
    def test_legacy_guard_requires_explicit_witness_discovery(self):
        _verify, ref = self._toy_canary()
        attach_guard(self.repo.root, "a.json", guard_type="property_law", ref=ref)
        checked = verify_lessons(self.repo.root, wanted="a.json", run=True)
        self.assertEqual(checked["results"][0]["status"], "active")
        self.assertIn("use guard-attach --run", checked["results"][0]["detail"])
        migrated = attach_guard(self.repo.root, "a.json", guard_type="property_law", ref=ref, run=True)
        self.assertEqual(migrated["status"], "guarded")
        self.assertEqual(migrated["guard"]["archive_sha256"], migrated["guard"]["witness"]["sha256"])

    @unittest.skipUnless(importlib.util.find_spec("hypothesis"), "requires verification kernel dependencies")
    def test_guard_reads_changed_source_when_repo_bytecode_has_same_size_and_timestamp(self):
        verify, ref = self._toy_canary()
        path = verify / "packs" / "toyledger" / "laws" / "double_entry.py"
        source = path.read_bytes()
        before = path.stat()
        py_compile.compile(str(path), doraise=True, invalidation_mode=py_compile.PycInvalidationMode.TIMESTAMP)
        attached = attach_guard(self.repo.root, "a.json", guard_type="property_law", ref=ref, run=True)
        self.assertEqual(attached["status"], "guarded")

        changed = source.replace(b"balances.values(), 0), 0,", b"balances.values(), 0), 1,")
        self.assertNotEqual(changed, source)
        path.write_bytes(changed)
        os.utime(path, ns=(before.st_atime_ns, before.st_mtime_ns))
        self.assertEqual(path.stat().st_size, before.st_size)
        self.assertEqual(int(path.stat().st_mtime), int(before.st_mtime))

        checked = verify_lessons(self.repo.root, wanted="a.json", run=True)
        self.assertEqual(len(checked["regressions"]), 1, checked)
        self.assertEqual(checked["results"][0]["checks"]["toy.double_entry"]["control"], "fail")

    @unittest.skipUnless(
        importlib.util.find_spec("hypothesis") and importlib.util.find_spec("verify.project"),
        "requires portable verification kernel dependencies",
    )
    def test_portable_guard_replays_committed_external_canary_across_commits(self):
        root = self.repo.root
        (root / "checks").mkdir()
        (root / "checks" / "__init__.py").write_text(
            "from hypothesis import strategies as st\n"
            "from verify.kernel.model import LawKind\n"
            "class Totals:\n"
            "    def reset(self): pass\n"
            "    def total(self, value): return value\n"
            "class BadTotals(Totals):\n"
            "    def total(self, value): return value + 1\n"
            "def check_total(ctx):\n"
            "    value = ctx.draw(st.integers(0, 3))\n"
            "    ctx.check_equal(ctx.world.total(value), value)\n"
            "def register(registry):\n"
            "    registry.register_world('totals', Totals)\n"
            "    registry.register_world('bad_totals', BadTotals)\n"
            "    registry.law('checks.total', LawKind.INVARIANT, world='totals')(check_total)\n",
            encoding="utf-8",
        )
        canaries = root / ".embryo" / "canaries"
        canaries.mkdir(parents=True)
        (root / ".embryo" / "verify.toml").write_text(
            'schema_version = 1\ninventory = ["checks/**"]\nfixtures = ".embryo/fixtures"\n'
            '[packs."checks"]\nall_tiers = ["checks.total"]\ncanaries = ".embryo/canaries"\n',
            encoding="utf-8",
            newline="\n",
        )
        ref = ".embryo/canaries/wrong-total.json"
        (root / ref).write_text(json.dumps({
            "case_id": "wrong-total", "law_ids": ["checks.total"], "world": "bad_totals", "description": "Off by one",
        }), encoding="utf-8")
        self.repo.git("add", ".embryo", "checks")
        self.repo.git("commit", "-qm", "record portable canary")
        first_commit = self.repo.git("rev-parse", "HEAD").strip()
        self.repo.lesson_file("a.json", V1)

        def cli(*args):
            stdout, stderr = io.StringIO(), io.StringIO()
            with redirect_stdout(stdout), redirect_stderr(stderr):
                code = cli_main(["--repo", str(root), *args])
            self.assertEqual(code, 0, stdout.getvalue() + stderr.getvalue())
            return json.loads(stdout.getvalue())

        attached = cli("guard-attach", "--lesson", "a.json", "--type", "property_law", "--ref", ref, "--run")
        self.assertEqual(attached["status"], "guarded", attached)
        witness = attached["guard"]["witness"]
        self.assertEqual(witness["source"]["commit"], first_commit)
        (root / "apps" / "app.py").write_text("x = 2\n", encoding="utf-8")
        self.repo.git("commit", "-qam", "next verifier cycle")

        checked = cli("guard-verify", "--lesson", "a.json", "--run", "--probe-seed", "1")
        self.assertEqual(checked["regressions"], [])
        self.assertEqual(checked["probe_failures"], [])
        (row,) = checked["results"]
        self.assertNotEqual(row["source_commit"], first_commit)
        self.assertEqual(row["witness"], witness)
        self.assertEqual(row["checks"]["checks.total"]["replay"], {"defective": "fail", "control": "pass"})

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
