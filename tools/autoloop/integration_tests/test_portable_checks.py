"""Acceptance checks for repository drivers without a vendored Autoloop copy."""

from contextlib import redirect_stderr, redirect_stdout
import io
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

from autoloop.cli import main


class PortableCheckTests(unittest.TestCase):
    def setUp(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.repo = root / "sample project"
        self.repo.mkdir()
        self.git("init", "-b", "delivery")
        self.git("config", "user.name", "Test Maintainer")
        self.git("config", "user.email", "maintainer@example.invalid")
        self.write(".gitignore", ".autoloop/trusted-contracts/\n")
        self.write("module.txt", "working\n")

    def git(self, *args):
        return subprocess.check_output(["git", *args], cwd=self.repo, text=True, stderr=subprocess.STDOUT).strip()

    def write(self, path, content):
        destination = self.repo / path
        destination.parent.mkdir(parents=True, exist_ok=True)
        destination.write_text(content, encoding="utf-8", newline="\n")

    def commit(self, description):
        self.git("add", ".")
        self.git("commit", "-m", description)
        return self.git("rev-parse", "HEAD")

    def cli(self, *args):
        stdout, stderr = io.StringIO(), io.StringIO()
        with redirect_stdout(stdout), redirect_stderr(stderr):
            status = main(["--repo", str(self.repo), *args])
        return status, json.loads(stdout.getvalue() or "{}"), stderr.getvalue()

    def configure(self, driver=None):
        verification = {}
        if driver is not None:
            verification = {"driver": ".autoloop/checks.py", "tooling_paths": ["policy"]}
            self.write(".autoloop/checks.py", driver)
            self.write("policy/expected.py", 'CONTENT = "working\\n"\n')
        self.write(".autoloop/config.json", json.dumps({
            "schema_version": 1, "default_branch": "delivery", "trusted_owners": ["maintainer"],
            "verification": verification,
        }))
        return self.commit("configure project")

    def start(self, *extra):
        run = ("--run-id", "portable")
        status, state, error = self.cli("init", *run, "--goal", "Change module")
        self.assertEqual(status, 0, error)
        self.assertEqual(state["base_branch"], "delivery")
        for args in (
            ("complete-grill", *run, "--summary", "Bounded change", "--shard", "a=module.txt", *extra),
            ("lock", *run),
            ("start-shard", *run, "--shard", "a"),
        ):
            code, _, error = self.cli(*args)
            self.assertEqual(code, 0, error)
        return ("check", *run, "--shard", "a")

    def test_configured_driver_runs_from_trusted_snapshot_with_installed_core(self):
        base = self.configure(
            "from policy.expected import CONTENT\n"
            "def check(worktree, timings):\n"
            "    assert (worktree / 'module.txt').read_text() == CONTENT, 'unexpected module contents'\n"
            "    timings['project/unit'] = 0.0\n"
        )
        check = self.start()
        self.write("module.txt", "broken\n")
        self.commit("introduce defect")
        code, _, error = self.cli(*check)
        self.assertNotEqual(code, 0)
        self.assertIn("unexpected module contents", error)

        self.write("module.txt", "working\n")
        tip = self.commit("fix defect")
        code, result, error = self.cli(*check)
        self.assertEqual(code, 0, error)
        self.assertEqual(result["status"], "gate_passed")
        self.assertEqual(result["head_sha"], tip)

        self.commit("record local check evidence")
        code, hosted, error = self.cli("check-driver", "--worktree", str(self.repo), "--base-sha", base)
        self.assertEqual(code, 0, error)
        self.assertEqual(hosted["tooling"]["sha256"], result["tooling"]["sha256"])
        self.assertIn("project/unit", hosted["timings"])

        self.write("policy/expected.py", 'CONTENT = "broken\\n"\n')
        self.write(".autoloop/checks.py", "def check(worktree, timings):\n    pass\n")
        self.write("module.txt", "broken\n")
        self.commit("change candidate driver and its input")
        code, _, error = self.cli("check-driver", "--worktree", str(self.repo), "--base-sha", base)
        self.assertNotEqual(code, 0)
        self.assertIn("unexpected module contents", error)

    def test_portable_check_requires_driver_or_frozen_commands(self):
        self.configure()
        check = self.start()
        for flags in ((), ("--skip-fast-check",)):
            with self.subTest(flags=flags):
                code, _, error = self.cli(*check, *flags)
                self.assertNotEqual(code, 0)
                self.assertIn("repository verification driver or frozen shard checks", error)

    def test_portable_check_accepts_frozen_commands_without_a_driver(self):
        self.configure()
        command = f'a="{sys.executable}" -c "from pathlib import Path; assert Path(\'module.txt\').is_file()"'
        check = self.start("--shard-check", command)
        code, result, error = self.cli(*check)
        self.assertEqual(code, 0, error)
        self.assertEqual(result["status"], "gate_passed")
        self.assertFalse(result["tooling"]["fast_check_ran"])

    def test_driver_exit_zero_without_completion_is_not_success(self):
        base = self.configure("def check(worktree, timings):\n    raise SystemExit(0)\n")
        code, _, error = self.cli("check-driver", "--worktree", str(self.repo), "--base-sha", base)
        self.assertNotEqual(code, 0)
        self.assertIn("exited without completing its check", error)
