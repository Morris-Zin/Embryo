"""Offline tests for the TLC runner: no Java or network needed (ADR 0012 §4)."""

from __future__ import annotations

import io
import os
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest.mock import patch

TOOLS = Path(__file__).resolve().parents[1]
if str(TOOLS) not in sys.path:
    sys.path.insert(0, str(TOOLS))

from tla import check

PASS_OUTPUT = "Model checking completed. No error has been found.\n"
VIOLATION_OUTPUT = "Error: Invariant NoDoublePost is violated.\n"


class RunnerTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.specs = Path(self._tmp.name) / "specs"
        self.specs.mkdir()

    def write_spec(self, name, *configs):
        (self.specs / f"{name}.tla").write_text("---- MODULE x ----\n====\n", encoding="utf-8")
        for config in configs:
            (self.specs / config).write_text("INVARIANT Inv\n", encoding="utf-8")

    def run_with(self, outputs):
        """outputs: config file name -> (returncode, TLC output)."""

        def fake_tlc(_java, _jar, _spec, config):
            code, text = outputs[config.name]
            return subprocess.CompletedProcess([], code, text, "")

        out, err = io.StringIO(), io.StringIO()
        with (
            patch.object(check, "SPEC_DIR", self.specs),
            patch.object(check, "java_major_version", return_value=("java", 21)),
            patch.object(check, "ensure_tla2tools", return_value=Path("tla2tools.jar")),
            patch.object(check, "run_tlc", side_effect=fake_tlc),
            redirect_stdout(out),
            redirect_stderr(err),
        ):
            code = check.check_specs(None)
        return code, out.getvalue()

    def test_passing_model_and_caught_bug_config_succeed(self):
        self.write_spec("Posting", "Posting.cfg", "Posting.bug-no-fence.cfg")
        code, out = self.run_with({"Posting.cfg": (0, PASS_OUTPUT), "Posting.bug-no-fence.cfg": (12, VIOLATION_OUTPUT)})
        self.assertEqual(code, 0, out)

    def test_bug_config_that_passes_is_a_vacuity_failure(self):
        self.write_spec("Posting", "Posting.cfg", "Posting.bug-no-fence.cfg")
        code, out = self.run_with({"Posting.cfg": (0, PASS_OUTPUT), "Posting.bug-no-fence.cfg": (0, PASS_OUTPUT)})
        self.assertEqual(code, 1)
        self.assertIn("vacuity guard", out)

    def test_bug_config_that_fails_to_parse_is_not_a_caught_bug(self):
        self.write_spec("Posting", "Posting.cfg", "Posting.bug-no-fence.cfg")
        code, _out = self.run_with({"Posting.cfg": (0, PASS_OUTPUT), "Posting.bug-no-fence.cfg": (1, "Error: parse error\n")})
        self.assertEqual(code, 1)

    def test_correct_model_that_violates_fails(self):
        self.write_spec("Posting", "Posting.cfg", "Posting.bug-no-fence.cfg")
        code, _out = self.run_with({"Posting.cfg": (12, VIOLATION_OUTPUT), "Posting.bug-no-fence.cfg": (12, VIOLATION_OUTPUT)})
        self.assertEqual(code, 1)

    def test_spec_without_a_bug_config_is_refused(self):
        self.write_spec("Posting", "Posting.cfg")
        code, out = self.run_with({"Posting.cfg": (0, PASS_OUTPUT)})
        self.assertEqual(code, 1)
        self.assertIn("vacuity-guard bug config", out)

    def test_missing_java_exits_two_and_never_succeeds(self):
        err = io.StringIO()
        with patch.object(check.shutil, "which", return_value=None), redirect_stderr(err):
            self.assertEqual(check.check_specs(None), 2)
        self.assertIn("Java 17+", err.getvalue())

    def test_jar_with_the_wrong_hash_is_refused(self):
        with tempfile.TemporaryDirectory() as cache, patch.dict(os.environ, {"KHITMEE_TLA_CACHE": cache}):
            Path(cache, f"tla2tools-{check.TLA2TOOLS_VERSION}.jar").write_bytes(b"not the pinned jar")
            with self.assertRaises(check.CheckError):
                check.ensure_tla2tools()

    def test_repository_specs_each_have_a_passing_and_a_bug_config(self):
        specs = sorted(check.SPEC_DIR.glob("*.tla"))
        self.assertTrue(specs)
        for spec in specs:
            expectations = {expectation for _config, expectation in check.configs_for(spec)}
            self.assertEqual(expectations, {"pass", "violation"}, spec.name)


if __name__ == "__main__":
    unittest.main()
