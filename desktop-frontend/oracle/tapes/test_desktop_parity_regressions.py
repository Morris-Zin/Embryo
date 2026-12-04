"""Regression coverage for the desktop replay merge gate."""

import importlib.util
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
from tempfile import TemporaryDirectory
from textwrap import dedent
import unittest
from unittest.mock import patch

import ci_artifact
import impact
import ratchet
from replay_server import Replay
from tape import SAVEDOCS, Store, canonical_json, digest, request_key


ROOT = Path(__file__).resolve().parents[3]
TOOLS = Path(__file__).resolve().parent
WORKFLOW = ROOT / ".github/workflows/desktop-oracle-tapes.yml"
SUPPORT = Path(".github/workflows/support/isolated-tape-replay.py")
JSON = "application/json"
PWSH = shutil.which("pwsh")


class ReplayGateTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(TemporaryDirectory()))

    def git(self, *args):
        return subprocess.run(
            ["git", "-c", "user.name=Replay Test", "-c", "user.email=replay@example.invalid",
             "-c", "commit.gpgsign=false", *args],
            cwd=self.root, check=True, capture_output=True, text=True,
        ).stdout.strip()

    def commit(self, message):
        self.git("add", "-A")
        self.git("commit", "-m", message)
        return self.git("rev-parse", "HEAD")

    def run_step(self, name, cwd=None, setup="", **env):
        step = self.workflow_step(name)
        run = re.search(r"^        run: \|\n((?:^ {10}[^\n]*\n|^\n(?= {10}))+)",
                        step, flags=re.MULTILINE)
        self.assertIsNotNone(run, name)
        script = self.root.parent / f"{self.root.name}-step.ps1"
        self.addCleanup(script.unlink, missing_ok=True)
        script.write_text("$ErrorActionPreference = 'Stop'\n" + dedent(setup) + dedent(run[1]),
                          encoding="utf-8")
        return subprocess.run([PWSH, "-NoProfile", "-File", str(script)], cwd=cwd or self.root,
                              env={**os.environ, **env}, capture_output=True, text=True, timeout=30)

    def workflow_step(self, name):
        workflow = WORKFLOW.read_text(encoding="utf-8")
        steps = re.split(r"^      - name: ", workflow, flags=re.MULTILINE)
        return next(step for step in steps if step.startswith(name + "\n"))

    @unittest.skipUnless(PWSH, "PowerShell is required for the replay job step")
    def test_base_checkout_rejects_candidate_only_wrapper_and_isolates_fallback_build(self):
        self.git("init")
        tools = self.root / "desktop-frontend/oracle/tapes"
        tools.mkdir(parents=True)
        for tool in ("impact.py", "ratchet.py"):
            (tools / tool).touch()
        (tools / "build_ci.ps1").write_text(dedent("""\
            @{ cwd = (Get-Location).Path; cargo_home = $env:CARGO_HOME } | ConvertTo-Json
            $exe = Join-Path $env:CARGO_TARGET_DIR 'debug/khitmee-desktop.exe'
            New-Item -ItemType Directory -Force (Split-Path $exe) | Out-Null
            New-Item -ItemType File $exe | Out-Null
            """), encoding="utf-8")
        without_wrapper = self.commit("Base with tape tools only")
        wrapper = self.root / SUPPORT
        wrapper.parent.mkdir(parents=True)
        wrapper.write_text("# trusted base wrapper\n", encoding="utf-8")
        with_wrapper = self.commit("Base with trusted wrapper")
        wrapper.write_text("# candidate wrapper\n", encoding="utf-8")
        self.commit("Candidate supplies its own wrapper")

        runner = Path(self.enterContext(TemporaryDirectory()))
        trusted = runner / "tape-base-source"
        self.addCleanup(lambda: trusted.exists() and self.git("worktree", "remove", "--force", str(trusted)))
        env_file = runner / "step-env"
        env = {"GITHUB_WORKSPACE": str(self.root), "RUNNER_TEMP": str(runner), "GITHUB_ENV": str(env_file)}
        checkout = "Check out the exact PR base tooling"
        result = self.run_step(checkout, cwd=runner, PR_BASE=without_wrapper, **env)
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("The PR base lacks the trusted isolation wrapper.", result.stderr)
        self.assertFalse(env_file.exists())
        self.git("worktree", "remove", "--force", str(trusted))

        result = self.run_step(checkout, cwd=runner, PR_BASE=with_wrapper, **env)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        exported = dict(line.split("=", 1) for line in env_file.read_text(encoding="utf-8").splitlines())
        source = Path(exported["TAPE_SOURCE"]).resolve()
        self.assertEqual(source, trusted.resolve())
        self.assertEqual(Path(exported["TAPE_TOOLS"]).resolve(), source / "desktop-frontend/oracle/tapes")
        self.assertEqual((source / SUPPORT).read_text(encoding="utf-8"), "# trusted base wrapper\n")

        fallback = "Build the integration dev fallback"
        workdir = re.search(r"^        working-directory: \$\{\{ env\.TAPE_SOURCE \}\}(/[^\n]+)$",
                            self.workflow_step(fallback), flags=re.MULTILINE)
        self.assertIsNotNone(workdir, "fallback build must work from the trusted source")
        result = self.run_step(fallback, cwd=source / workdir[1].lstrip("/"),
                               CARGO_HOME=str(self.root / ".cargo"), **env, **exported)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        build = json.loads(result.stdout)
        self.assertEqual(Path(build["cwd"]).resolve(), source / "desktop-frontend")
        self.assertEqual(Path(build["cargo_home"]).resolve(), runner.resolve() / "oracle-integration-cargo")
        for path in build.values():
            self.assertFalse(Path(path).resolve().is_relative_to(self.root.resolve()), path)

    @unittest.skipUnless(PWSH, "PowerShell is required for the replay job step")
    def test_replay_corpus_step_exports_base_when_candidate_removes_an_object(self):
        self.git("init")
        committed = self.root / ci_artifact.COMMITTED_CORPUS
        oracle = {"frappe": "16.test", "erpnext": "16.test", "site": "a" * 64}
        store = Store(committed)
        object_id = store.put("http", b'{"data":"base"}')
        store.write_manifest(oracle, {}, {})
        # Write just the committed corpus to this repository.
        base = self.commit("Record an integration corpus")
        for file in committed.rglob("*"):
            if file.is_file() and file.name != "manifest.json":
                file.unlink()
        candidate = self.commit("Drop a corpus object in the candidate")
        result = self.run_step(
            "Load the trusted synthetic oracle corpus", TAPE_TOOLS=str(TOOLS),
            PR_BASE=base, GITHUB_SHA=candidate, GITHUB_REPOSITORY="example/desk", GITHUB_ACTIONS="true",
            **dict.fromkeys(ci_artifact.ORACLE_VARIABLES.values(), ""),
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        restored = Store(self.root / "corpus")
        self.assertEqual(restored.manifest()["oracle"], oracle)
        self.assertTrue(restored.path("http", object_id).is_file(), "PR base corpus object was omitted")
        self.assertEqual(restored.read("http", object_id), b'{"data":"base"}')

    def test_freshness_uses_committed_bytes_after_successful_run_artifact_expires(self):
        committed = self.root / "committed"
        store = Store(committed)
        object_id = store.put("http", b"committed fixture bytes")
        store.write_manifest({"site": "b" * 64}, {}, {})
        repo = "example/desk"
        runs = [{"id": 42, "event": "schedule", "head_branch": "integration",
                 "conclusion": "success", "head_repository": {"full_name": repo}}]
        out = self.root / "previous"
        with (patch.object(ci_artifact, "COMMITTED_CORPUS", committed),
              patch.object(ci_artifact, "workflow_runs", return_value=runs),
              patch.object(ci_artifact, "gh", return_value=json.dumps({
                  "artifacts": [{"name": "synthetic-oracle-tapes", "expired": True}],
              })) as gh):
            self.assertTrue(ci_artifact.freshness(repo, out, "integration"))
        gh.assert_called_once_with("api", "repos/example/desk/actions/runs/42/artifacts?name=synthetic-oracle-tapes")
        self.assertEqual(Store(out).read("http", object_id), b"committed fixture bytes")

    def test_saved_document_supersedes_stale_bootstrap_and_repeated_resource_reads(self):
        store = Store(self.root)
        original = {"doctype": "Sales Invoice", "name": "SINV-42", "remarks": "before"}
        saved = {**original, "remarks": "after"}
        read = request_key("GET", "/api/resource/Sales%20Invoice/SINV-42")
        write = request_key("POST", SAVEDOCS, canonical_json({"doc": saved, "action": "Save"}), JSON)

        def row(request, payload):
            return {"request": request, "response": {
                "status": 200, "headers": {"content-type": JSON},
                "body": store.put("http", canonical_json(payload)),
            }}

        # The same document is reachable through two recorded GET identities.
        alternate = request_key("GET", "/api/resource/Sales%20Invoice/SINV-42?fields=%5B%22name%22%5D")
        replay = Replay(store, {
            "bootstrap": [row(read, {"data": original})],
            "steps": [{"traffic": [row(alternate, {"data": original})]},
                      {"traffic": [row(write, {"docs": [saved]})]}],
        })
        replay.begin(0, bootstrap=True)
        for key in (read, alternate):
            self.assertEqual(json.loads(replay.dispatch(key)[2])["data"], original)
        replay.begin(1)
        self.assertEqual(replay.dispatch(write)[0], 200)
        for key in (read, alternate):
            status, _, body = replay.dispatch(key)
            self.assertEqual(status, 200)
            self.assertEqual(json.loads(body)["data"], saved)
        self.assertEqual([row["match"] for row in replay.requests(1)], ["step", "write_readback", "write_readback"])

    def test_partial_green_report_cannot_hide_a_deleted_base_id(self):
        existing = {name: {"name": name, "steps": []} for name in ("desk-list", "ledger-report")}
        plan = impact.plan_impact("base", existing, {"desk-list": existing["desk-list"]}, [],
                                  lambda *_: "report", {})
        self.assertEqual(plan["expected"], ["ledger-report"])
        result = {"status": "PASS", "unmatched_writes": []}
        base = {"scenarios": {"ledger-report": result}}
        candidate = {"scenarios": {"desk-list": result}}
        regressions, _ = ratchet.compare(base, candidate, plan)
        self.assertIn("ledger-report: missing candidate result (deleted or not replayed)", regressions)
        with self.assertRaisesRegex(ValueError, "Duplicate"):
            ratchet.parse_evidence('{"scenarios":{"ledger-report":{"status":"FAIL"},'
                                   '"ledger-report":{"status":"PASS"}}}')

    def test_nested_support_rename_selects_every_base_scenario(self):
        scenarios = {name: {"name": name, "steps": []} for name in ("ledger", "timeline")}
        paths = [r".github\workflows\support\desktop\old-helper.ps1", "docs/new-helper.ps1"]
        plan = impact.plan_impact("base", scenarios, scenarios, paths, lambda *_: "report", {})
        self.assertEqual(plan["expected"], ["ledger", "timeline"])
        self.assertFalse(plan["no_impact"])

    @unittest.skipUnless(PWSH, "PowerShell is required for the replay job step")
    def test_support_deletion_rejects_an_empty_trusted_selection(self):
        self.git("init")
        helper = self.root / ".github/workflows/support/desktop/check.ps1"
        helper.parent.mkdir(parents=True)
        helper.write_text("# test fixture\n", encoding="utf-8")
        for directory in ("desktop-frontend/e2e/scenarios", "desktop-frontend/oracle/crawler/scenarios"):
            folder = self.root / directory
            folder.mkdir(parents=True)
            (folder / "fixture.json").write_text("{}", encoding="utf-8")
        trusted = self.root.parent / f"{self.root.name}-trusted"
        tools = trusted / "desktop-frontend/oracle/tapes"
        # Model an older trusted selector that returns an empty plan.
        (self.root / "desktop-frontend/oracle/tapes").mkdir()
        e2e = self.root / "desktop-frontend/e2e"
        (e2e / "run.py").write_text("SCENARIO_DIRS = []\nscenario_archetype = None\n", encoding="utf-8")
        (e2e / "scenario.py").write_text("def load_scenarios(*args): return {}\nvalidate_scenario = None\n",
                                         encoding="utf-8")
        (self.root / "desktop-frontend/oracle/tapes/impact.py").write_text(dedent("""\
            import json
            def base_inventory(*args): return {}, {}
            def plan_impact(*args): return {"expected": [], "added": [], "no_impact": True}
            def canonical_json(data): return json.dumps(data).encode()
            def atomic_write(path, data): path.write_bytes(data)
            """), encoding="utf-8")
        base = self.commit("Add the support helper and older trusted loader")
        helper.unlink()
        candidate = self.commit("Remove the support helper")
        self.git("worktree", "add", "--detach", str(trusted), base)
        self.addCleanup(self.git, "worktree", "remove", "--force", str(trusted))
        result = self.run_step("Freeze the replay selection from the base revision", cwd=trusted,
                               TAPE_TOOLS=str(tools), PR_BASE=base, GITHUB_SHA=candidate)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("trusted selector returned no scenarios for a desktop change", result.stderr)

    @unittest.skipUnless(PWSH, "PowerShell is required for the replay job step")
    def test_selected_replay_seals_fresh_runner_evidence_and_protects_frozen_inputs(self):
        workspace = self.root / "candidate"
        workspace.mkdir()
        runner = self.root / "runner"
        trusted = runner / "trusted"
        wrapper = trusted / SUPPORT
        wrapper.parent.mkdir(parents=True)
        executable = trusted / "tape-build/khitmee-desktop.exe"
        executable.parent.mkdir()
        executable.touch()
        outputs = self.root / "outputs"
        acl_log = self.root / "acl-log"
        wrapper.write_text(dedent("""\
            import os
            from pathlib import Path
            import sys

            source, tools, executable, output = (Path(arg).resolve() for arg in sys.argv[1:5])
            assert sys.flags.isolated and Path.cwd().resolve() == source
            assert tools == source / "desktop-frontend/oracle/tapes"
            assert executable.parent != source / "tape-build"
            assert sys.argv[-2:] == ["--selection", "tape-selection.json"]
            assert output.parent == Path(os.environ["RUNNER_TEMP"]).resolve()
            assert sorted(file.name for file in output.iterdir()) == ["acl-probe"]
            (output / "report.json").write_bytes(output.name.encode())
            """), encoding="utf-8")
        setup = """
            function Write-Output {}
            function New-LocalUser { @{ SID = @{ Value = 'S-1-5-21-123' } } }
            function Remove-LocalUser {}
            function Get-LocalGroup { 'Users' }
            function Get-LocalGroupMember { @{ SID = @{ Value = 'S-1-5-21-123' } } }
            function Add-LocalGroupMember {}
            function icacls.exe {
                if ('/deny' -in $args) { $args[0] >> $env:TEST_ACL_LOG }
                $global:LASTEXITCODE = 0
            }
            """
        previous = None
        for _ in range(2):
            outputs.write_text("", encoding="utf-8")
            acl_log.write_text("", encoding="utf-8")
            result = self.run_step(
                "Replay selected Desk scenarios", cwd=trusted, setup=setup,
                GITHUB_WORKSPACE=str(workspace), RUNNER_TEMP=str(runner), RUNNER_TOOL_CACHE=str(self.root),
                TAPE_SOURCE=str(trusted), TAPE_TOOLS=str(trusted / "desktop-frontend/oracle/tapes"),
                SystemDrive=str(self.root), GITHUB_OUTPUT=str(outputs), PR_BASE="base-id",
                TEST_ACL_LOG=str(acl_log),
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            evidence = dict(line.split("=", 1) for line in outputs.read_text(encoding="utf-8").splitlines())
            report = Path(evidence["report-path"])
            self.assertEqual(report.parent.parent.resolve(), runner.resolve())
            self.assertNotEqual(report, previous)
            self.assertEqual(evidence["report-sha256"].lower(), digest(report.read_bytes()))
            protected = acl_log.read_text(encoding="utf-8").splitlines()
            resolved = {str(Path(entry).resolve()) for entry in protected}
            self.assertTrue({str(path.resolve()) for path in (report.parent, trusted, workspace)} <= resolved)
            previous = report

    @unittest.skipUnless(PWSH, "PowerShell is required for the replay job step")
    def test_verdict_uses_frozen_paths_and_rejects_changed_bytes_before_ratchet(self):
        workflow = WORKFLOW.read_text(encoding="utf-8")
        freeze = workflow.index("name: Freeze the verdict inputs before running candidate code")
        replay = workflow.index("name: Replay selected Desk scenarios")
        baseline = workflow.index("name: Restore the exact integration baseline")
        self.assertLess(baseline, freeze)
        self.assertLess(freeze, replay)
        self.assertIn('"$env:TAPE_TOOLS/ci_artifact.py" baseline --branch $env:PR_BASE_BRANCH --head $env:PR_BASE',
                      workflow[baseline:freeze])
        self.assertIn("${{ env.TAPE_SOURCE }}/tape-selection.json", workflow[freeze:replay])
        self.assertIn("${{ env.TAPE_SOURCE }}/tape-baseline/baseline.json", workflow[freeze:replay])
        report = self.root / "candidate-report/report.json"
        report.parent.mkdir()
        base_tool = self.root / "desktop-frontend/oracle/tapes/ratchet.py"
        base_tool.parent.mkdir(parents=True)
        base_tool.write_text("import json, sys\nprint(json.dumps(sys.argv[1:]))\n", encoding="utf-8")
        sealed = b'{"scenario":"desk-list"}\n'
        report.write_bytes(sealed)
        env = {"CANDIDATE_REPORT_SHA256": digest(sealed), "PR_BASE": "base-id", "PR_HEAD": "candidate-id"}
        step = "Compare the candidate report with the frozen base selection"
        result = self.run_step(step, **env)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(json.loads(result.stdout), [
            "--report", "candidate-report/report.json", "--revision", "candidate-id",
            "--baseline", "verdict-inputs/tape-baseline/baseline.json", "--base-revision", "base-id",
            "--selection", "verdict-inputs/tape-selection.json",
        ])
        report.write_bytes(sealed + b"\n")
        result = self.run_step(step, **env)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout, "")
        self.assertIn("SHA-256 differs", result.stderr)

    def test_isolated_launcher_drops_tooling_paths_and_detects_removed_base_input(self):
        spec = importlib.util.spec_from_file_location("parity_isolation", ROOT / SUPPORT)
        isolation = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(isolation)
        trusted = self.root / "trusted"
        trusted.mkdir()
        selection = trusted / "tape-selection.json"
        selection.write_bytes(b'{"expected":["desk-list"]}')
        (trusted / "desktop-state.json").write_bytes(b"{}")
        executable = self.root / "khitmee-desktop.exe"
        with patch.dict(os.environ, {"SystemRoot": "C:/Windows", "ProgramFiles": "C:/Program Files"}):
            launcher = isolation.Launcher(self.root, "test-account", "test-sid", "test-password", executable)
        with patch.object(launcher, "start") as start:
            launcher.popen([str(executable), "/app/gl-entry"], cwd=trusted, stdout=None, stderr=None,
                           env={"TAPE_TOOLS": str(trusted), "PYTHONPATH": str(trusted),
                                "TEMP": str(trusted), "SLINT_BACKEND": "software"})
            self.assertEqual(start.call_args.args[1], {"SLINT_BACKEND": "software"})
        def remove_base_input():
            selection.unlink()
            return 0

        with self.assertRaisesRegex(RuntimeError, "base replay worktree changed"):
            isolation.run_checked(trusted, remove_base_input)


if __name__ == "__main__":
    unittest.main()
