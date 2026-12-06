"""Local regressions for the opt-in GitHub workflow template."""

from __future__ import annotations

import os
import re
import subprocess
import sys
import tempfile
import unittest
from itertools import takewhile
from pathlib import Path
from textwrap import dedent

ROOT = Path(__file__).resolve().parents[2]
TOOLS = ROOT / "tools"
if str(TOOLS) not in sys.path:
    sys.path.insert(0, str(TOOLS))

from _test_bash import find_bash, run_script

BASH_BIN = find_bash()
TEMPLATE_PATH = ROOT / "tools/autoloop/portable/github/autoloop-gate.yml"
EMBRYO_PATH = ROOT / ".github/workflows/autoloop-gate.yml"
RETRACT_TEMPLATE_PATH = ROOT / "tools/autoloop/portable/github/autoloop-status-retract.yml"
RETRACT_EMBRYO_PATH = ROOT / ".github/workflows/autoloop-status-retract.yml"


def step_script(workflow: str, name: str) -> str:
    step = workflow.split(f"name: {name}\n", 1)[1]
    body = step.split("        run: |\n", 1)[1].splitlines()
    lines = takewhile(lambda line: not line.strip() or line.startswith("          "), body)
    return dedent("\n".join(lines)).strip() + "\n"


class PortableHostedWorkflowTests(unittest.TestCase):
    def setUp(self) -> None:
        self.workflow = TEMPLATE_PATH.read_text(encoding="utf-8")
        self.original = EMBRYO_PATH.read_text(encoding="utf-8")

    @unittest.skipUnless(BASH_BIN, "requires native Bash (Git Bash on Windows)")
    def test_all_run_steps_parse(self) -> None:
        names = re.findall(r"^ {6,8}(?:- )?name: (.+)$", self.workflow, flags=re.MULTILINE)
        parsed = 0
        for name in names:
            step = self.workflow.split(f"name: {name}\n", 1)[1].split("\n      - ", 1)[0]
            if "        run: |\n" not in step:
                continue
            parsed += 1
            with self.subTest(step=name):
                result = run_script(BASH_BIN, step_script(self.workflow, name), syntax_only=True)
                self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(parsed, self.workflow.count("        run: |\n"))

    def test_frozen_shard_and_finalize_use_same_authority_as_embryo(self) -> None:
        shard_step = "Verify committed tree hash and execute frozen shard checks"
        expected_shard = (
            step_script(self.original, shard_step)
            .replace('sys.path.insert(0, "trusted-tools/tools")\n', "")
            .replace('"trusted-tools/tools/autoloop/cli.py",', '"-I",\n        "-m",\n        "autoloop.cli",')
        )
        self.assertEqual(step_script(self.workflow, shard_step), expected_shard)

        finalize_step = "Finalize trusted integrity verification"
        expected_finalize = (
            step_script(self.original, finalize_step)
            .replace("python -B tools/autoloop/cli.py", "python -I -B -m autoloop.cli --repo trusted-repo")
            .replace("${{ github.repository }}", "${REPOSITORY}")
        )
        self.assertEqual(step_script(self.workflow, finalize_step), expected_finalize)

    @unittest.skipUnless(BASH_BIN, "requires native Bash (Git Bash on Windows)")
    def test_retract_workflow_run_steps_parse(self) -> None:
        workflow = RETRACT_TEMPLATE_PATH.read_text(encoding="utf-8")
        for name in (
            "Mark autoloop-integrity failing on the live head",
            "Install portable recovery tooling when needed",
            "Restore autoloop-integrity only after a successful integrity job",
        ):
            with self.subTest(step=name):
                result = run_script(BASH_BIN, step_script(workflow, name), syntax_only=True)
                self.assertEqual(result.returncode, 0, result.stderr)

    def test_retract_workflow_has_write_capable_recovery_path(self) -> None:
        template = RETRACT_TEMPLATE_PATH.read_text(encoding="utf-8")
        embryo = RETRACT_EMBRYO_PATH.read_text(encoding="utf-8")
        self.assertEqual(template, embryo)
        self.assertIn("workflow_run:", template)
        self.assertIn('workflows: ["Autoloop Gate"]', template)
        self.assertIn("recover-verified-green:", template)
        self.assertIn("recover-status-latch", template)
        self.assertIn("actions: read", template)
        self.assertIn("statuses: write", template)
        recovery = template.split("recover-verified-green:", 1)[1]
        self.assertIn("ref: ${{ github.event.repository.default_branch }}", recovery)
        self.assertIn("--run-id", recovery)
        self.assertIn("--head-sha", recovery)
        self.assertNotIn("github.event.pull_request.head.sha", recovery)

    def test_embryo_finalize_is_the_terminal_integrity_step(self) -> None:
        jobs = dict(
            re.findall(r"^  (autoloop-[\w-]+):\n(.*?)(?=^  autoloop-[\w-]+:\n|\Z)",
                       self.original, flags=re.MULTILINE | re.DOTALL)
        )
        integrity = jobs["autoloop-integrity"]
        self.assertIn("--publish-status-context autoloop-integrity", integrity)
        self.assertNotIn("Report Phase 2 shadow verification", integrity)
        self.assertIn("autoloop-shadow-verification", jobs)

    def test_token_permissions_and_artifacts_are_scoped(self) -> None:
        jobs = dict(
            re.findall(r"^  (autoloop-[\w-]+):\n(.*?)(?=^  autoloop-[\w-]+:\n|\Z)",
                       self.workflow, flags=re.MULTILINE | re.DOTALL)
        )
        for name in ("autoloop-candidate-checks", "autoloop-shard-checks"):
            self.assertIn("    permissions: {}\n", jobs[name])
            self.assertNotIn("github.token", jobs[name])
        self.assertIn("      - *check_pr_refs\n", jobs["autoloop-integrity"])
        self.assertIn("name: autoloop-shard-att-${{ github.run_attempt }}-", jobs["autoloop-shard-checks"])
        self.assertIn("pattern: autoloop-shard-att-${{ github.run_attempt }}-*", jobs["autoloop-integrity"])
        self.assertIn('"--require-hashes", "--only-binary=:all:"', self.workflow)

    @unittest.skipUnless(BASH_BIN, "requires native Bash (Git Bash on Windows)")
    def test_trusted_ref_binding_without_github(self) -> None:
        root = Path(self.enterContext(tempfile.TemporaryDirectory(prefix="autoloop-hosted-refs-")))
        source = root / "source"
        remote = root / "remote.git"
        trusted = root / "trusted-repo"
        subprocess.run(["git", "init", "-b", "trunk", str(source)], capture_output=True, check=True)

        def git(repo: Path, *args: str) -> str:
            return subprocess.check_output(["git", "-C", str(repo), *args], text=True, stderr=subprocess.PIPE).strip()

        def commit(repo: Path, message: str) -> str:
            git(repo, "-c", "user.name=Autoloop", "-c", "user.email=autoloop@example.org",
                "commit", "--no-gpg-sign", "--allow-empty", "-m", message)
            return git(repo, "rev-parse", "HEAD")

        base_sha = commit(source, "trusted base")
        git(source, "switch", "-c", "candidate")
        head_sha = commit(source, "candidate")
        updated_head = commit(source, "updated head")
        git(source, "switch", "trunk")
        git(source, "clone", "--bare", ".", str(remote))
        git(remote, "update-ref", "refs/pull/9/head", head_sha)
        git(source, "clone", str(remote), str(trusted))
        git(trusted, "checkout", "--detach", base_sha)

        script = step_script(self.workflow, "Verify and fetch exact PR base and head refs")
        event = {
            "BASE_REF": "trunk",
            "BASE_SHA": base_sha,
            "DEFAULT_BRANCH": "trunk",
            "GH_TOKEN": "",
            "HEAD_REPO": "testing/other-project",
            "HEAD_SHA": head_sha,
            "PR_NUMBER": "9",
            "REPOSITORY": "testing/other-project",
        }

        def check(**overrides: str) -> subprocess.CompletedProcess[str]:
            return run_script(BASH_BIN, script, cwd=trusted, env={**os.environ, **event, **overrides})

        valid = check()
        self.assertEqual(valid.returncode, 0, valid.stderr)

        fork = check(HEAD_REPO="elsewhere/other-project")
        self.assertEqual(fork.returncode, 3, fork.stderr)
        self.assertIn("same-repository PR", fork.stderr)

        git(remote, "update-ref", "refs/pull/9/head", updated_head)
        stale_head = check()
        self.assertEqual(stale_head.returncode, 3, stale_head.stderr)
        self.assertIn("event head does not match", stale_head.stderr)

        advanced_base = commit(source, "default branch moves")
        git(source, "push", str(remote), f"{advanced_base}:refs/heads/trunk")
        stale_base = check(HEAD_SHA=updated_head)
        self.assertEqual(stale_base.returncode, 3, stale_base.stderr)
        self.assertIn("event base does not match", stale_base.stderr)


if __name__ == "__main__":
    unittest.main()
