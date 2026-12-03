"""Guard proof results cannot overwrite the lessons changed while they ran."""

from __future__ import annotations

import unittest
from unittest.mock import patch

from autoloop import consolidation_writes, guards
from autoloop.consolidate import apply, plan
from autoloop.test_learning import V1, Repo


class GuardConsolidationTests(unittest.TestCase):
    def setUp(self):
        self.repo = Repo()
        self.addCleanup(self.repo.close)

    def test_attach_refuses_to_revive_a_source_superseded_during_proof(self):
        self.repo.lesson_file("source.json", V1)
        self.repo.lesson_file("duplicate.json", {**V1, "run_id": "another-run"})
        data = plan(self.repo.root)

        def proof(*args, **kwargs):
            # Proof execution must not hold the consolidation mutex.
            apply(self.repo.root, data)
            return {"status": "proven", "detail": "test passed"}

        with patch.object(guards, "verify_guard", side_effect=proof):
            with self.assertRaisesRegex(guards.GuardError, "lesson changed"):
                guards.attach_guard(self.repo.root, "source", guard_type="unit_test", ref="case.py::Test.test_rule")
        _path, source = guards.find_lesson(self.repo.root, "source")
        self.assertEqual(source["status"], "superseded")
        self.assertEqual(source["guards"], [])

    def test_recheck_does_not_revive_a_lesson_retired_during_proof(self):
        self.repo.lesson_file("source.json", {
            **V1,
            "schema": 2,
            "status": "guarded",
            "applies_to": ["deleted/**"],
            "guards": [{"type": "unit_test", "ref": "case.py::Test.test_rule", "status": "proven"}],
        })
        data = plan(self.repo.root)

        def proof(*args, **kwargs):
            apply(self.repo.root, data)
            return {"status": "active", "detail": "test failed"}

        with patch.object(guards, "verify_guard", side_effect=proof):
            with self.assertRaisesRegex(guards.GuardError, "lesson changed"):
                guards.verify_lessons(self.repo.root, wanted="source")
        _path, source = guards.find_lesson(self.repo.root, "source")
        self.assertEqual(source["status"], "retired")
        self.assertEqual(source["guards"][0]["status"], "proven")

    def test_pending_consolidation_blocks_guard_lookup_and_recheck(self):
        self.repo.lesson_file("source.json", V1)
        self.repo.lesson_file("duplicate.json", {**V1, "run_id": "another-run"})
        data = plan(self.repo.root)
        write = consolidation_writes.atomic_write_json

        def interrupt(path, payload):
            write(path, payload)
            if path.name.startswith("consolidated-"):
                raise OSError("simulated interruption")

        with patch.object(consolidation_writes, "atomic_write_json", side_effect=interrupt):
            with self.assertRaisesRegex((OSError, guards.GuardError), "interruption"):
                apply(self.repo.root, data)
        with self.assertRaisesRegex(guards.GuardError, "unfinished writes"):
            guards.find_lesson(self.repo.root, "source")
        with patch.object(guards, "verify_guard") as verify:
            with self.assertRaisesRegex(guards.GuardError, "unfinished writes"):
                guards.verify_lessons(self.repo.root)
            verify.assert_not_called()
        self.assertTrue(apply(self.repo.root, data)["applied"])


if __name__ == "__main__":
    unittest.main()
