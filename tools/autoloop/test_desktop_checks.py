"""Red proofs for the desktop workflow guards."""

from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
import json
import os
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

TOOLS = Path(__file__).resolve().parents[1]
if str(TOOLS) not in sys.path:
    sys.path.insert(0, str(TOOLS))

from autoloop.check_tools import run_shard_check_command
from autoloop.cli import main
from autoloop.desktop_checks import desktop_check_issues, require_desktop_fast_check
from autoloop.guard import GuardError
from autoloop.leases import acquire_lease, lease_status
from autoloop.static_rules import evaluate_file_map

ROOT = TOOLS.parent
RUN_ID = "desktop-web-parity-20261202"
CHECKPOINT = f".autoloop/runs/{RUN_ID}.json"
RULES = ROOT / ".autoloop/rules"
GOOD_CHECK = r'python lint.py && cd /d "desktop-frontend" && call ".\cargo-msvc.cmd" cargo test --locked'


class DesktopCheckTests(unittest.TestCase):
    def test_check_refuses_frozen_bare_cargo_and_static_rule_flags_checkpoint(self):
        bad = (RULES / "fixtures/desktop-frozen-checks" / CHECKPOINT).read_bytes()
        violations = evaluate_file_map(RULES, {CHECKPOINT: bad})
        self.assertTrue(any(v.rule_id == "desktop-frozen-checks" and v.path == CHECKPOINT for v in violations))
        contract = json.loads(bad)
        state = {"shards": {"native": {"status": "in_progress"}}, "contract_sha256": "frozen", "base_sha": "base"}
        with (
            patch("autoloop.cli.load_verified_local_contract", return_value=(state, contract)),
            patch("autoloop.cli.git_rev_parse", return_value="head"),
            patch("autoloop.cli.run_shadow"),
            patch("autoloop.cli.materialize_tooling") as tooling,
            redirect_stderr(StringIO()) as stderr,
        ):
            exit_code = main(["--repo", str(ROOT), "check", "--run-id", RUN_ID, "--shard", "native"])
        self.assertNotEqual(exit_code, 0)
        self.assertIn(r".\cargo-msvc.cmd", stderr.getvalue())
        tooling.assert_not_called()

        contract["shards"]["native"]["checks"] = [GOOD_CHECK]
        fixed = evaluate_file_map(RULES, {CHECKPOINT: json.dumps(contract).encode()})
        self.assertFalse(any(v.rule_id == "desktop-frozen-checks" for v in fixed))

    def test_wrapper_cannot_be_replaced_by_a_noop_or_added_next_to_bare_cargo(self):
        for commands in (
            [],
            ["python checker.py"],
            [r'cd desktop-frontend && echo .\cargo-msvc.cmd cargo test'],
            [r'.\cargo-msvc.cmd cargo test'],
            ["cd desktop-frontend && cargo-msvc.cmd cargo test"],
            [GOOD_CHECK, "cargo test"],
        ):
            with self.subTest(commands=commands):
                shard = {"allowed_paths": ["desktop-frontend/crates/**"], "checks": commands}
                self.assertTrue(desktop_check_issues(shard, run_id=RUN_ID, revision=7))

        oracle = {"allowed_paths": ["desktop-frontend/e2e/**"], "checks": ["python -m unittest discover"]}
        self.assertEqual(desktop_check_issues(oracle, run_id=RUN_ID, revision=7), [])

    def test_desktop_cargo_overrides_shared_target_and_refuses_explicit_redirection(self):
        with (
            patch.dict(os.environ, {"CARGO_TARGET_DIR": "shared"}),
            patch("autoloop.check_tools.subprocess.run") as run,
        ):
            run_shard_check_command(GOOD_CHECK, ROOT, desktop=True)
        self.assertEqual(run.call_args.kwargs["env"]["CARGO_TARGET_DIR"], str(ROOT / "desktop-frontend/target"))
        for override in ("--target-dir ../shared", '--config "build.target-dir=shared"'):
            with self.subTest(override=override):
                shard = {"allowed_paths": ["desktop-frontend/crates/**"], "checks": [f"{GOOD_CHECK} {override}"]}
                self.assertIn("worktree-local target directory", desktop_check_issues(
                    shard, run_id=RUN_ID, revision=7,
                )[0])

    def test_release_check_holds_host_lease_caps_jobs_and_refuses_contention(self):
        command = GOOD_CHECK + " --profile=release"
        shard = {"allowed_paths": ["desktop-frontend/crates/**"], "checks": [command + " -j8"]}
        self.assertIn("job cap", desktop_check_issues(shard, run_id=RUN_ID, revision=7)[0])
        with TemporaryDirectory() as directory, patch(
            "autoloop.leases.resource_lock_dir", return_value=Path(directory),
        ), patch("autoloop.check_tools.subprocess.run") as run:
            acquire_lease("cargo-release", "another-worker")
            with self.assertRaisesRegex(GuardError, "leased by"):
                run_shard_check_command(command, ROOT, desktop=True)
            run.assert_not_called()

        def fail_under_lease(*_args, **kwargs):
            self.assertEqual(kwargs["env"]["CARGO_BUILD_JOBS"], "2")
            self.assertEqual(lease_status("cargo-release")["holder"]["pid"], os.getpid())
            raise OSError("simulated build failure")

        with TemporaryDirectory() as directory, patch(
            "autoloop.leases.resource_lock_dir", return_value=Path(directory),
        ), patch("autoloop.check_tools.subprocess.run", side_effect=fail_under_lease):
            with self.assertRaisesRegex(OSError, "simulated build failure"):
                run_shard_check_command(command, ROOT, desktop=True)
            self.assertIsNone(lease_status("cargo-release")["holder"])

    def test_functional_work_cannot_acquire_perf_lease(self):
        args = ["--repo", str(ROOT), "lease", "acquire", "--resource", "khitmee-perf", "--owner", "worker"]
        with (
            patch("autoloop.cli.resource_lock_dir"),
            patch("autoloop.cli.acquire_lease", return_value={}) as acquire,
            redirect_stderr(StringIO()) as stderr,
            redirect_stdout(StringIO()),
        ):
            self.assertNotEqual(main(args), 0)
            self.assertNotEqual(main([*args, "--purpose", "functional", "--compose-project", "oracle"]), 0)
            self.assertIn("--purpose perf", stderr.getvalue())
            acquire.assert_not_called()
            self.assertEqual(main([*args, "--purpose", "timing"]), 0)
            acquire.assert_called_once()

    def test_fast_check_skip_only_for_individual_non_policy_desktop_checks(self):
        protected = ["tools/autoloop/**"]
        require_desktop_fast_check(skip=True, integrated=False, changed_paths=["desktop-frontend/file.rs"],
                                   policy_globs=protected)
        for integrated, paths in ((True, []), (False, ["tools/autoloop/cli.py"]),
                                  (False, [".claude/skills/autoloop/SKILL.md"])):
            with self.subTest(integrated=integrated, paths=paths):
                with self.assertRaisesRegex(GuardError, "without policy changes"):
                    require_desktop_fast_check(skip=True, integrated=integrated, changed_paths=paths,
                                               policy_globs=protected)
                require_desktop_fast_check(skip=False, integrated=integrated, changed_paths=paths,
                                           policy_globs=protected)
