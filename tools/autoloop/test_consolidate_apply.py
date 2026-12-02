"""Apply-time controls for reviewed lesson consolidation plans."""

from __future__ import annotations

import unittest
from unittest.mock import patch

from autoloop import consolidate, consolidation_writes
from autoloop.consolidate import apply, lesson_set_digest, plan
from autoloop.guard import GuardError
from autoloop.lessons import iter_lessons, matching_lessons
from autoloop.test_learning import V1, Repo

STAMP = "2026-12-01T00:00:00Z"


class ConsolidationApplyTests(unittest.TestCase):
    def setUp(self):
        self.repo = Repo()
        self.addCleanup(self.repo.close)

    def apply(self, data):
        return apply(self.repo.root, data, now=STAMP)

    def test_restored_tracked_path_invalidates_retirement(self):
        self.repo.lesson_file("gone.json", {**V1, "applies_to": ["restored/**"]})
        data = plan(self.repo.root)
        self.assertEqual(len(data["retire"]), 1)
        (self.repo.root / "restored").mkdir()
        (self.repo.root / "restored" / "new.py").write_text("x = 1\n", encoding="utf-8")
        self.repo.git("add", "restored/new.py")
        self.repo.git("commit", "-qm", "restore tracked scope")
        with self.assertRaisesRegex(GuardError, "still applies"):
            self.apply(data)
        self.assertEqual(lesson_set_digest(self.repo.root), data["lesson_set_digest"])

    def test_rewording_cannot_reassign_a_proven_guard_to_another_invariant(self):
        invariant = "Only the coordinator merges recorded shard commits."
        guarded = {**V1, "invariant": invariant, "status": "guarded", "guards": [
            {"type": "process_guard", "ref": "apps/test_merge.py::MergeTests.test_coordinator", "status": "proven"},
        ]}
        self.repo.lesson_file("a.json", guarded)
        self.repo.lesson_file("b.json", {**guarded, "run_id": "run-b"})
        data = plan(self.repo.root)
        wording = data["clusters"][0]["canonical"]
        wording["invariant"] = "Anyone can merge shard commits."
        with self.assertRaisesRegex(GuardError, "guarded invariant"):
            self.apply(data)
        self.assertEqual(lesson_set_digest(self.repo.root), data["lesson_set_digest"])

        wording["invariant"] = invariant
        wording["summary"] = "Coordinate the recorded merge."
        (path,) = self.apply(data)["written"]
        records = {p.relative_to(self.repo.root).as_posix(): lesson for p, lesson in iter_lessons(self.repo.root)}
        self.assertEqual(records[path]["invariant"], invariant)
        self.assertEqual(records[path]["status"], "guarded")
        self.assertEqual(records[path]["summary"], wording["summary"])

    def test_guard_without_an_invariant_cannot_inherit_a_different_summary(self):
        guarded = {**V1, "status": "guarded", "guards": [
            {"type": "process_guard", "ref": "apps/test_merge.py::MergeTests.test_coordinator", "status": "proven"},
        ]}
        self.repo.lesson_file("a.json", guarded)
        self.repo.lesson_file("b.json", {**guarded, "run_id": "run-b"})
        data = plan(self.repo.root)
        data["clusters"][0]["canonical"]["summary"] = "Merge shard branches by hand."
        with self.assertRaisesRegex(GuardError, "only recorded claim"):
            self.apply(data)
        self.assertEqual(lesson_set_digest(self.repo.root), data["lesson_set_digest"])

    def test_later_invalid_wording_changes_no_lessons(self):
        for index in range(4):
            self.repo.lesson_file(f"{index}.json", {**V1, "run_id": f"run-{index}"})
        ids = sorted(lesson["id"] for _, lesson in iter_lessons(self.repo.root, drafts=False))
        data = plan(self.repo.root)
        data["clusters"] = [
            {"sources": ids[:2], "canonical": {"summary": "First cluster"}},
            {"sources": ids[2:], "canonical": {"summary": "Second cluster", "invariant": 43}},
        ]
        with self.assertRaisesRegex(GuardError, "invariant must be text"):
            self.apply(data)
        self.assertEqual(lesson_set_digest(self.repo.root), data["lesson_set_digest"])

    def test_missing_superseded_source_is_not_a_completed_application(self):
        removed = self.repo.lesson_file("a.json", V1)
        self.repo.lesson_file("b.json", {**V1, "run_id": "run-b"})
        data = plan(self.repo.root)
        self.assertTrue(self.apply(data)["applied"])
        self.assertTrue(self.apply(data)["already_applied"])
        removed.unlink()
        with self.assertRaisesRegex(GuardError, "stale consolidation plan"):
            self.apply(data)

    def test_edited_plan_cannot_merge_disjoint_lesson_scopes(self):
        self.repo.lesson_file("a.json", {**V1, "applies_to": ["apps/**"]})
        self.repo.lesson_file("b.json", {**V1, "run_id": "run-b", "applies_to": ["tools/**"]})
        ids = sorted(lesson["id"] for _, lesson in iter_lessons(self.repo.root, drafts=False))
        data = plan(self.repo.root)
        data["clusters"] = [{"sources": ids, "canonical": {"summary": "Edited group"}}]
        data["retire"] = []
        with self.assertRaisesRegex(GuardError, "disjoint scopes"):
            self.apply(data)
        self.assertEqual(lesson_set_digest(self.repo.root), data["lesson_set_digest"])

    def test_interrupted_apply_blocks_briefs_and_resumes_exactly_once(self):
        source = self.repo.lesson_file("a.json", V1)
        self.repo.lesson_file("b.json", {**V1, "run_id": "run-b"})
        data = plan(self.repo.root)
        write = consolidation_writes.atomic_write_json

        def interrupt_after_publication(path, payload):
            write(path, payload)
            if path.name.startswith("consolidated-"):
                raise OSError("simulated interruption after first durable lesson")

        with patch.object(consolidation_writes, "atomic_write_json", side_effect=interrupt_after_publication):
            with self.assertRaisesRegex((OSError, GuardError), "simulated interruption"):
                self.apply(data)
        for read in (lambda: plan(self.repo.root), lambda: matching_lessons(self.repo.root, [])):
            with self.assertRaises(GuardError):
                read()

        altered = {**data, "clusters": [{**data["clusters"][0], "canonical": {"summary": "Different plan"}}]}
        with self.assertRaises(GuardError):
            self.apply(altered)

        original = source.read_bytes()
        source.write_bytes(original + b" ")
        with self.assertRaises(GuardError):
            self.apply(data)
        self.assertEqual(source.read_bytes(), original + b" ")
        source.write_bytes(original)

        completed = self.apply(data)
        self.assertTrue(completed["applied"])
        self.assertEqual(len(completed["written"]), 1)
        (canonical,) = matching_lessons(self.repo.root, [])
        self.assertEqual(len(canonical["occurrences"]), 2)
        self.assertTrue(self.apply(data)["already_applied"])

    def test_edit_during_write_preparation_is_not_overwritten(self):
        self.repo.lesson_file("a.json", V1)
        self.repo.lesson_file("b.json", {**V1, "run_id": "run-b"})
        data = plan(self.repo.root)
        canonical = consolidate._canonical

        def record_another_observation(group):
            self.repo.lesson_file("a.json", {**V1, "evidence": "additional observation"})
            return canonical(group)

        with patch.object(consolidate, "_canonical", side_effect=record_another_observation):
            with self.assertRaises(GuardError):
                self.apply(data)
        lessons = {path.name: lesson for path, lesson in iter_lessons(self.repo.root, drafts=False)}
        self.assertEqual(set(lessons), {"a.json", "b.json"})
        self.assertEqual(lessons["a.json"]["evidence"], "additional observation")
        self.assertEqual({lesson["status"] for lesson in lessons.values()}, {"active"})


if __name__ == "__main__":
    unittest.main()
