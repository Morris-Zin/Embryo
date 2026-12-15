import hashlib
import importlib.util
import json
import unittest
import subprocess
import tempfile
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

ROOT = Path(__file__).resolve().parent


def load_foreign_load_module():
    spec = importlib.util.spec_from_file_location("foreign_load", ROOT / "foreign_load.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def load_fixture_restore_module():
    spec = importlib.util.spec_from_file_location("fixture_restore", ROOT / "fixture_restore.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def _materialization_block() -> str:
    """The qualify_2gb.sh block that materializes the candidate tree, verbatim."""
    source = (ROOT / "qualify_2gb.sh").read_text(encoding="utf-8").replace("\r\n", "\n")
    start = source.index('APP_TREE_MATERIALIZED="$ARTIFACT_DIR/app-tree-materialized"')
    end = source.index('echo "Candidate app tree evidence', start)
    return source[start:end]


class QualifyEntryPointTests(unittest.TestCase):
    def test_wsl_materialized_tree_is_removed_on_failure_and_success(self):
        import glob
        import os
        import shutil

        bash = shutil.which("bash")
        if bash is None or os.name != "posix":
            self.skipTest("needs a POSIX bash sharing this process's /tmp (the Linux gate host)")
        block = _materialization_block()
        for label, exit_code in (("failed preflight", 1), ("successful run", 0)):
            with self.subTest(label), tempfile.TemporaryDirectory() as td:
                root = Path(td)
                stub_bin = root / "bin"
                stub_bin.mkdir()
                # Stub python3 so app_tree.py "validation" fails or succeeds deterministically.
                (stub_bin / "python3").write_text(f"#!/bin/sh\nexit {exit_code}\n", encoding="utf-8", newline="\n")
                os.chmod(stub_bin / "python3", 0o755)
                (root / "artifacts").mkdir()
                driver = root / "driver.sh"
                driver.write_text(
                    "set -euo pipefail\n"
                    f'ARTIFACT_DIR="{root.as_posix()}/artifacts"\nAPP_TREE_METADATA="$ARTIFACT_DIR/app-tree.json"\n'
                    "REPO_ROOT=/mnt/c/fake-checkout\n"
                    f'SCRIPT_DIR="{root.as_posix()}"\nAPP_TREE=/mnt/c/fake-checkout/apps\nAPP_REF=""\n'
                    + block
                    + 'echo "$APP_TREE_MATERIALIZED_PARENT" > "$ARTIFACT_DIR/parent.txt"\nexit 0\n',
                    encoding="utf-8",
                    newline="\n",
                )
                before = set(glob.glob("/tmp/khitmee-seasonal-app-tree.*"))
                env = dict(os.environ, PATH=f"{stub_bin.as_posix()}{os.pathsep}{os.environ.get('PATH', '')}")
                result = subprocess.run([bash, str(driver)], capture_output=True, text=True, env=env)
                self.assertEqual(result.returncode, 2 if exit_code else 0, result.stderr)
                leaked = set(glob.glob("/tmp/khitmee-seasonal-app-tree.*")) - before
                self.assertEqual(leaked, set(), "materialized tree must be removed on every exit path")

    def test_early_term_while_materializing_exits_instead_of_continuing(self):
        import glob
        import os
        import shlex
        import shutil
        import time

        bash = shutil.which("bash")
        if bash is None or os.name != "posix":
            self.skipTest("needs a POSIX bash sharing this process's /tmp (the Linux gate host)")
        block = _materialization_block()
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            stub_bin = root / "bin"
            stub_bin.mkdir()
            (root / "artifacts").mkdir()
            ready = root / "artifacts" / "materializing"
            (stub_bin / "python3").write_text(
                f"#!/bin/sh\n: > {shlex.quote(ready.as_posix())}\nsleep 2\n",
                encoding="utf-8",
                newline="\n",
            )
            os.chmod(stub_bin / "python3", 0o755)
            driver = root / "driver.sh"
            driver.write_text(
                "set -euo pipefail\n"
                f'ARTIFACT_DIR="{root.as_posix()}/artifacts"\nAPP_TREE_METADATA="$ARTIFACT_DIR/app-tree.json"\n'
                "REPO_ROOT=/mnt/c/fake-checkout\n"
                f'SCRIPT_DIR="{root.as_posix()}"\nAPP_TREE=/mnt/c/fake-checkout/apps\nAPP_REF=""\n'
                + block
                + 'echo continued > "$ARTIFACT_DIR/continued"\nexit 0\n',
                encoding="utf-8",
                newline="\n",
            )
            before = set(glob.glob("/tmp/khitmee-seasonal-app-tree.*"))
            env = dict(os.environ, PATH=f"{stub_bin.as_posix()}{os.pathsep}{os.environ.get('PATH', '')}")
            proc = subprocess.Popen([bash, str(driver)], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, env=env)
            deadline = time.monotonic() + 5
            while time.monotonic() < deadline and not ready.exists():
                time.sleep(0.01)
            self.assertTrue(ready.exists(), "stub materializer did not signal readiness after trap installation")
            proc.terminate()
            _, stderr = proc.communicate(timeout=5)
            self.assertEqual(proc.returncode, 143, stderr)
            self.assertFalse((root / "artifacts" / "continued").exists())
            leaked = set(glob.glob("/tmp/khitmee-seasonal-app-tree.*")) - before
            self.assertEqual(leaked, set(), "materialized tree must be removed after an early TERM")

    def test_windows_lease_interop_and_lifecycle_are_fail_closed(self):
        source = (ROOT / "qualify_2gb.sh").read_text(encoding="utf-8")
        self.assertIn("python.exe", source)
        self.assertIn("wslpath", source)
        self.assertIn('LEASE_DOMAIN="windows-interop"', source)
        for resource in ('khitmee-perf', 'host-timing'):
            for action in ('acquire', 'renew', 'release'):
                self.assertIn(f'{action}_run_lease {resource}', source)
        self.assertLess(source.index('acquire_run_lease khitmee-perf'), source.index('acquire_run_lease host-timing'))
        self.assertIn('args=(--receipt-generation "$generation")', source)
        self.assertIn('lease-renew.failed', source)
        decision = (ROOT / "qualification_decision.py").read_text(encoding="utf-8")
        self.assertIn('lease_renewal_failed', decision)
        self.assertIn('trap cleanup EXIT', source)
        self.assertIn("trap 'exit 130' INT", source)
        self.assertIn("trap 'exit 143' TERM", source)
        self.assertLess(source.index('release_run_lease host-timing'),
                        source.index('qualification_series.py" seal-run'))
        self.assertIn('cannot use Windows lease interop', source)

    def test_foreign_load_is_recorded_and_marks_timing_invalid(self):
        source = (ROOT / "qualify_2gb.sh").read_text(encoding="utf-8")
        self.assertIn("foreign-load-start.json", source)
        self.assertIn("foreign-load-end.json", source)
        decision = (ROOT / "qualification_decision.py").read_text(encoding="utf-8")
        self.assertIn("foreign_load_start_count", decision)
        self.assertIn("foreign_load_end_count", decision)
        self.assertIn("'INVALID' if not timing_valid", decision)
        recorder = (ROOT / "foreign_load.py").read_text(encoding="utf-8")
        self.assertIn("other_running_containers", recorder)
        self.assertIn("foreign_containers", recorder)
        self.assertIn('BASELINE_PROJECTS = {"khitmee-erpnext"}', recorder)

    def test_foreign_duplicate_container_guard_and_temporary_crlf_fallback(self):
        source = (ROOT / "qualify_2gb.sh").read_text(encoding="utf-8")
        self.assertIn("foreign or duplicate khitmee-perf containers exist", source)
        self.assertIn("will not repair another actor's stack", source)
        self.assertIn("TEMPORARY CRLF fallback", source)
        self.assertIn("stats-collector.sh.lf-tmp", source)
        self.assertNotIn("\r", source)

    def test_foreign_load_classifies_live_baseline_separately_from_foreign_load(self):
        module = load_foreign_load_module()
        containers = [
            {"Id": "a"*64, "Name": "/khitmee-perf-backend-1", "Config": {"Image": "perf", "Labels": {"com.docker.compose.project": "khitmee-perf"}}, "State": {"Status": "running"}},
            {"Id": "b"*64, "Name": "/khitmee-erpnext-backend-1", "Config": {"Image": "live", "Labels": {"com.docker.compose.project": "khitmee-erpnext"}}, "State": {"Status": "running"}},
            {"Id": "c"*64, "Name": "/report-oracle-proof-backend-1", "Config": {"Image": "other", "Labels": {"com.docker.compose.project": "report-oracle-proof"}}, "State": {"Status": "running"}},
        ]
        responses = {"ps": "aaa" + chr(10) + "bbb" + chr(10) + "ccc" + chr(10), "inspect": json.dumps(containers)}
        original = module.docker
        def fake_docker(args):
            return responses["inspect"] if args[0] == "inspect" else responses["ps"]
        module.docker = fake_docker
        try:
            result = module.record()
        finally:
            module.docker = original
        self.assertEqual(result["other_running_count"], 2)
        self.assertEqual(result["baseline_count"], 1)
        self.assertEqual(result["foreign_count"], 1)
        self.assertEqual(result["foreign_containers"][0]["name"], "report-oracle-proof-backend-1")

    def test_supervisor_contract_uses_adr_guest_topology(self):
        source = (ROOT / "qualify_2gb.sh").read_text(encoding="utf-8")
        self.assertIn('run_bash_script "$PERF_ROOT/scripts/up.sh" --profile 2gb-guest >"$ARTIFACT_DIR/up.log"', source)
        startup_line = 'run_bash_script "$PERF_ROOT/scripts/up.sh" --profile 2gb-guest >"$ARTIFACT_DIR/up.log"'
        self.assertNotIn("--with-khitmee-ops", startup_line)
        self.assertNotIn("--profile 2gb-guest --with-khitmee-ops", source)
        self.assertIn('CGROUP_PARENT="/sys/fs/cgroup/khitmeeperf.slice"', source)
        self.assertNotIn("docker update --cpus", source)
        self.assertNotIn('runtime-${RUNTIME_PROFILE}', source)
        self.assertIn("legacy topology overrides", source)
        block = source[source.index("SEASONAL_COMPOSE_FILES=("):source.index("DEPLOY_COMPOSE_ARGS=()")]
        for token in (
            '"$DOCKER_DIR/compose.base.yaml"',
            '"$DOCKER_DIR/profile-2gb-guest.yaml"',
            '"$DOCKER_DIR/khitmee-ops-2gb.yaml"',
            '"$DOCKER_DIR/khitmee-ops-guest.yaml"',
            '"$SCRIPT_DIR/compose-observability.yaml"',
        ):
            self.assertIn(token, block)
        self.assertNotIn('"$DOCKER_DIR/profile-2gb.yaml"', block)
        self.assertLess(block.index("compose.base.yaml"), block.index("profile-2gb-guest.yaml"))
        self.assertLess(block.index("profile-2gb-guest.yaml"), block.index("khitmee-ops-2gb.yaml"))
        self.assertLess(block.index("khitmee-ops-2gb.yaml"), block.index("khitmee-ops-guest.yaml"))

        deploy = (ROOT / "deploy_candidate.py").read_text(encoding="utf-8")
        self.assertIn('SERVICES = ["backend", "cashier", "queue", "scheduler", "websocket"]', deploy)
        self.assertIn("khitmee-migration-readonly.yaml", deploy)
        observability = (ROOT / "compose-observability.yaml").read_text(encoding="utf-8")
        self.assertIn("cashier:", observability)
        self.assertIn("--access-logformat=%({x-k6-request-id}i)s", observability)
        self.assertIn("|%(r)s|%(s)s", observability)
        self.assertNotIn("%(U)s|%(q)s", observability)

        spec = importlib.util.spec_from_file_location("perf_profiles", ROOT.parent / "docker" / "test_profiles.py")
        profiles = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(profiles)
        services = profiles.load_profile("2gb-guest")
        self.assertEqual(set(services), set(profiles.GUEST_SERVICES))
        for service in profiles.GUEST_SERVICES:
            row = services[service]
            self.assertEqual(row.get("cgroup_parent"), "khitmeeperf.slice", service)
            self.assertNotIn("cpus", row, service)
            self.assertEqual(int(row.get("cpu_shares") or 0), profiles.GUEST_CPU_SHARES[service], service)
            self.assertEqual(int(profiles.memory_mib(row.get("mem_limit"))), profiles.GUEST_MEMORY_MIB[service], service)
        self.assertEqual(sum(profiles.GUEST_MEMORY_MIB[name] for name in profiles.GUEST_SERVICES if name != "configurator"), 1728)
        up = (ROOT.parent / "scripts" / "up.sh").read_text(encoding="utf-8")
        self.assertIn('bash "$SCRIPT_DIR/guest_cgroup_setup.sh"', up)
        self.assertLess(up.index("guest_cgroup_setup.sh"), up.index("compose up -d --remove-orphans"))



    def test_adr0009_overlays_follow_the_adr0004_guest_topology(self):
        source = (ROOT / "qualify_2gb.sh").read_text(encoding="utf-8")
        self.assertIn("adr-2gb-guest|adr0009-control|adr0009-write-admission", source)
        block = source[source.index("SEASONAL_COMPOSE_FILES=("):source.index("DEPLOY_COMPOSE_ARGS=()")]
        self.assertLess(block.index("khitmee-ops-guest.yaml"), block.index("khitmee-sale-posting-guest.yaml"))
        self.assertLess(block.index("khitmee-sale-posting-guest.yaml"), block.index("khitmee-write-admission-guest.yaml"))
        self.assertLess(block.index("khitmee-write-admission-guest.yaml"), block.index("compose-observability.yaml"))

    def test_supervisor_shares_posting_cutoff_between_deployment_and_k6(self):
        import shutil

        bash = shutil.which("bash")
        if bash is None:
            self.skipTest("requires bash")
        source = (ROOT / "qualify_2gb.sh").read_text(encoding="utf-8")
        block = source[source.index("SEASONAL_STEADY_TARGET_RATE=0"):source.index("export KHITMEE_VOUCHER_WRITE_CAP")]
        driver = (
            'set -eu\nRUNTIME_PROFILE="$1"\nSTEADY_RATE="$2"\n'
            'SEASONAL_BACKGROUND_SALE_MIN_LINES="$3"\nSEASONAL_STEADY_TARGET_RATE=125\n'
            + block
            + '''sh -c 'printf "%s %s" "$SEASONAL_STEADY_TARGET_RATE" "$SEASONAL_BACKGROUND_SALE_MIN_LINES"'\n'''
        )
        for profile, steady, cutoff, expected in (
            ("adr0009-control", "", "100", "0 100"),
            ("adr0009-write-admission", "", "100", "0 100"),
            ("adr0009-write-admission", "100", "100", "100 0"),
            ("adr-2gb-guest", "", "", "0 0"),
            ("adr-2gb-guest", "", "100", None),
            ("adr0009-control", "", "50", None),
        ):
            with self.subTest(profile=profile, steady=steady, cutoff=cutoff):
                result = subprocess.run(
                    [bash, "-c", driver, "posting-mode", profile, steady, cutoff],
                    capture_output=True, text=True, check=False,
                )
                self.assertEqual(result.returncode, 2 if expected is None else 0, result.stderr)
                if expected is not None:
                    self.assertEqual(result.stdout, expected)
        self.assertIn('--background-sale-min-lines "$SEASONAL_BACKGROUND_SALE_MIN_LINES"', source)

    def test_deployer_fails_closed_on_mismatched_background_flag(self):
        import deploy_candidate

        for cutoff, flag, matches in (
            (0, 0, True), (100, 1, True), (0, 1, False),
            (100, 0, False), (100, None, False), (100, True, False),
        ):
            with self.subTest(cutoff=cutoff, flag=flag):
                response = subprocess.CompletedProcess(
                    [], 0, stdout="POSTING_MODE_EVIDENCE " + json.dumps(flag), stderr="",
                )
                with patch.object(deploy_candidate, "run", return_value=response):
                    if matches:
                        evidence = deploy_candidate.verify_posting_mode(["docker", "compose"], "bench-site", cutoff)
                        self.assertEqual(evidence, {"background_sale_min_lines": cutoff, "khitmee_background_sales": flag})
                    else:
                        with self.assertRaisesRegex(RuntimeError, "background posting flag does not match"):
                            deploy_candidate.verify_posting_mode(["docker", "compose"], "bench-site", cutoff)

    def test_fixture_repin_manifest_and_final_result_evidence(self):
        source = (ROOT / "qualify_2gb.sh").read_text(encoding="utf-8")
        restore_source = (ROOT / "fixture_restore.py").read_text(encoding="utf-8")
        new_pin = "0e9188bff3dbbfca937ae88451e2738c8da4d8780308e657cf58eb9c8af8e3dd"
        pin_file = json.loads((ROOT / "acceptance-fixture.json").read_text(encoding="utf-8"))
        self.assertEqual(pin_file["sha256"], new_pin)
        self.assertIn('acceptance-fixture.json', source)
        self.assertIn('PINNED_FIXTURE_SHA256 = acceptance_fixture_pin()', restore_source)
        self.assertNotIn('PINNED_FIXTURE_SHA="' + new_pin + '"', source)
        self.assertNotIn('PINNED_FIXTURE_SHA256 = "' + new_pin + '"', restore_source)
        self.assertIn("--fixture-manifest", source)
        self.assertIn("validate_fixture_manifest", restore_source)
        self.assertLess(restore_source.index("fixture digest mismatch"), restore_source.index("validate_fixture_manifest(manifest_arg, digest)"))
        self.assertLess(restore_source.index("validate_fixture_manifest(manifest_arg, digest)"), restore_source.index('docker("ps"'))
        self.assertLess(restore_source.index("validate_fixture_manifest(manifest_arg, digest)"), restore_source.index("tarfile.open"))
        self.assertNotIn("8cc3e00c5bf5c41d7565bced818d718e21fc18d32b8ea651ec227e4b614a6d19", source + restore_source)
        active_repin_files = [
            ROOT.parent / "lab" / "seasonal-smoke" / "mixed_minute.py",
            ROOT.parent / "lab" / "offload-followup" / "manager" / "candidate_stock_oracle_compare.py",
            ROOT.parent / "lab" / "offload-followup" / "manager" / "stock_oracle_reference.py",
            ROOT.parent / "lab" / "offload-followup" / "manager" / "test_candidate_detail_streaming.py",
            ROOT.parent / "lab" / "offload-followup" / "manager" / "trial-request.example.json",
        ]
        for active in active_repin_files:
            text = active.read_text(encoding="utf-8")
            self.assertIn(new_pin, text, active)
            self.assertNotIn("8cc3e00c5bf5c41d7565bced818d718e21fc18d32b8ea651ec227e4b614a6d19", text, active)

        module = load_fixture_restore_module()
        digest = new_pin
        with tempfile.TemporaryDirectory() as td:
            manifest = Path(td) / (digest + ".manifest.json")
            manifest.write_text(json.dumps({
                "schema_version": "fixture-build-v1",
                "archive": {"sha256": digest, "format": "cold-named-volume-tar/v1"},
            }))
            validated = module.validate_fixture_manifest(manifest, digest)
            self.assertEqual(validated["archive_format"], "cold-named-volume-tar/v1")
            self.assertEqual(len(validated["sha256"]), 64)
            self.assertEqual(module.companion_manifest_path(Path(td) / (digest + ".tar.gz")), manifest)
            manifest.write_text(json.dumps({"artifacts": {"cold_volume": {"sha256": digest, "format": "cold-named-volume-tar/v1"}}}))
            module.validate_fixture_manifest(manifest, digest)

            bad_digest = json.loads(json.dumps({"archive": {"sha256": digest, "format": "cold-named-volume-tar/v1"}}))
            bad_digest["archive"]["sha256"] = "0" * 64
            manifest.write_text(json.dumps(bad_digest))
            with self.assertRaisesRegex(RuntimeError, "digest mismatch"):
                module.validate_fixture_manifest(manifest, digest)

            bad_format = {"archive": {"sha256": digest, "format": "db-only-tar/v1"}}
            manifest.write_text(json.dumps(bad_format))
            with self.assertRaisesRegex(RuntimeError, "format"):
                module.validate_fixture_manifest(manifest, digest)
            manifest.unlink()
            with self.assertRaisesRegex(RuntimeError, "missing"):
                module.validate_fixture_manifest(manifest, digest)

    def test_candidate_tree_preflight_migration_and_attribution_are_wired(self):
        source = (ROOT / "qualify_2gb.sh").read_text(encoding="utf-8")
        decision = (ROOT / "qualification_decision.py").read_text(encoding="utf-8")
        combined = source + decision
        for token in (
            "--app-tree PATH", "--app-ref REF", "--preflight",
            "app_tree.py", "deploy_candidate.py", "candidate-migration.json",
            "candidate_role_grants", "app_commit_sha", "app_tree_hash",
            "compose-observability.yaml", "seasonal_preflight", "request_attribution_summary",
            "qualification_decision.py", "guest_attestation.py", "--oracle-command",
        ):
            self.assertIn(token, combined)
        self.assertLess(source.index("app_tree.py"), source.index("acquire_run_lease khitmee-perf"))
        deploy = (ROOT / "deploy_candidate.py").read_text(encoding="utf-8")
        self.assertIn('"bench", "--site", args.site, "migrate"', deploy)
        self.assertIn('user.add_roles("Accounts User", "Accounts Manager")', deploy)
        self.assertIn("candidate-deployment-failed.json", deploy)
        self.assertIn("dirs_exist_ok=True", deploy)
        self.assertIn("--force-recreate", deploy)
        self.assertIn("candidate frontend attribution deployment", deploy)

    def test_app_tree_materializes_commit_and_fails_closed_when_dirty(self):
        spec = importlib.util.spec_from_file_location("app_tree", ROOT / "app_tree.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        with tempfile.TemporaryDirectory() as td:
            checkout = Path(td) / "checkout"
            app = checkout / "apps" / "khitmee_ops"
            app.mkdir(parents=True)
            (app / "marker.txt").write_text("candidate" + chr(10))
            subprocess.run(["git", "init"], cwd=checkout, check=True, capture_output=True)
            subprocess.run(["git", "add", "apps/khitmee_ops/marker.txt"], cwd=checkout, check=True, capture_output=True)
            subprocess.run([
                "git", "-c", "user.name=offline-test", "-c", "user.email=offline@test.invalid",
                "commit", "-m", "candidate",
            ], cwd=checkout, check=True, capture_output=True)
            materialized = Path(td) / "materialized"
            clean = module.materialize(checkout, "", materialized)
            self.assertEqual((materialized / "apps" / "khitmee_ops" / "marker.txt").read_text(), "candidate" + chr(10))
            self.assertEqual(len(clean["app_commit_sha"]), 40)
            self.assertEqual(len(clean["app_tree_hash"]), 40)
            existing = Path(td) / "existing-destination"
            existing.mkdir()
            sentinel = existing / "sentinel.txt"
            sentinel.write_text("must survive")
            with self.assertRaisesRegex(RuntimeError, "already exists"):
                module.materialize(checkout, "", existing)
            self.assertEqual(sentinel.read_text(), "must survive")
            (app / "dirty.txt").write_text("dirty")
            with self.assertRaisesRegex(RuntimeError, "dirty"):
                module.materialize(checkout, "", Path(td) / "dirty-materialized")

    def test_attribution_joins_nginx_and_gunicorn_and_estimates_queue(self):
        spec = importlib.util.spec_from_file_location("attribution", ROOT / "attribution.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            (root / "nginx.log").write_text(
                '{"request_id":"r1","endpoint_class":"search","method":"GET","uri":"/api/method/search","status":"200",'
                '"request_time":"0.200","upstream_connect_time":"0.001","upstream_header_time":"0.150","upstream_response_time":"0.180"}' + chr(10)
            )
            (root / "gunicorn.log").write_text("r1|search|GET|api/method/search|q=x|200|100000|<42>" + chr(10))
            nginx = module.parse_nginx_log(root / "nginx.log")
            gunicorn = module.parse_gunicorn_log(root / "gunicorn.log")
            joined, missing, problems = module.join_rows(nginx, gunicorn)
            self.assertEqual(missing, 0)
            self.assertEqual(problems, {})
            self.assertEqual(gunicorn["r1"]["pid"], 42)
            self.assertEqual(joined[0]["gunicorn_service_ms"], 100.0)
            self.assertEqual(joined[0]["estimated_dispatch_to_entry_ms"], 80.0)
            summary = module.endpoint_summary(joined)
            self.assertEqual(summary["search"]["count"], 1)
            self.assertEqual(summary["search"]["estimated_dispatch_to_entry_ms"]["p95"], 80.0)
            stats = module.delta_commandstats(
                chr(10).join(["# Commandstats", "cmdstat_get:calls=10,usec=1000,usec_per_call=100", ""]),
                chr(10).join(["# Commandstats", "cmdstat_get:calls=14,usec=3000,usec_per_call=750", ""]),
            )
            self.assertEqual(stats[0]["calls"], 4)
            self.assertEqual(stats[0]["total_ms"], 2.0)
            locks = module.delta_locks(
                chr(10).join(["Innodb_row_lock_waits" + chr(9) + "7", "Innodb_row_lock_time" + chr(9) + "700", ""]),
                chr(10).join(["Innodb_row_lock_waits" + chr(9) + "10", "Innodb_row_lock_time" + chr(9) + "1600", ""]),
            )
            self.assertEqual(locks["row_lock_waits_delta"], 3)
            self.assertEqual(locks["row_lock_time_ms_delta"], 900)
            (root / "gunicorn.log").write_text("r1|search|GET|api/method/search|q=x|200|100000|not-a-pid" + chr(10))
            self.assertEqual(module.parse_gunicorn_log(root / "gunicorn.log"), {})
            status = module.collection_status(1, 0, 0)
            self.assertFalse(status["collection_passed"])
            self.assertIn("zero Gunicorn application records", status["collection_problems"][0])
            self.assertIn("return 0 if collection_passed else 1", (ROOT / "attribution.py").read_text(encoding="utf-8"))

            # Red/green join evidence: the old collector accepted zero joined
            # rows whenever at least one app record parsed, while the new
            # collector requires positive joins and a documented 95% ratio.
            old_zero_join_predicate_passed = bool(10 and 10)
            self.assertTrue(old_zero_join_predicate_passed)
            fully_joined = module.collection_status(10, 10, 10)
            self.assertTrue(fully_joined["collection_passed"])
            disjoint = module.collection_status(10, 10, 0)
            self.assertFalse(disjoint["collection_passed"])
            self.assertIn("zero nginx upstream requests joined", " ".join(disjoint["collection_problems"]))
            partial = module.collection_status(20, 20, 18)
            self.assertAlmostEqual(partial["join_ratio"], 0.9)
            self.assertFalse(partial["collection_passed"])
            self.assertIn("below required minimum 0.95", " ".join(partial["collection_problems"]))
            passing = module.collection_status(20, 20, 19)
            self.assertTrue(passing["collection_passed"], passing["collection_problems"])
            empty = module.collection_status(0, 0, 0)
            self.assertFalse(empty["collection_passed"])
            self.assertIn("missing, unreadable, or contains no upstream rows", " ".join(empty["collection_problems"]))


    def test_attribution_uses_k6_counts_per_class_and_window_timestamps(self):
        spec = importlib.util.spec_from_file_location("attribution", ROOT / "attribution.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        summary = {
            "metrics": {
                "http_reqs": {"values": {"count": 100}},
                "http_reqs{endpoint_class:search,name:seasonal_search}": {"values": {"count": 20}},
                "http_reqs{endpoint:seasonal_query_report,endpoint_class:manager_summary,name:seasonal_query_report}": {"values": {"count": 20}},
            }
        }
        counts = module.k6_endpoint_counts(summary)
        self.assertEqual(counts, {"search": 20, "manager_summary": 20})

        def row(endpoint_class, joined=True, time="2026-01-01T10:00:20Z", index=0):
            return {
                "time": time,
                "endpoint_class": endpoint_class,
                "join_status": "joined" if joined else "nginx_only",
            }

        green_rows = [row("search", True, index=i) for i in range(19)] + [row("manager_summary", True, index=i) for i in range(19)]
        coverage = module.endpoint_coverage(green_rows, counts)
        self.assertEqual(coverage["problems"], [])
        self.assertTrue(coverage["classes"]["search"]["coverage_passed"])

        # Red/green: the round-3 denominator was only surviving nginx rows, so
        # 18 surviving rows out of 18 looked complete. The k6 denominator shows
        # two lost rows and both nginx/joined coverage must fail per class.
        legacy_global = module.collection_status(18, 18, 18)
        self.assertTrue(legacy_global["collection_passed"])
        partial_rows = [row("search", True, index=i) for i in range(18)] + [row("manager_summary", True, index=i) for i in range(20)]
        coverage = module.endpoint_coverage(partial_rows, counts)
        self.assertIn("search: nginx rows cover 18/20", " ".join(coverage["problems"]))
        self.assertIn("search: joined rows cover 18/20", " ".join(coverage["problems"]))
        disjoint_rows = [row("manager_summary", False, index=i) for i in range(20)] + [row("search", True, index=i) for i in range(19)]
        coverage = module.endpoint_coverage(disjoint_rows, counts)
        self.assertIn("manager_summary: joined rows cover 0/20", " ".join(coverage["problems"]))

        with tempfile.TemporaryDirectory() as td:
            log = Path(td) / "k6.log"
            events = [
                {"event": "measured_window_start", "at": "2026-01-01T10:00:00Z"},
                {"event": "measured_window_end", "at": "2026-01-01T10:10:00Z"},
            ]
            log.write_text("".join("noise KHITMEE_SEASONAL_EVENT " + json.dumps(event) + chr(10) for event in events))
            start, end = module.measured_window(module.verify_run.parse_events(log)["events"])
            self.assertIsNotNone(start)
            self.assertIsNotNone(end)
            window_rows = [
                row("search", True, "2026-01-01T10:00:20Z"),
                row("search", True, "2026-01-01T10:09:40Z", 1),
            ]
            window = module.nginx_window_coverage(window_rows, start, end)
            self.assertTrue(window["passed"], window["problems"])
            self.assertEqual(window["first_nginx_at"], "2026-01-01T10:00:20Z")
            self.assertEqual(window["last_nginx_at"], "2026-01-01T10:09:40Z")
            late_start = [row("search", True, "2026-01-01T10:01:00Z"), window_rows[1]]
            self.assertFalse(module.nginx_window_coverage(late_start, start, end)["passed"])
            contaminated_start = [row("search", True, "2026-01-01T09:59:00Z"), window_rows[1]]
            contaminating = module.nginx_window_coverage(contaminated_start, start, end)
            self.assertFalse(contaminating["passed"])
            self.assertIn("predates the measured window start", " ".join(contaminating["problems"]))
            early_end = [window_rows[0], row("search", True, "2026-01-01T10:08:00Z", 1)]
            self.assertFalse(module.nginx_window_coverage(early_end, start, end)["passed"])

    def test_attribution_coverage_scopes_rows_to_run_and_measured_window(self):
        spec = importlib.util.spec_from_file_location("attribution", ROOT / "attribution.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        start = module.parse_iso_time("2026-01-01T10:00:00Z")
        end = module.parse_iso_time("2026-01-01T10:10:00Z")

        def row(request_id, time):
            return {"request_id": request_id, "endpoint_class": "search", "time": time, "join_status": "joined"}
        nginx = [
            row("run-a-vu1-1", "2026-01-01T10:00:20Z"),
            row("run-a-vu1-2", "2026-01-01T10:09:40Z"),
            row("run-a-copy-vu1-1", "2026-01-01T10:05:00Z"),
            row("other-run-vu1-1", "2026-01-01T10:05:00Z"),
            row("run-a-vu1-3", "2026-01-01T11:00:00Z"),
        ]
        scoped, _, out_of_run = module.scope_rows_to_run(nginx, {}, "run-a")
        self.assertEqual(out_of_run, 2)
        windowed, out_of_window = module.filter_rows_to_window(scoped, start, end)
        self.assertEqual(out_of_window, 1)
        self.assertEqual([row["request_id"] for row in windowed], ["run-a-vu1-1", "run-a-vu1-2"])
        coverage = module.endpoint_coverage(windowed, {"search": 2})
        self.assertEqual(coverage["problems"], [])
        runner = (ROOT.parent / "k6" / "run_k6.sh").read_text(encoding="utf-8")
        self.assertIn('--run-id "$RUN_ID"', runner)

    def test_real_fixture_end_to_end_attribution_collector_writes_csv_and_summary(self):
        spec = importlib.util.spec_from_file_location("attribution", ROOT / "attribution.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        fixtures = ROOT / "fixtures" / "real"
        native_nginx = (fixtures / "nginx-attribution.log").read_text(encoding="utf-8").splitlines()
        native_gunicorn = (fixtures / "gunicorn.log").read_text(encoding="utf-8").splitlines()
        nginx_lines = native_nginx
        gunicorn_lines = native_gunicorn
        lock_rows = chr(10).join([
            "Innodb_row_lock_current_waits" + chr(9) + "0",
            "Innodb_row_lock_time" + chr(9) + "0",
            "Innodb_row_lock_time_avg" + chr(9) + "0",
            "Innodb_row_lock_time_max" + chr(9) + "0",
            "Innodb_row_lock_waits" + chr(9) + "0",
            "",
        ])

        def snapshot(_docker_dir):
            return {
                "redis_cache_commandstats": {"ok": True, "rc": 0, "stdout": "", "stderr": ""},
                "redis_queue_commandstats": {"ok": True, "rc": 0, "stdout": "", "stderr": ""},
                "redis_cache_latency": {"ok": True, "rc": 0, "stdout": "", "stderr": ""},
                "redis_queue_latency": {"ok": True, "rc": 0, "stdout": "", "stderr": ""},
                "db_innodb_row_locks": {"ok": True, "rc": 0, "stdout": lock_rows, "stderr": ""},
            }

        def fake_run(cmd, timeout=20):
            text = " ".join(str(part) for part in cmd)
            if "seasonal-attribution.log" in text:
                return {"ok": True, "rc": 0, "stdout": "\n".join(nginx_lines) + "\n", "stderr": ""}
            if "logs" in text and "backend-1" in text:
                return {"ok": True, "rc": 0, "stdout": "\n".join(gunicorn_lines) + "\n", "stderr": ""}
            return {"ok": True, "rc": 0, "stdout": "", "stderr": ""}

        old_snapshot, old_run = module.snapshot, module.run
        module.snapshot, module.run = snapshot, fake_run
        try:
            with tempfile.TemporaryDirectory() as td:
                artifact = Path(td)
                (artifact / "attribution-start.json").write_text(json.dumps(snapshot("")))
                args = SimpleNamespace(
                    artifact_dir=str(artifact), docker_dir="", k6_summary=str(fixtures / "k6-summary.json"),
                    k6_log=str(fixtures / "k6-console.log"), run_id="fixture-run",
                )
                result = module.cmd_finish(args)
                csv_text = (artifact / "request-attribution.csv").read_text(encoding="utf-8")
                summary = json.loads((artifact / "attribution-summary.json").read_text(encoding="utf-8"))
                self.assertEqual(summary["http_429_count"], 0)
                cashier_nginx = json.loads(native_nginx[0])
                cashier_gunicorn = native_gunicorn[0]
                nginx_429 = json.dumps(dict(cashier_nginx, status="429"))
                gunicorn_429 = cashier_gunicorn.replace("|200|", "|429|")
                for nginx_lines, gunicorn_lines, problem in (
                    ([*native_nginx, native_nginx[0]], native_gunicorn, "duplicate nginx"),
                    (native_nginx, [*native_gunicorn, cashier_gunicorn], "duplicate Gunicorn"),
                    ([nginx_429, *native_nginx[1:]], native_gunicorn, "nginx 429 contradicts"),
                    (native_nginx, [gunicorn_429, *native_gunicorn[1:]], "nginx 200 contradicts"),
                    (
                        [json.dumps(dict(cashier_nginx, status="429", upstream_addr="-")), *native_nginx[1:]],
                        [gunicorn_429, *native_gunicorn[1:]], "no nginx upstream address",
                    ),
                    (
                        [json.dumps(dict(cashier_nginx, upstream_addr="-")), *native_nginx[1:]],
                        native_gunicorn, "no nginx upstream address",
                    ),
                    (
                        [
                            json.dumps({key: value for key, value in json.loads(nginx_429).items() if key != "upstream_addr"}),
                            *native_nginx[1:],
                        ],
                        [gunicorn_429, *native_gunicorn[1:]], "no nginx upstream address",
                    ),
                    (
                        [json.dumps(dict(cashier_nginx, method="POST")), *native_nginx[1:]],
                        native_gunicorn, "method or endpoint class",
                    ),
                    (
                        [json.dumps(dict(cashier_nginx, uri="/another-request")), *native_nginx[1:]],
                        native_gunicorn, "disagree on the request path",
                    ),
                    (
                        [
                            json.dumps(dict(cashier_nginx, uri="/api/resource/Purchase%20Receipt/NAME%7CITEM?fields=x")),
                            *native_nginx[1:],
                        ],
                        [
                            cashier_gunicorn.replace("|/|", "|/api/resource/Purchase Receipt/NAME|ITEM|", 1),
                            *native_gunicorn[1:],
                        ],
                        None,
                    ),
                    ([nginx_429, *native_nginx[1:]], [gunicorn_429, *native_gunicorn[1:]], None),
                    ([json.dumps(dict(cashier_nginx, status="499")), *native_nginx[1:]], native_gunicorn, None),
                ):
                    with self.subTest(problem=problem):
                        code = module.cmd_finish(args)
                        observed = json.loads((artifact / "attribution-summary.json").read_text(encoding="utf-8"))
                        self.assertEqual(code, 1 if problem else 0)
                        self.assertEqual(observed["collection_passed"], problem is None)
                        if problem:
                            self.assertIn(problem, " ".join(observed["collection_problems"]))
                            self.assertEqual(observed["endpoint_coverage"]["cashier_submit"]["joined_rows"], 0)
                            self.assertIn("inconsistent", (artifact / "request-attribution.csv").read_text(encoding="utf-8"))
                nginx_lines = [json.dumps(dict(cashier_nginx, status="429", upstream_addr="-")), *native_nginx[1:]]
                gunicorn_lines = native_gunicorn[1:]
                self.assertEqual(module.cmd_finish(args), 1)
                unmatched = json.loads((artifact / "attribution-summary.json").read_text(encoding="utf-8"))
                self.assertEqual(unmatched["http_429_count"], 1)
                self.assertNotIn("no nginx upstream address", " ".join(unmatched["collection_problems"]))
                self.assertIn("nginx_only", (artifact / "request-attribution.csv").read_text(encoding="utf-8"))

                nginx_lines, gunicorn_lines = native_nginx, native_gunicorn
                conflicting_log = artifact / "conflicting-k6.log"
                conflicting_log.write_bytes(
                    (fixtures / "k6-console.log").read_bytes()
                    + b'\nKHITMEE_SEASONAL_EVENT {"event":"config","config":{"run_id":"different-run"}}\n'
                )
                args.k6_log = str(conflicting_log)
                self.assertEqual(module.cmd_finish(args), 1)
                conflict = json.loads((artifact / "attribution-summary.json").read_text(encoding="utf-8"))
                self.assertIn("disagrees with the attribution run_id", " ".join(conflict["collection_problems"]))
        finally:
            module.snapshot, module.run = old_snapshot, old_run
        self.assertEqual(result, 0)
        self.assertIn("time,request_id,endpoint_class", csv_text.splitlines()[0])
        self.assertEqual(csv_text.count("fixture-run-vu1-"), 6)
        self.assertEqual(summary["k6_endpoint_request_counts"].get("search"), 1)
        self.assertEqual(summary["endpoint_coverage"]["search"]["nginx_rows"], 1)
        self.assertTrue(summary["endpoint_coverage"]["search"]["coverage_passed"])
        self.assertTrue(summary["window_coverage"]["passed"], summary["window_coverage"]["problems"])
        self.assertEqual(summary["collection_problems"], [])
        self.assertTrue(summary["collection_passed"])
        self.assertEqual(summary["k6_log_sha256"], hashlib.sha256((fixtures / "k6-console.log").read_bytes()).hexdigest())
        self.assertEqual(summary["k6_summary_sha256"], hashlib.sha256((fixtures / "k6-summary.json").read_bytes()).hexdigest())

    def test_real_gunicorn_spaced_resource_path_is_joined(self):
        spec = importlib.util.spec_from_file_location("attribution", ROOT / "attribution.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        rows = module.parse_gunicorn_log(ROOT / "fixtures" / "real" / "gunicorn-spaced-path.log")
        row = rows.get("qualify-adr-2gb-guest-smoke-20261128T184013Z-vu10-lr1b6wi5-13")
        self.assertIsNotNone(row)
        self.assertEqual(row["path"], "/api/resource/Purchase Receipt")
        self.assertEqual(row["endpoint_class"], "cashier_submit")
        self.assertEqual(row["service_ms"], 401.73)

    def test_gunicorn_decoded_pipe_in_path_keeps_request_id(self):
        spec = importlib.util.spec_from_file_location("attribution", ROOT / "attribution.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        with tempfile.TemporaryDirectory() as td:
            log = Path(td) / "gunicorn.log"
            # %(U)s is decoded, so /api/resource/Item/A%7CB is logged with a literal pipe;
            # the second line also carries a Docker Compose service prefix.
            log.write_text(
                "r1|search|GET|/api/resource/Item/A|B|limit=1|200|100000|<42>" + chr(10)
                + "cashier-1  | r2|cashier_submit|POST|/api/method/a|b|c||201|2500|<7>" + chr(10)
            )
            rows = module.parse_gunicorn_log(log)
        self.assertEqual(set(rows), {"r1", "r2"})
        self.assertEqual(rows["r1"]["endpoint_class"], "search")
        self.assertEqual(rows["r1"]["path"], "/api/resource/Item/A|B")
        self.assertEqual(rows["r1"]["query"], "limit=1")
        self.assertEqual(rows["r1"]["service_ms"], 100.0)
        self.assertEqual(rows["r2"]["endpoint_class"], "cashier_submit")
        self.assertEqual(rows["r2"]["path"], "/api/method/a|b|c")
        self.assertEqual(rows["r2"]["pid"], 7)

    def test_gunicorn_raw_request_line_preserves_literal_pipe_in_query(self):
        spec = importlib.util.spec_from_file_location("attribution", ROOT / "attribution.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        with tempfile.TemporaryDirectory() as td:
            log = Path(td) / "gunicorn.log"
            log.write_text(
                "r1|search|GET|GET /api/search?q=a|b HTTP/1.1|200|100000|<42>" + chr(10)
            )
            rows = module.parse_gunicorn_log(log)
        self.assertEqual(rows["r1"]["path"], "/api/search")
        self.assertEqual(rows["r1"]["query"], "q=a|b")
        self.assertEqual(rows["r1"]["service_ms"], 100.0)

    def test_gunicorn_raw_request_line_without_pipe_is_parsed(self):
        spec = importlib.util.spec_from_file_location("attribution", ROOT / "attribution.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        with tempfile.TemporaryDirectory() as td:
            log = Path(td) / "gunicorn.log"
            log.write_text(
                "r1|search|GET|GET /api/search?q=a HTTP/1.1|200|100000|<42>" + chr(10)
            )
            rows = module.parse_gunicorn_log(log)
        self.assertEqual(rows["r1"]["path"], "/api/search")
        self.assertEqual(rows["r1"]["query"], "q=a")
        self.assertEqual(rows["r1"]["service_ms"], 100.0)

    def test_real_k6_summary_direct_counter_shape_is_attribution_denominator(self):
        spec = importlib.util.spec_from_file_location("attribution", ROOT / "attribution.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        fixture_summary = json.loads((ROOT / "fixtures" / "real" / "k6-summary.json").read_text(encoding="utf-8"))
        counts = module.k6_endpoint_counts(fixture_summary)
        self.assertEqual(counts.get("search"), 1)
        zero = module.endpoint_coverage([], {"search": 0}, required_classes=["search"])
        self.assertIn("missing or zero k6 request denominator", " ".join(zero["problems"]))
        missing = module.endpoint_coverage([], {}, required_classes=["search"])
        self.assertIn("missing or zero k6 request denominator", " ".join(missing["problems"]))
        legacy_shape = {"metrics": {"http_reqs{endpoint_class:search}": {"values": {"count": 7}}}}
        self.assertEqual(module.k6_endpoint_counts(legacy_shape), {"search": 7})

    def test_real_k6_console_fixture_window_markers_are_parsed(self):
        spec = importlib.util.spec_from_file_location("attribution", ROOT / "attribution.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        fixture = ROOT / "fixtures" / "real" / "k6-console.log"
        start, end = module.measured_window(module.verify_run.parse_events(fixture)["events"])
        self.assertIsNotNone(start)
        self.assertIsNotNone(end)
        self.assertGreater(end, start)
        parsed_events = module.verify_run.parse_events(fixture)["events"]
        self.assertEqual(sum(1 for event in parsed_events if event.get("event") == "search_complete"), 6)

    def test_failed_or_empty_db_lock_snapshot_fails_attribution_collection(self):
        spec = importlib.util.spec_from_file_location("attribution", ROOT / "attribution.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)

        # Red/green: empty input used to produce a benign-looking zero lock
        # delta. The snapshot status must make that collection failure explicit.
        zero_delta = module.delta_locks("", "")
        self.assertEqual(zero_delta["row_lock_waits_delta"], 0)
        good = {"db_innodb_row_locks": {"ok": True, "rc": 0, "stdout": "Innodb_row_lock_waits" + chr(9) + "7" + chr(10)}}
        empty = {"db_innodb_row_locks": {"ok": True, "rc": 0, "stdout": ""}}
        failed = {"db_innodb_row_locks": {"ok": False, "rc": 1, "stdout": "", "stderr": "mariadb unavailable"}}
        self.assertTrue(module.db_lock_snapshot_status(good, "start")["passed"])
        for label, snapshot in (("empty", empty), ("failed", failed), ("missing", {})):
            status = module.db_lock_snapshot_status(snapshot, "start")
            self.assertFalse(status["passed"], label)
            self.assertIn("failed or returned no rows", status["problem"])
        problems = [module.db_lock_snapshot_status(empty, "start")["problem"], module.db_lock_snapshot_status(failed, "end")["problem"]]
        status = module.collection_status(10, 10, 10, problems)
        self.assertFalse(status["collection_passed"])
        self.assertIn("MariaDB InnoDB row-lock start snapshot", " ".join(status["collection_problems"]))
        self.assertIn("MariaDB InnoDB row-lock end snapshot", " ".join(status["collection_problems"]))
        source = (ROOT / "attribution.py").read_text(encoding="utf-8")
        self.assertIn('"db_lock_snapshots": db_lock_snapshots', source)

    def test_preflight_evaluator_requires_every_step_status_and_denial(self):
        spec = importlib.util.spec_from_file_location("evaluate_preflight", ROOT / "evaluate_preflight.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        with tempfile.TemporaryDirectory() as td:
            path = Path(td) / "k6.log"
            results = {step: True for step in module.REQUIRED_STEPS}
            events = [
                {"event": "preflight_unauthorized_detail_denied"},
                {"event": "export_status"},
                {"event": "preflight_result", "passed": True, "results": results, "missing_steps": [], "failed_steps": []},
            ]
            path.write_text("".join("noise KHITMEE_SEASONAL_EVENT " + json.dumps(event) + chr(10) for event in events))
            evaluation = module.evaluate_log(path)
            self.assertTrue(evaluation["passed"], evaluation)
            results["sale"] = False
            path.write_text("".join("noise KHITMEE_SEASONAL_EVENT " + json.dumps(event) + chr(10) for event in events))
            evaluation = module.evaluate_log(path)
            self.assertFalse(evaluation["passed"])
            self.assertIn("required step did not succeed: sale", evaluation["failures"])


    def write_decision_artifact(self, root, *, profile="acceptance", restart_after=0, oom_after=False, oracle=True):
        artifact = Path(root)
        config = {
            "run_id": "run-1", "run_prefix": "K6S-run-1-", "profile": profile, "managers_enabled": True,
            "phases": [{"name": "baseline", "phase": "baseline", "duration_seconds": 3600}],
        }
        start = {
            "event": "voucher_start", "client_voucher_id": "K6S-run-1-sale-a", "type": "sale",
            "line_count": 10, "phase": "baseline", "segment": "baseline",
        }
        events = [{"event": "config", "config": config}, start, dict(start, event="voucher_complete", voucher_no="SI-001")]
        log = "".join("noise KHITMEE_SEASONAL_EVENT " + json.dumps(event) + "\n" for event in events).encode("utf-8")
        (artifact / "k6.log").write_bytes(log)
        summary = b'{"metrics":{}}\n'
        (artifact / "k6-summary.json").write_bytes(summary)
        resource = self.resource_module()

        def proof(restart=0, oom=False):
            measured = self.collect_fake_resource_proof(resource)
            backend = next(row for row in measured["services"] if row["service"] == "backend")
            backend.update(restart_count=restart, oom_killed=oom)
            return measured
        for name, value in {
            "resource-proof-before.json": proof(),
            "resource-proof-after.json": proof(restart_after, oom_after),
            "foreign-load-start.json": {"foreign_count": 0, "foreign_containers": [], "baseline_containers": []},
            "foreign-load-end.json": {"foreign_count": 0, "foreign_containers": [], "baseline_containers": []},
            "candidate-deployment.json": {"app_commit_sha": "a" * 40, "app_tree_hash": "b" * 40},
            "fixture-restore.json": {
                "passed": True,
                "archive": "/srv/khitmee-lab/operator/fixtures/0e9188bff3dbbfca937ae88451e2738c8da4d8780308e657cf58eb9c8af8e3dd.tar.gz",
                "fixture_sha256": "0e9188bff3dbbfca937ae88451e2738c8da4d8780308e657cf58eb9c8af8e3dd",
                "archive_format": "cold-named-volume-tar/v1",
                "fixture_manifest_path": "/srv/khitmee-lab/operator/fixtures/0e9188bff3dbbfca937ae88451e2738c8da4d8780308e657cf58eb9c8af8e3dd.manifest.json",
                "fixture_manifest_sha256": "c" * 64,
            },
            "candidate-migration.json": {
                "required": True,
                "exit_code": 0,
                "app_tree_hash_expected": "b" * 40,
                "pre_migration_app_tree_hash": "b" * 40,
                "post_migration_app_tree_hash": "b" * 40,
                "migrated_app_tree_hash": "b" * 40,
                "tree_hash_verified": True,
                "hash_algorithm": "git-tree-object-sha1",
            },
            "candidate-apps.json": {
                "schema_version": "seasonal-candidate-apps-v1",
                "passed": True,
                "apps_txt": ["erpnext", "frappe", "khitmee_ops"],
                "installed_apps": ["erpnext", "frappe", "khitmee_ops"],
                "missing_from_apps_txt": [],
                "extra_in_apps_txt": [],
            },
            "guest-attestation-before.json": {"passed": True, "cpuset_cpus_effective": "2-3", "cpu_max": "200000 100000", "memory_max_bytes": 2147483648, "memory_swap_max": "0", "online_cpu_count": 2, "nproc_count": 2, "guest_mem_total_bytes": 2000 * 1024**2, "guest_swap_total_bytes": 0},
            "guest-attestation-after.json": {"passed": True, "cpuset_cpus_effective": "2-3", "cpu_max": "200000 100000", "memory_max_bytes": 2147483648, "memory_swap_max": "0", "online_cpu_count": 2, "nproc_count": 2, "guest_mem_total_bytes": 2000 * 1024**2, "guest_swap_total_bytes": 0},
            "seasonal-verification.json": {
                "passed": True, "run_id": "run-1", "run_prefix": "K6S-run-1-",
                "k6_log_sha256": hashlib.sha256(log).hexdigest(),
                "started": 1, "completed": 1, "rejected": 0, "unknown": 0, "by_type": {},
            },
            "load-generator-attestation.json": {
                "schema_version": "seasonal-load-generator-attestation-v1",
                "passed": True,
                "off_guest": True,
                "attestation": "qualifying",
                "generator_endpoint": "tcp://builder.example:2375",
                "generator_daemon_identity": {"daemon_id": "remote-daemon", "name": "builder"},
            },
            "environment-attestation.json": {
                "schema_version": "seasonal-environment-attestation-v1-result",
                "passed": True,
                "attestation": "qualifying",
                "problems": [],
                "load_generator": {
                    "checked": True,
                    "distinct_from_guest": True,
                    "declared_host_identity": "builder",
                    "declared_address": "builder.example",
                    "observed_address": "builder.example",
                },
            },
        }.items():
            (artifact / name).write_text(json.dumps(value))
        (artifact / "resource-proof-after.exit").write_text("0" + chr(10))
        (artifact / "oracle-command.exit").write_text("0" + chr(10))
        if oracle:
            checks = {key: True for key in ("numbering", "voucher_rows", "stock_ledger", "gl_entries", "bins", "reports", "retries", "csv", "perf_parity_require_db")}
            (artifact / "oracle-evidence.json").write_text(json.dumps({
                "schema_version": "seasonal-stock-oracle-v1", "run_id": "run-1", "passed": True, "checks": checks,
            }))
        attribution_dir = artifact / "attribution"
        attribution_dir.mkdir(exist_ok=True)
        (attribution_dir / "attribution-summary.json").write_text(json.dumps({
            "schema_version": "seasonal-request-attribution-v2",
            "run_id": "run-1",
            "request_id_prefix": "run-1-vu",
            "k6_log_sha256": hashlib.sha256(log).hexdigest(),
            "k6_summary_sha256": hashlib.sha256(summary).hexdigest(),
            "collection_passed": True,
            "collection_problems": [],
            "nginx_rows": 20,
            "gunicorn_rows": 20,
            "joined_rows": 20,
            "unjoined_nginx_rows": 0,
            "join_ratio": 1.0,
            "minimum_join_ratio": 0.95,
        }))

    def decision_module(self):
        spec = importlib.util.spec_from_file_location("qualification_decision", ROOT / "qualification_decision.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        return module

    def test_steady_oracle_evidence_must_match_the_candidate_and_fixture(self):
        module = self.decision_module()
        with tempfile.TemporaryDirectory() as root:
            self.write_decision_artifact(root)
            artifact = Path(root)
            (artifact / "oracle-before-command.exit").write_text("0\n")
            receipt_path = artifact / "oracle-evidence.json"
            receipt = json.loads(receipt_path.read_text())
            receipt["order_scope"] = "source-ledger-matched"
            deployment = json.loads((artifact / "candidate-deployment.json").read_text())
            fixture = json.loads((artifact / "fixture-restore.json").read_text())

            def oracle_problems():
                decision = module.decide(artifact, 0, "run-1", "acceptance", steady_rate=100)
                return [problem for problem in decision["qualification_evidence_problems"] if "oracle evidence" in problem]

            self.assertEqual(oracle_problems(), ["oracle evidence does not match the deployed application commit"])
            receipt["app_commit_sha"] = deployment["app_commit_sha"]
            receipt["fixture_sha256"] = "0" * 64
            receipt_path.write_text(json.dumps(receipt))
            self.assertEqual(oracle_problems(), ["oracle evidence does not match the restored fixture"])
            receipt["fixture_sha256"] = fixture["fixture_sha256"]
            receipt_path.write_text(json.dumps(receipt))
            self.assertEqual(oracle_problems(), [])

    def test_steady_oracle_requires_a_successful_opening_capture(self):
        module = self.decision_module()
        with tempfile.TemporaryDirectory() as root:
            self.write_decision_artifact(root)
            artifact = Path(root)
            receipt_path = artifact / "oracle-evidence.json"
            receipt = json.loads(receipt_path.read_text())
            receipt["app_commit_sha"] = json.loads((artifact / "candidate-deployment.json").read_text())["app_commit_sha"]
            receipt["fixture_sha256"] = json.loads((artifact / "fixture-restore.json").read_text())["fixture_sha256"]
            receipt["order_scope"] = "source-ledger-matched"
            receipt_path.write_text(json.dumps(receipt))
            status = artifact / "oracle-before-command.exit"
            for value in (None, "1\n", "0\n"):
                with self.subTest(value=value):
                    if value is not None:
                        status.write_text(value)
                    result = module.decide(artifact, 0, "run-1", "acceptance", steady_rate=100)
                    self.assertEqual(result["oracle_evidence_ok"], value == "0\n")
                    self.assertEqual(
                        "opening stock-oracle capture command missing or exited nonzero"
                        in result["qualification_evidence_problems"],
                        value != "0\n",
                    )

    def test_steady_oracle_rejects_serial_diagnostic_order(self):
        module = self.decision_module()
        with tempfile.TemporaryDirectory() as root:
            self.write_decision_artifact(root)
            artifact = Path(root)
            (artifact / "oracle-before-command.exit").write_text("0\n")
            receipt_path = artifact / "oracle-evidence.json"
            receipt = json.loads(receipt_path.read_text())
            receipt["app_commit_sha"] = json.loads((artifact / "candidate-deployment.json").read_text())["app_commit_sha"]
            receipt["fixture_sha256"] = json.loads((artifact / "fixture-restore.json").read_text())["fixture_sha256"]
            for scope in (None, "explicit-serial-diagnostic", "source-ledger-matched"):
                with self.subTest(scope=scope):
                    if scope is not None:
                        receipt["order_scope"] = scope
                    receipt_path.write_text(json.dumps(receipt))
                    decision = module.decide(artifact, 0, "run-1", "acceptance", steady_rate=100)
                    self.assertEqual(decision["oracle_evidence_ok"], scope == "source-ledger-matched")

    def test_adr0006_amendment_requires_matching_operator_and_workload_evidence(self):
        module = self.decision_module()
        problem = 'k6 ADR 0006 large-sale amendment does not match the requested steady run'
        with tempfile.TemporaryDirectory() as root:
            self.write_decision_artifact(root)
            artifact = Path(root)
            for requested, reported, rate, preflight, accepted in (
                (False, None, 100, False, True),
                (False, True, 100, False, False),
                (True, None, 100, False, False),
                (True, True, 100, False, True),
                (True, True, 125, False, True),
                (True, True, 125, True, False),
                (True, True, None, False, False),
            ):
                with self.subTest(requested=requested, reported=reported, rate=rate, preflight=preflight):
                    config = {"steady_target_rate": rate}
                    if reported is not None:
                        config["adr0006_large_sale_amendment"] = reported
                    event = {"event": "config", "config": config}
                    (artifact / "k6.log").write_text(f"KHITMEE_SEASONAL_EVENT {json.dumps(event)}\n")
                    result = module.decide(
                        artifact, 0, "run-1", "acceptance", preflight, steady_rate=rate,
                        adr0006_large_sale_amendment=requested,
                    )
                    self.assertEqual(result["requested_adr0006_large_sale_amendment"], requested)
                    self.assertEqual(problem not in result["qualification_evidence_problems"], accepted)

    def test_steady_export_comparison_must_cover_the_measured_csv_and_window(self):
        module = self.decision_module()
        digest = "a" * 64
        actor = "exporter@example.invalid"
        start = {"event": "export_start", "export_cycle": "cold-1", "actor_user": actor, "at": "2026-11-29T15:00:01Z"}
        complete = {
            "event": "export_complete", "export_cycle": "cold-1", "sha256": digest,
            "cold_enqueue": True, "body_bytes": 1234, "row_count": 50, "company": "Khit Me Distribution",
            "window_scope": "full_year", "window_from_date": "2025-11-27", "window_to_date": "2026-11-26",
            "actor_user": actor, "at": "2026-11-29T15:45:00Z",
        }
        scheduled = {"event": "scheduled_load_start", "at": "2026-11-29T15:00:00Z"}
        measured_start = {"event": "measured_window_start", "at": "2026-11-29T14:59:55Z"}
        measured_end = {"event": "measured_window_end", "at": "2026-11-29T16:00:30Z"}
        events = [measured_start, scheduled, start, complete, measured_end]
        receipt = {
            "schema_version": "original-export-csv-verification-v1",
            "passed": True, "header_exact": True, "row_count_exact": True,
            "stock_actor_user": actor,
            "logical_comparison": {"passed": True, "currency_precision": 3},
            "actual_csv": {"sha256": digest, "bytes": 1234, "data_rows": 50},
            "expected_csv": {"sha256": "b" * 64, "bytes": 1230, "data_rows": 50},
            "filters": {
                "company": "Khit Me Distribution", "group_by": "Invoice",
                "from_date": "2025-11-27", "to_date": "2026-11-26",
            },
        }
        self.assertEqual(module.cold_export_parity_ok(receipt, events), (True, ""))
        for bad_receipt in (
            {},
            {**receipt, "logical_comparison": {"passed": False}},
            {**receipt, "logical_comparison": {"passed": True, "currency_precision": 2}},
            {**receipt, "actual_csv": {"sha256": "b" * 64}},
            {**receipt, "expected_csv": {}},
            {**receipt, "stock_actor_user": ""},
            {**receipt, "stock_actor_user": "other@example.invalid"},
            {**receipt, "filters": {**receipt["filters"], "company": "Other Company"}},
            {**receipt, "filters": {**receipt["filters"], "to_date": "2026-11-25"}},
            {**receipt, "filters": {**receipt["filters"], "warehouse": "Other Warehouse"}},
        ):
            self.assertFalse(module.cold_export_parity_ok(bad_receipt, events)[0])
        self.assertFalse(module.cold_export_parity_ok(receipt, [*events, start])[0])
        for overrides in (
            {"export_cycle": "warm"}, {"cold_enqueue": False}, {"body_bytes": 1233}, {"row_count": 49},
            {"at": "2026-11-29T16:00:01Z"}, {"actor_user": "other@example.invalid"},
        ):
            self.assertFalse(module.cold_export_parity_ok(receipt, [measured_start, scheduled, start, {**complete, **overrides}, measured_end])[0])
        early = {**start, "at": "2026-11-29T14:59:59Z"}
        self.assertFalse(module.cold_export_parity_ok(receipt, [measured_start, scheduled, early, complete, measured_end])[0])
        self.assertFalse(module.cold_export_parity_ok(receipt, [measured_start, start, complete, measured_end])[0])
        for short_or_invalid_date in ("2026-11-25", "2026-11-31"):
            matching_receipt = {**receipt, "filters": {**receipt["filters"], "to_date": short_or_invalid_date}}
            matching_complete = {**complete, "window_to_date": short_or_invalid_date}
            self.assertFalse(
                module.cold_export_parity_ok(matching_receipt, [measured_start, scheduled, start, matching_complete, measured_end])[0]
            )
        self.assertEqual(
            module.cold_export_parity_ok(receipt, [*events[:-1], {**measured_end, "at": "2026-11-29T15:59:59Z"}]),
            (False, "the measured window does not cover the scheduled hour"),
        )
        self.assertEqual(
            module.cold_export_parity_ok(receipt, [{**measured_start, "at": "2026-11-29T15:00:01Z"}, *events[1:]]),
            (False, "the measured window does not cover the scheduled hour"),
        )

    def test_requested_steady_rate_cannot_be_qualified_by_legacy_workload_evidence(self):
        module = self.decision_module()
        with tempfile.TemporaryDirectory() as td:
            self.write_decision_artifact(td)
            result = module.decide(td, 0, "run-1", "acceptance", steady_rate=125)
        self.assertEqual(result["qualified"], "NO-GO")
        self.assertEqual(result["requested_steady_rate"], 125)
        self.assertIn(
            "k6 steady rate does not match the requested 125 vouchers/min",
            result["qualification_evidence_problems"],
        )

    def test_steady_decision_checks_independent_voucher_receipt_despite_zero_workload_exit(self):
        module = self.decision_module()
        with tempfile.TemporaryDirectory() as td:
            self.write_decision_artifact(td)
            artifact = Path(td)
            path = artifact / "seasonal-verification.json"
            for rate in (100, 125):
                expected = rate * 60
                config = {"steady_target_rate": rate, "run_id": "run-1", "run_prefix": "K6S-this-run"}
                (artifact / "k6.log").write_text(
                    "KHITMEE_SEASONAL_EVENT " + json.dumps({"event": "config", "config": config}) + "\n"
                )
                by_type = {
                    name: {
                        "started": count, "found": count, "confirmed": count,
                        "missing": 0, "duplicates": 0, "unknown": 0,
                    }
                    for name, count in zip(module.EXPECTED_DOCTYPE, (rate * 48, rate * 6, rate * 3, rate * 3))
                }
                receipt = {
                    "passed": True, "defects": [], "verifier": "independent-direct-mariadb-readonly",
                    "run_id": "run-1", "run_prefix": "K6S-this-run", "started": expected,
                    "completed": expected, "rejected": 0, "unknown": 0, "by_type": by_type,
                }
                cases = {
                    "exact receipt": (receipt, True),
                    "unreadable receipt": ([], False),
                    "unconfirmed voucher": ({**receipt, "completed": expected - 1}, False),
                    "boolean rejection count": ({**receipt, "rejected": False}, False),
                    "wrong run": ({**receipt, "run_id": "run-2"}, False),
                    "wrong database prefix": ({**receipt, "run_prefix": "K6S-other-run"}, False),
                    "duplicate voucher": ({
                        **receipt, "by_type": {**by_type, "sale": {**by_type["sale"], "duplicates": 1}},
                    }, False),
                    "missing type": ({**receipt, "by_type": {"sale": by_type["sale"]}}, False),
                }
                for label, (candidate, accepted) in cases.items():
                    with self.subTest(rate=rate, case=label):
                        path.write_text(json.dumps(candidate))
                        result = module.decide(artifact, 0, "run-1", "acceptance", steady_rate=rate)
                        self.assertIs(result["steady_voucher_reconciliation_ok"], accepted)
                        if not accepted:
                            self.assertEqual(result["qualified"], "NO-GO")
                            self.assertTrue(any(
                                problem.startswith("independent ") for problem in result["qualification_evidence_problems"]
                            ))

    def test_steady_forward_port_composes_exact_evidence_and_admission_checks(self):
        module = self.decision_module()
        with tempfile.TemporaryDirectory() as td:
            self.write_decision_artifact(td)
            artifact = Path(td)
            log_path = artifact / "k6.log"
            summary_path = artifact / "k6-summary.json"
            attribution_path = artifact / "attribution" / "attribution-summary.json"
            verification_path = artifact / "seasonal-verification.json"

            def read(path):
                return json.loads(path.read_text())

            def write(path, value):
                path.write_text(json.dumps(value))

            config = {
                **json.loads(log_path.read_text().splitlines()[0].split("KHITMEE_SEASONAL_EVENT ", 1)[1])["config"],
                "steady_target_rate": 100, "export_enabled": True, "background_sale_min_lines": 0,
                "preauthenticated_actors": False, "manager_target_override": False,
                "phases": [{"name": "baseline", "duration_seconds": 3600, "steady_schedule": {"total": 6000}}],
            }
            runner_events = []
            by_type = {}
            for name, count in zip(module.EXPECTED_DOCTYPE, (4800, 600, 300, 300)):
                by_type[name] = {
                    "started": count, "found": count, "confirmed": count,
                    "missing": 0, "duplicates": 0, "unknown": 0,
                }
                for ordinal in range(count):
                    start = {"client_voucher_id": f"K6S-run-1-{name}-{ordinal}", "type": name}
                    runner_events.extend((dict(start, event="voucher_start"), dict(start, event="voucher_complete")))

            export = {
                "export_cycle": "job-1", "actor_user": "export@example.invalid", "company": "Test Company",
                "window_scope": "full_year", "window_from_date": "2025-11-27", "window_to_date": "2026-11-26",
            }
            runner_events.extend([
                {"event": "scheduled_load_start", "at": "2026-11-29T15:00:00Z"},
                {"event": "measured_window_start", "at": "2026-11-29T15:00:00Z"},
                dict(export, event="export_start", at="2026-11-29T15:00:01Z"),
                dict(export, event="export_complete", at="2026-11-29T15:45:00Z", sha256="a" * 64,
                     cold_enqueue=True, body_bytes=1234, row_count=50),
                {"event": "measured_window_end", "at": "2026-11-29T16:00:00Z"},
            ])

            write(artifact / "csv-export-verification.json", {
                "schema_version": "original-export-csv-verification-v1",
                "passed": True, "header_exact": True, "row_count_exact": True,
                "stock_actor_user": export["actor_user"],
                "logical_comparison": {"passed": True, "currency_precision": 3},
                "actual_csv": {"sha256": "a" * 64, "bytes": 1234, "data_rows": 50},
                "expected_csv": {"sha256": "b" * 64, "bytes": 1230, "data_rows": 50},
                "filters": {
                    "company": export["company"], "group_by": "Invoice",
                    "from_date": export["window_from_date"], "to_date": export["window_to_date"],
                },
            })
            resource_start = 1795964400
            with (artifact / "guest-resources.jsonl").open("w") as handle:
                for seconds in range(0, 3601, 5):
                    sample = {
                        "at": resource_start + seconds, "cpu_usec": seconds * 500_000,
                        "memory_bytes": 1024**3, "swap_bytes": 0, "oom": 0, "oom_kill": 0,
                    }
                    handle.write(json.dumps(sample) + "\n")
            deployment = artifact / "candidate-deployment.json"
            write(deployment, {
                **read(deployment), "posting_mode": {"background_sale_min_lines": 0, "khitmee_background_sales": 0},
            })
            oracle = artifact / "oracle-evidence.json"
            write(oracle, {
                **read(oracle), "order_scope": "source-ledger-matched", "app_commit_sha": read(deployment)["app_commit_sha"],
                "fixture_sha256": read(artifact / "fixture-restore.json")["fixture_sha256"],
            })
            for name in ("oracle-before-command.exit", "csv-export-verification.exit"):
                (artifact / name).write_text("0\n")

            attribution = {**read(attribution_path), "http_429_count": 0}
            verification = {
                **read(verification_path), "started": 6000, "completed": 6000, "by_type": by_type,
                "verifier": "independent-direct-mariadb-readonly", "defects": [],
            }

            def write_run_evidence():
                events = [{"event": "config", "config": config}, *runner_events]
                log = "".join(f"KHITMEE_SEASONAL_EVENT {json.dumps(event)}\n" for event in events).encode()
                log_path.write_bytes(log)
                digest = hashlib.sha256(log).hexdigest()
                write(attribution_path, {**attribution, "k6_log_sha256": digest})
                write(verification_path, {**verification, "k6_log_sha256": digest})

            def decision(**kwargs):
                return module.decide(artifact, 0, "run-1", "acceptance", steady_rate=100, **kwargs)

            write_run_evidence()
            self.assertEqual(decision()["qualified"], "GO", decision())
            for count in (None, False, 1):
                with self.subTest(http_429_count=count):
                    original = read(attribution_path)
                    write(attribution_path, {**original, "http_429_count": count})
                    result = decision()
                    self.assertEqual(result["qualified"], "NO-GO")
                    self.assertFalse(result["attribution_collection_ok"])
                    self.assertTrue(result["independent_database_correctness_ok"])
                    write(attribution_path, original)
            for path, database_ok in ((log_path, False), (summary_path, True)):
                with self.subTest(mutated=path.name):
                    original = path.read_bytes()
                    path.write_bytes(original + b"\n")
                    result = decision()
                    self.assertEqual(result["qualified"], "NO-GO")
                    self.assertFalse(result["attribution_collection_ok"])
                    self.assertIs(result["independent_database_correctness_ok"], database_ok)
                    self.assertTrue(result["steady_voucher_reconciliation_ok"])
                    path.write_bytes(original)
            config["adr0006_large_sale_amendment"] = True
            write_run_evidence()
            amended = decision(adr0006_large_sale_amendment=True)
            self.assertEqual(amended["qualified"], "NO-GO")
            self.assertEqual(len(amended["qualification_evidence_problems"]), 1, amended)
            self.assertIn("diagnostic only", amended["qualification_evidence_problems"][0])

    def test_steady_export_requires_a_successful_comparator_command(self):
        from unittest.mock import patch

        module = self.decision_module()
        with tempfile.TemporaryDirectory() as td:
            self.write_decision_artifact(td)
            artifact = Path(td)
            log = artifact / "k6.log"
            log.write_text(log.read_text().replace('"profile":', '"steady_target_rate": 100, "profile":', 1))
            status = artifact / "csv-export-verification.exit"
            with patch.object(module, "cold_export_parity_ok", return_value=(True, "")) as compare:
                for value in (None, "1\n"):
                    if value is not None:
                        status.write_text(value)
                    result = module.decide(artifact, 0, "run-1", "acceptance", steady_rate=100)
                    self.assertFalse(result["cold_export_parity_ok"])
                    self.assertIn(
                        "stock CSV comparator command missing or exited nonzero",
                        result["qualification_evidence_problems"],
                    )
                compare.assert_not_called()
                status.write_text("0\n")
                result = module.decide(artifact, 0, "run-1", "acceptance", steady_rate=100)
                self.assertTrue(result["cold_export_parity_ok"])
                compare.assert_called_once()

    def test_steady_acceptance_requires_synchronous_posting_config(self):
        module = self.decision_module()
        config = {
            "profile": "acceptance",
            "managers_enabled": True,
            "export_enabled": True,
            "steady_target_rate": 125,
            "background_sale_min_lines": 0,
            "preauthenticated_actors": False,
            "manager_target_override": False,
            "phases": [{"name": "baseline", "duration_seconds": 3600, "steady_schedule": {"total": 7500}}],
        }
        self.assertEqual(module.acceptance_config_ok(config), (True, []))
        self.assertEqual(
            module.acceptance_config_ok({**config, "background_sale_min_lines": 100}),
            (False, ["steady acceptance requires synchronous voucher posting"]),
        )
        del config["background_sale_min_lines"]
        self.assertFalse(module.acceptance_config_ok(config)[0])

    def test_steady_acceptance_fails_without_per_client_sessions_and_joint_target(self):
        module = self.decision_module()
        config = {
            "profile": "acceptance",
            "managers_enabled": True,
            "export_enabled": True,
            "steady_target_rate": 125,
            "background_sale_min_lines": 0,
            "preauthenticated_actors": False,
            "manager_target_override": False,
            "phases": [{"name": "baseline", "duration_seconds": 3600, "steady_schedule": {"total": 7500}}],
        }
        self.assertEqual(module.acceptance_config_ok(config), (True, []))
        for field, reason in (
            ("preauthenticated_actors", "steady acceptance requires evidence of independent client sessions"),
            ("manager_target_override", "steady acceptance requires evidence that managers used the cashier target"),
        ):
            with self.subTest(field=field):
                self.assertEqual(module.acceptance_config_ok({**config, field: True}), (False, [reason]))
                missing = {key: value for key, value in config.items() if key != field}
                self.assertEqual(module.acceptance_config_ok(missing), (False, [reason]))

    def test_steady_decision_requires_deployed_synchronous_posting_receipt(self):
        module = self.decision_module()
        with tempfile.TemporaryDirectory() as td:
            self.write_decision_artifact(td)
            path = Path(td) / "candidate-deployment.json"
            deployment = json.loads(path.read_text())
            for mode, accepted in (
                (None, False),
                ({"background_sale_min_lines": 0, "khitmee_background_sales": 1}, False),
                ({"background_sale_min_lines": 100, "khitmee_background_sales": 0}, False),
                ({"background_sale_min_lines": 0, "khitmee_background_sales": False}, False),
                ({"background_sale_min_lines": 0, "khitmee_background_sales": 0}, True),
            ):
                with self.subTest(mode=mode):
                    path.write_text(json.dumps({**deployment, "posting_mode": mode}))
                    result = module.decide(td, 0, "run-1", "acceptance", steady_rate=100)
                    self.assertIs(result["steady_deployed_posting_mode_ok"], accepted)
                    self.assertEqual(
                        "steady qualification requires verified synchronous posting on the deployed site"
                        in result["qualification_evidence_problems"],
                        not accepted,
                    )

    def test_steady_guest_resources_cover_entire_window_and_check_counter_deltas(self):
        import guest_resources

        start = {"event": "measured_window_start", "at": "1970-01-01T00:00:11.500Z"}
        end = {"event": "measured_window_end", "at": "1970-01-01T00:00:13.500Z"}
        samples = [
            {"at": 10.0, "memory_bytes": 200, "cpu_usec": 1000, "swap_bytes": 0, "oom": 2, "oom_kill": 1},
            {"at": 11.0, "memory_bytes": 300, "cpu_usec": 2000, "swap_bytes": 0, "oom": 2, "oom_kill": 1},
            {"at": 13.0, "memory_bytes": 500, "cpu_usec": 1002000, "swap_bytes": 32, "oom": 3, "oom_kill": 1},
            {"at": 14.0, "memory_bytes": 470, "cpu_usec": 1502000, "swap_bytes": 0, "oom": 3, "oom_kill": 1},
            {"at": 15.0, "memory_bytes": 900, "cpu_usec": 1602000, "swap_bytes": 0, "oom": 3, "oom_kill": 1},
        ]
        with tempfile.TemporaryDirectory() as td:
            path = Path(td) / "guest-resources.jsonl"
            path.write_text("".join(json.dumps(row) + "\n" for row in samples), encoding="utf-8")
            self.assertEqual(guest_resources.summarize(path, [start, end]), {
                "sample_count": 3,
                "sample_window_seconds": 3.0,
                "cpu_seconds": 1.5,
                "sampled_peak_memory_bytes": 500,
                "peak_swap_bytes": 32,
                "oom_events": 1,
                "oom_kills": 0,
            })
            with self.assertRaisesRegex(ValueError, "do not cover"):
                guest_resources.summarize(path, [start, {**end, "at": "1970-01-01T00:00:16Z"}])
            for field, value in (
                ("at", float("nan")), ("at", True), ("memory_bytes", -1),
                ("memory_bytes", float("inf")), ("swap_bytes", -1), ("cpu_usec", 1002000.5),
                ("oom", -1), ("oom_kill", False),
            ):
                with self.subTest(field=field, value=value):
                    invalid = [*samples[:2], {**samples[2], field: value}, *samples[3:]]
                    path.write_text("".join(json.dumps(row) + "\n" for row in invalid), encoding="utf-8")
                    with self.assertRaisesRegex(ValueError, field):
                        guest_resources.summarize(path, [start, end])
            samples[2]["cpu_usec"] = 1000
            path.write_text("".join(json.dumps(row) + "\n" for row in samples), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "counters reset"):
                guest_resources.summarize(path, [start, end])

    def test_captured_csv_must_match_the_measured_response_before_publication(self):
        import hashlib
        from unittest.mock import Mock, patch

        import capture_export

        csv_bytes = b"Invoice,Item\nINV-1,ITEM-1\n"
        db = Mock(site_name="bench-loadtest.localhost")
        db.query.return_value = [["424707e1-a0b3-44d8-8114-a083ca297f2f"]]
        db.compose_base.return_value = ["docker", "compose"]
        event = {
            "event": "export_complete",
            "cold_enqueue": True,
            "export_log_name": "export-log-1",
            "sha256": hashlib.sha256(csv_bytes).hexdigest(),
            "body_bytes": len(csv_bytes),
        }
        with tempfile.TemporaryDirectory() as td:
            log = Path(td) / "k6.log"
            output = Path(td) / "measured-export.csv"
            log.write_text("KHITMEE_SEASONAL_EVENT " + json.dumps(event) + "\n", encoding="utf-8")
            with patch.object(capture_export.subprocess, "run", side_effect=lambda command, stdout, **kwargs: stdout.write(b"corrupt")):
                with self.assertRaisesRegex(ValueError, "differs from the measured download"):
                    capture_export.capture_export(db, log, output)
            self.assertEqual(list(Path(td).iterdir()), [log])
            with patch.object(capture_export.subprocess, "run", side_effect=lambda command, stdout, **kwargs: stdout.write(csv_bytes)) as run:
                capture_export.capture_export(db, log, output)
            self.assertEqual(output.read_bytes(), csv_bytes)
            self.assertTrue(run.call_args.args[0][-1].endswith("/424707e1-a0b3-44d8-8114-a083ca297f2f.csv"))

    def test_windows_mount_materialization_uses_linux_modes_regresses_real_hash_mismatch(self):
        evidence = (ROOT / "fixtures" / "real" / "candidate-materialized-mode.txt").read_text(encoding="utf-8")
        self.assertIn("executable count: 0", evidence)
        self.assertIn("0o777", evidence)
        source = (ROOT / "qualify_2gb.sh").read_text(encoding="utf-8")
        self.assertIn('if [[ "$REPO_ROOT" == /mnt/* ]]; then', source)
        self.assertIn('mktemp -d /tmp/khitmee-seasonal-app-tree.XXXXXX', source)
        self.assertLess(source.index('APP_TREE_MATERIALIZED_PARENT'), source.index('app_tree.py'))

    def test_candidate_source_mount_is_readonly_regresses_real_pycache_hash_mutation(self):
        pre = (ROOT / "fixtures" / "real" / "candidate-tree-hash-pre-pycache.log").read_text(encoding="utf-8")
        post = (ROOT / "fixtures" / "real" / "candidate-tree-hash-post-pycache.log").read_text(encoding="utf-8")
        self.assertIn('TREE_HASH_EVIDENCE', pre)
        self.assertIn('TREE_HASH_EVIDENCE', post)
        self.assertNotEqual(pre.rsplit('TREE_HASH_EVIDENCE ', 1)[-1], post.rsplit('TREE_HASH_EVIDENCE ', 1)[-1])
        compose = (ROOT / "compose-observability.yaml").read_text(encoding="utf-8")
        readonly = '/srv/khitmee-perf/apps/khitmee_ops:/home/frappe/frappe-bench/apps/khitmee_ops:ro'
        compose_lines = compose.splitlines()
        def service_body(service):
            start = compose_lines.index("  " + service + ":")
            end = len(compose_lines)
            for index in range(start + 1, len(compose_lines)):
                line = compose_lines[index]
                if line.startswith("  ") and not line.startswith("   ") and line.strip():
                    end = index
                    break
            return chr(10).join(compose_lines[start:end])
        for service in ("backend", "cashier", "queue", "scheduler", "websocket"):
            self.assertIn(readonly, service_body(service), service)
        for service in ("backend", "cashier", "queue", "scheduler"):
            self.assertIn('PYTHONDONTWRITEBYTECODE: "1"', service_body(service), service)

    def test_candidate_frappe_scripts_use_bench_workdir_regresses_real_logger_failure(self):
        real_failure = (ROOT / "fixtures" / "real" / "candidate-apps-state-error.log").read_text(encoding="utf-8")
        self.assertIn("FileNotFoundError: [Errno 2] No such file or directory: '/home/frappe/logs/database.log'", real_failure)
        deploy = (ROOT / "deploy_candidate.py").read_text(encoding="utf-8")
        self.assertIn('"exec", "-T", "-w", "/home/frappe/frappe-bench/sites", "backend",', deploy)
        self.assertIn('"docker", "exec", "-w", "/home/frappe/frappe-bench/sites", backend,', deploy)

    def test_candidate_deploy_regenerates_apps_txt_before_migration_and_gates_it(self):
        deploy = (ROOT / "deploy_candidate.py").read_text(encoding="utf-8")
        service_pos = deploy.index('candidate application service deployment')
        rewrite_pos = deploy.index('regenerate apps.txt with the candidate tree mounted')
        verify_pos = deploy.index('verify candidate apps.txt against installed applications')
        migrate_pos = deploy.index('bench migrate for candidate tree')
        # The false-GO ordering went straight from service recreation to
        # migration; apps.txt rewritten by the base configurator still omitted
        # khitmee_ops. The fixed ordering must be deploy -> rewrite -> verify -> migrate.
        self.assertLess(service_pos, rewrite_pos)
        self.assertLess(rewrite_pos, verify_pos)
        self.assertLess(verify_pos, migrate_pos)
        self.assertIn("ls -1 apps > sites/apps.txt", deploy)
        self.assertIn("tabInstalled Application", deploy)
        self.assertIn("missing_from_apps_txt", deploy)

        module = self.decision_module()
        with tempfile.TemporaryDirectory() as td:
            self.write_decision_artifact(td)
            path = Path(td) / "candidate-apps.json"
            data = json.loads(path.read_text())
            # This shape represents the old failure: the database still has the
            # restored app installed, while base-generated apps.txt dropped it.
            data["apps_txt"] = ["erpnext", "frappe"]
            data["missing_from_apps_txt"] = ["khitmee_ops"]
            data["passed"] = False
            path.write_text(json.dumps(data))
            result = module.decide(td, 0, "run-1", "acceptance")
            self.assertFalse(result["candidate_apps_ok"])
            self.assertEqual(result["candidate_apps_missing"], ["khitmee_ops"])
            self.assertEqual(result["qualified"], "NO-GO")
        with tempfile.TemporaryDirectory() as td:
            self.write_decision_artifact(td)
            path = Path(td) / "candidate-apps.json"
            data = json.loads(path.read_text())
            data["apps_txt"] = ["erpnext", "frappe", "khitmee_ops", "uninstalled_extra"]
            data["extra_in_apps_txt"] = ["uninstalled_extra"]
            data["passed"] = False
            path.write_text(json.dumps(data))
            result = module.decide(td, 0, "run-1", "acceptance")
            self.assertFalse(result["candidate_apps_ok"])
            self.assertEqual(result["candidate_apps_extra"], ["uninstalled_extra"])
            self.assertEqual(result["qualified"], "NO-GO")
        with tempfile.TemporaryDirectory() as td:
            self.write_decision_artifact(td)
            result = module.decide(td, 0, "run-1", "acceptance")
            self.assertTrue(result["candidate_apps_ok"])

    def test_startup_does_not_migrate_checkout_and_migration_tree_mismatch_is_no_go(self):
        source = (ROOT / "qualify_2gb.sh").read_text(encoding="utf-8")
        startup = 'run_bash_script "$PERF_ROOT/scripts/up.sh" --profile 2gb-guest >"$ARTIFACT_DIR/up.log"'
        self.assertIn(startup, source)
        self.assertNotIn(startup.replace(" --profile", " --with-khitmee-ops --profile"), source)
        deploy = (ROOT / "deploy_candidate.py").read_text(encoding="utf-8")
        self.assertIn("MIGRATION_STATE_EVIDENCE", deploy)
        self.assertIn("migrated_app_tree_hash", deploy)
        self.assertIn("tree_hash_verified", deploy)

        module = self.decision_module()
        with tempfile.TemporaryDirectory() as td:
            self.write_decision_artifact(td)
            migration_path = Path(td) / "candidate-migration.json"
            migration = json.loads(migration_path.read_text())
            # This old evidence shape had only a successful exit code and would
            # previously have satisfied the migration gate.
            old_shape = {"required": True, "exit_code": 0}
            self.assertNotIn("migrated_app_tree_hash", old_shape)
            migration["migrated_app_tree_hash"] = "c" * 40
            migration_path.write_text(json.dumps(migration))
            result = module.decide(td, 0, "run-1", "acceptance")
            self.assertFalse(result["migration_tree_hash_ok"])
            self.assertFalse(result["qualification_evidence"])
            self.assertEqual(result["qualified"], "NO-GO")
            self.assertIn("migrated app tree digest", " ".join(result["qualification_evidence_problems"]))

        with tempfile.TemporaryDirectory() as td:
            self.write_decision_artifact(td)
            (Path(td) / "candidate-migration.json").write_text(json.dumps(old_shape))
            result = module.decide(td, 0, "run-1", "acceptance")
            self.assertEqual(result["qualified"], "NO-GO")
            self.assertIn("migrated app tree digest", " ".join(result["qualification_evidence_problems"]))

    def test_owner_environment_attestation_is_required_and_cross_checked(self):
        spec = importlib.util.spec_from_file_location("environment_attestation", ROOT / "environment_attestation.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        guest_evidence = {
            "online_cpu_count": 2,
            "guest_mem_total_mib": 1980.0,
            "guest_swap_total_bytes": 0,
        }
        generator_evidence = {
            "generator_endpoint": "tcp://builder.example:2375",
            "generator_daemon_identity": {"name": "builder"},
        }

        def write_attestation(directory, guest_memory=2048, guest_vcpus=2, swap=0, generator_host="builder", address="builder.example"):
            data = {
                "schema_version": "seasonal-environment-attestation-v1",
                "attested_at": "2026-11-28T00:00:00Z",
                "owner": "environment-owner",
                "guest": {
                    "host_identity": "hypervisor-a",
                    "vm_identity": "qualification-vm",
                    "vcpus": guest_vcpus,
                    "assigned_memory_mib": guest_memory,
                    "swap_mib": swap,
                },
                "load_generator": {"host_identity": generator_host, "address": address},
            }
            path = Path(directory) / "environment.json"
            path.write_text(json.dumps(data))
            return path

        with tempfile.TemporaryDirectory() as td:
            valid_path = write_attestation(td)
            valid = module.validate(valid_path, guest_evidence, generator_evidence)
            self.assertTrue(valid["passed"], valid["problems"])

            # Red/green trust boundary: 1980 MiB visible memory is consistent
            # with a normal 2048 MiB assignment, but the in-guest measurement
            # alone cannot distinguish it from an oversized/undersized assignment.
            self.assertGreaterEqual(1980.0, 2048.0 * 0.9)
            oversized_path = write_attestation(td, guest_memory=2112)
            oversized = module.validate(oversized_path, guest_evidence, generator_evidence)
            self.assertFalse(oversized["passed"])
            self.assertIn("exactly 2048 MiB", " ".join(oversized["problems"]))
            undersized_path = write_attestation(td, guest_memory=1984)
            undersized = module.validate(undersized_path, guest_evidence, generator_evidence)
            self.assertFalse(undersized["passed"])

            # A distinct Docker daemon ID on the same machine would pass the
            # round-3 daemon comparison; owner identity evidence must reject it.
            same_machine_path = write_attestation(td, generator_host="qualification-vm")
            same_machine = module.validate(same_machine_path, guest_evidence, generator_evidence)
            self.assertFalse(same_machine["passed"])
            self.assertIn("distinct from the guest", " ".join(same_machine["problems"]))
            mismatch_path = write_attestation(td, address="other-builder.example")
            mismatch = module.validate(mismatch_path, guest_evidence, generator_evidence)
            self.assertFalse(mismatch["passed"])

            strict_data = json.loads(valid_path.read_text())
            strict_data["owner"] = 42
            strict_path = Path(td) / "strict-owner.json"
            strict_path.write_text(json.dumps(strict_data))
            strict_owner = module.validate(strict_path, guest_evidence, generator_evidence)
            self.assertFalse(strict_owner["passed"])
            self.assertIn("owner is not a non-empty string", " ".join(strict_owner["problems"]))

            strict_data = json.loads(valid_path.read_text())
            strict_data["attested_at"] = "not-a-timestamp"
            strict_path = Path(td) / "strict-time.json"
            strict_path.write_text(json.dumps(strict_data))
            strict_time = module.validate(strict_path, guest_evidence, generator_evidence)
            self.assertFalse(strict_time["passed"])
            self.assertIn("ISO-8601", " ".join(strict_time["problems"]))

            strict_data = json.loads(valid_path.read_text())
            strict_data["guest"]["vcpus"] = "2"
            strict_path = Path(td) / "strict-vcpus.json"
            strict_path.write_text(json.dumps(strict_data))
            strict_vcpus = module.validate(strict_path, guest_evidence, generator_evidence)
            self.assertFalse(strict_vcpus["passed"])
            self.assertIn("guest.vcpus is not an integer", " ".join(strict_vcpus["problems"]))
            self.assertIn("does not match owner-declared generator address", " ".join(mismatch["problems"]))

        decision = self.decision_module()
        with tempfile.TemporaryDirectory() as td:
            self.write_decision_artifact(td)
            (Path(td) / "environment-attestation.json").unlink()
            result = decision.decide(td, 0, "run-1", "acceptance")
            self.assertFalse(result["environment_attestation_ok"])
            self.assertFalse(result["qualification_evidence"])
            self.assertEqual(result["qualified"], "NO-GO")
        with tempfile.TemporaryDirectory() as td:
            self.write_decision_artifact(td)
            path = Path(td) / "environment-attestation.json"
            data = json.loads(path.read_text())
            data["passed"] = False
            data["attestation"] = "diagnostic"
            path.write_text(json.dumps(data))
            result = decision.decide(td, 0, "run-1", "acceptance")
            self.assertEqual(result["qualified"], "NO-GO")

        source = (ROOT / "qualify_2gb.sh").read_text(encoding="utf-8")
        self.assertIn("--environment-attestation PATH", source)
        self.assertIn("Owner environment attestation procedure:", source)
        self.assertTrue((ROOT / "environment-attestation.schema.json").is_file())
        self.assertTrue((ROOT / "environment-attestation.example.json").is_file())

    def test_unchecked_environment_generator_never_qualifies(self):
        module = self.decision_module()
        with tempfile.TemporaryDirectory() as td:
            self.write_decision_artifact(td)
            path = Path(td) / "environment-attestation.json"
            data = json.loads(path.read_text())
            data["load_generator"]["checked"] = False
            path.write_text(json.dumps(data))
            result = module.decide(td, 0, "run-1", "acceptance")
            self.assertEqual(result["qualified"], "NO-GO")
            self.assertIn("unchecked", " ".join(result["qualification_evidence_problems"]))
        with tempfile.TemporaryDirectory() as td:
            self.write_decision_artifact(td)
            path = Path(td) / "environment-attestation.json"
            data = json.loads(path.read_text())
            data["load_generator"]["distinct_from_guest"] = False
            path.write_text(json.dumps(data))
            result = module.decide(td, 0, "run-1", "acceptance")
            self.assertEqual(result["qualified"], "NO-GO")

    def test_on_guest_load_generator_is_diagnostic_and_never_qualifies(self):
        spec = importlib.util.spec_from_file_location("load_generator_attestation", ROOT / "load_generator_attestation.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)

        identities = {
            "": {"daemon_id": "local-daemon", "name": "guest-docker"},
            "tcp://builder.example:2375": {"daemon_id": "remote-daemon", "name": "builder"},
        }
        remote = module.attest("docker", "tcp://builder.example:2375", info_reader=lambda endpoint: identities[endpoint])
        self.assertTrue(remote["passed"], remote["problems"])
        self.assertTrue(remote["off_guest"])
        self.assertEqual(remote["generator_daemon_identity"]["daemon_id"], "remote-daemon")

        local = module.attest("docker", "", info_reader=lambda endpoint: identities[endpoint])
        self.assertFalse(local["passed"])
        self.assertEqual(local["attestation"], "diagnostic")
        same_daemon = module.attest(
            "docker",
            "tcp://builder.example:2375",
            info_reader=lambda endpoint: {"daemon_id": "same-daemon", "name": "forwarded"},
        )
        self.assertFalse(same_daemon["passed"])
        self.assertIn("same Docker daemon", " ".join(same_daemon["problems"]))

        decision = self.decision_module()
        with tempfile.TemporaryDirectory() as td:
            self.write_decision_artifact(td)
            (Path(td) / "load-generator-attestation.json").write_text(json.dumps(local))
            result = decision.decide(td, 0, "run-1", "acceptance")
            self.assertFalse(result["load_generator_ok"])
            self.assertFalse(result["qualification_evidence"])
            self.assertEqual(result["qualified"], "NO-GO")
            self.assertIn("off-guest k6", " ".join(result["qualification_evidence_problems"]))
        with tempfile.TemporaryDirectory() as td:
            self.write_decision_artifact(td)
            (Path(td) / "load-generator-attestation.json").unlink()
            result = decision.decide(td, 0, "run-1", "acceptance")
            self.assertEqual(result["qualified"], "NO-GO")
            self.assertIn("off-guest k6", " ".join(result["qualification_evidence_problems"]))

        runner = (ROOT.parent / "k6" / "run_k6.sh").read_text(encoding="utf-8")
        self.assertIn('K6_DOCKER_HOST="${K6_DOCKER_HOST:-}"', runner)
        self.assertIn('k6_docker network inspect', runner)
        self.assertIn('k6_docker "${DOCKER_CMD[@]}"', runner)

    def test_failed_or_missing_attribution_collection_blocks_qualification(self):
        module = self.decision_module()
        with tempfile.TemporaryDirectory() as td:
            self.write_decision_artifact(td)
            summary = Path(td) / "attribution" / "attribution-summary.json"
            data = json.loads(summary.read_text())
            data["collection_passed"] = False
            data["collection_problems"] = ["zero Gunicorn application records parsed"]
            summary.write_text(json.dumps(data))
            result = module.decide(td, 0, "run-1", "acceptance")
            self.assertFalse(result["attribution_collection_ok"])
            self.assertFalse(result["qualification_evidence"])
            self.assertEqual(result["qualified"], "NO-GO")
            self.assertIn("attribution collection", " ".join(result["qualification_evidence_problems"]))
        with tempfile.TemporaryDirectory() as td:
            self.write_decision_artifact(td)
            # The pre-fix decision had no attribution input at all, so this
            # missing file shape would not have blocked qualification.
            (Path(td) / "attribution" / "attribution-summary.json").unlink()
            result = module.decide(td, 0, "run-1", "acceptance")
            self.assertFalse(result["attribution_collection_ok"])
            self.assertEqual(result["qualified"], "NO-GO")

    def test_qualification_rejects_conflicting_database_and_ingress_receipts(self):
        module = self.decision_module()
        for path, changes, reported_gate in (
            ("seasonal-verification.json", {"passed": False}, "independent_database_correctness_ok"),
            ("seasonal-verification.json", {"run_id": "old-run"}, "independent_database_correctness_ok"),
            ("seasonal-verification.json", {"unknown": 27}, "independent_database_correctness_ok"),
            ("attribution/attribution-summary.json", {"run_id": "old-run"}, "attribution_collection_ok"),
            ("attribution/attribution-summary.json", {"request_id_prefix": "old-run-vu"}, "attribution_collection_ok"),
        ):
            with self.subTest(changes=changes), tempfile.TemporaryDirectory() as td:
                self.write_decision_artifact(td)
                self.assertEqual(module.decide(td, 0, "run-1", "acceptance")["qualified"], "GO")
                receipt = Path(td) / path
                data = json.loads(receipt.read_text())
                receipt.write_text(json.dumps({**data, **changes}))
                result = module.decide(td, 0, "run-1", "acceptance")
                self.assertFalse(result[reported_gate], result)
                self.assertEqual(result["qualified"], "NO-GO")

    def test_qualification_binds_k6_log_to_expected_run(self):
        module = self.decision_module()
        with tempfile.TemporaryDirectory() as td:
            self.write_decision_artifact(td)
            log = Path(td) / "k6.log"
            log.write_text(log.read_text().replace('"run_id": "run-1"', '"run_id": "other-run"'))
            result = module.decide(td, 0, "run-1", "acceptance")
            self.assertEqual(result["qualified"], "NO-GO")
            self.assertIn("k6 log run_id does not match", " ".join(result["qualification_evidence_problems"]))

    def test_qualification_database_receipt_binds_exact_vouchers(self):
        module = self.decision_module()
        with tempfile.TemporaryDirectory() as td:
            self.write_decision_artifact(td)
            self.assertEqual(module.decide(td, 0, "run-1", "acceptance")["qualified"], "GO")
            log = Path(td) / "k6.log"
            log.write_bytes(log.read_bytes().replace(b'"SI-001"', b'"SI-002"'))
            result = module.decide(td, 0, "run-1", "acceptance")
            self.assertFalse(result["independent_database_correctness_ok"], result)
            self.assertEqual(result["qualified"], "NO-GO")

    def test_qualification_attribution_binds_exact_k6_log_and_summary(self):
        module = self.decision_module()
        for filename in ("k6.log", "k6-summary.json"):
            with self.subTest(filename=filename), tempfile.TemporaryDirectory() as td:
                self.write_decision_artifact(td)
                self.assertEqual(module.decide(td, 0, "run-1", "acceptance")["qualified"], "GO")
                artifact = Path(td)
                changed = (artifact / filename).read_bytes() + b"\n"
                (artifact / filename).write_bytes(changed)
                if filename == "k6.log":
                    verifier_path = artifact / "seasonal-verification.json"
                    database_receipt = json.loads(verifier_path.read_bytes())
                    database_receipt["k6_log_sha256"] = hashlib.sha256(changed).hexdigest()
                    verifier_path.write_text(json.dumps(database_receipt))
                result = module.decide(td, 0, "run-1", "acceptance")
                self.assertTrue(result["independent_database_correctness_ok"], result)
                self.assertFalse(result["attribution_collection_ok"], result)
                self.assertEqual(result["qualified"], "NO-GO")

    def test_smoke_workload_pass_can_never_qualify_as_2gb(self):
        module = self.decision_module()
        with tempfile.TemporaryDirectory() as td:
            self.write_decision_artifact(td, profile="smoke")
            result = module.decide(td, 0, "run-1", "smoke")
            self.assertTrue(result["workload_passed"])
            self.assertFalse(result["qualification_evidence"])
            self.assertEqual(result["qualified"], "NO-GO")
            self.assertEqual(result["verdict"], "NO-GO")
            self.assertIn("full-hour acceptance", " ".join(result["qualification_evidence_problems"]))

    def test_radical_receipts_cannot_qualify_under_the_frozen_guest_envelope(self):
        module = self.decision_module()
        with tempfile.TemporaryDirectory() as td:
            self.write_decision_artifact(td)
            for phase in ("before", "after"):
                path = Path(td) / f"resource-proof-{phase}.json"
                receipt = json.loads(path.read_bytes())
                receipt.update(runtime_profile="radical-2gb", passed=True)
                path.write_text(json.dumps(receipt))
            result = module.decide(td, 0, "run-1", "acceptance")
            self.assertTrue(result["workload_passed"])
            self.assertFalse(result["qualified_passed"])
            self.assertNotEqual(result["exit_code"], 0)
            self.assertIn("radical-2gb", " ".join(result["qualification_evidence_problems"]))

            # The high-rate diagnostic runner must emit a NO-GO receipt, not
            # bail out in argparse or silently restrict the measured rate.
            status = module.main([
                "--artifact-dir", td, "--workload-exit", "0", "--run-id", "run-1",
                "--seasonal-profile", "acceptance", "--steady-rate", "150",
            ])
            receipt = json.loads((Path(td) / "final-result.json").read_bytes())
            self.assertEqual(receipt["requested_steady_rate"], 150)
            self.assertFalse(receipt["qualified_passed"])
            self.assertEqual(status, receipt["exit_code"])
            self.assertNotEqual(status, 0)

    def test_postrun_resource_identity_restart_and_oom_delta_invalidates_qualification(self):
        module = self.decision_module()
        with tempfile.TemporaryDirectory() as td:
            self.write_decision_artifact(td, restart_after=1)
            result = module.decide(td, 0, "run-1", "acceptance")
            self.assertFalse(result["resource_window_ok"])
            self.assertFalse(result["qualification_evidence"])
            self.assertEqual(result["qualified"], "NO-GO")
            self.assertIn("restart count changed", " ".join(result["resource_window_problems"]))
        comparison = module.resource_window_comparison(
            {"services": [{"service": "db", "id": "one", "restart_count": 0, "oom_killed": False, "started_at": "t0", "pid": 10}]},
            {"services": [{"service": "db", "id": "two", "restart_count": 0, "oom_killed": True, "started_at": "t0", "pid": 10}]},
        )
        self.assertFalse(comparison["passed"])
        self.assertIn("container identity changed", " ".join(comparison["problems"]))
        self.assertIn("OOM state changed", " ".join(comparison["problems"]))
        incomplete = module.resource_window_comparison(
            {"services": [{"service": "db", "id": "one", "oom_killed": False, "started_at": "t0", "pid": 10}]},
            {"services": [{"service": "db", "id": "one", "restart_count": 0, "oom_killed": False, "started_at": "t0", "pid": 10}]},
        )
        self.assertFalse(incomplete["passed"])
        self.assertIn("restart counter evidence missing", " ".join(incomplete["problems"]))

    def test_alternate_verified_fixture_is_diagnostic_and_never_qualifies(self):
        module = self.decision_module()
        alternate = "d" * 64
        # The old length-only predicate accepted this shape as fixture evidence.
        self.assertEqual(len(alternate), 64)
        with tempfile.TemporaryDirectory() as td:
            self.write_decision_artifact(td)
            fixture_path = Path(td) / "fixture-restore.json"
            fixture = json.loads(fixture_path.read_text())
            fixture["fixture_sha256"] = alternate
            fixture["archive"] = "/srv/khitmee-lab/operator/fixtures/" + alternate + ".tar.gz"
            fixture_path.write_text(json.dumps(fixture))
            result = module.decide(td, 0, "run-1", "acceptance")
            self.assertFalse(result["fixture_is_acceptance_pin"])
            self.assertFalse(result["fixture_evidence_ok"])
            self.assertFalse(result["qualification_evidence"])
            self.assertEqual(result["qualified"], "NO-GO")
            self.assertIn("not the pinned acceptance fixture", " ".join(result["qualification_evidence_problems"]))
            self.assertEqual(result["pinned_acceptance_fixture_sha256"], "0e9188bff3dbbfca937ae88451e2738c8da4d8780308e657cf58eb9c8af8e3dd")

    def test_manual_container_restart_is_detected_without_restart_count(self):
        module = self.decision_module()
        before = {"services": [{"service": "backend", "id": "same", "restart_count": 0, "oom_killed": False, "started_at": "t0", "pid": 100}]}
        after = {"services": [{"service": "backend", "id": "same", "restart_count": 0, "oom_killed": False, "started_at": "t1", "pid": 140}]}
        # The old identity tuple (same container id and zero RestartCount)
        # would have treated this manual stop/start as unchanged.
        self.assertEqual(before["services"][0]["id"], after["services"][0]["id"])
        self.assertEqual(before["services"][0]["restart_count"], after["services"][0]["restart_count"])
        comparison = module.resource_window_comparison(before, after)
        self.assertFalse(comparison["passed"])
        self.assertIn("start timestamp changed", " ".join(comparison["problems"]))
        self.assertIn("process id changed", " ".join(comparison["problems"]))

        missing = module.resource_window_comparison(
            before,
            {"services": [{"service": "backend", "id": "same", "restart_count": 0, "oom_killed": False, "pid": 100}]},
        )
        self.assertFalse(missing["passed"])
        self.assertIn("start timestamp evidence missing", " ".join(missing["problems"]))

        resource = self.resource_module()
        proof = self.collect_fake_resource_proof(resource, 0)
        backend = next(row for row in proof["services"] if row["service"] == "backend")
        self.assertEqual(backend["started_at"], "2026-01-01T00:00:00.000000001Z")
        self.assertEqual(backend["pid"], 100)

        with tempfile.TemporaryDirectory() as td:
            self.write_decision_artifact(td)
            before_proof = json.loads((Path(td) / "resource-proof-before.json").read_text())
            after_proof = json.loads((Path(td) / "resource-proof-after.json").read_text())
            before_proof["services"][0]["pid"] = 100
            after_proof["services"][0]["pid"] = 140
            after_proof["services"][0]["started_at"] = "2026-01-01T00:00:01Z"
            (Path(td) / "resource-proof-before.json").write_text(json.dumps(before_proof))
            (Path(td) / "resource-proof-after.json").write_text(json.dumps(after_proof))
            result = module.decide(td, 0, "run-1", "acceptance")
            self.assertFalse(result["resource_window_ok"])
            self.assertEqual(result["qualified"], "NO-GO")

    def test_migration_tree_hash_comes_from_mounted_files_pre_and_post(self):
        spec = importlib.util.spec_from_file_location("git_tree_hash", ROOT / "git_tree_hash.py")
        hasher = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(hasher)
        with tempfile.TemporaryDirectory() as td:
            repo = Path(td) / "repo"
            target = repo / "apps" / "khitmee_ops"
            (target / "sub").mkdir(parents=True)
            (target / "a.txt").write_bytes(b"hello" + bytes([10]))
            (target / "sub" / "b.txt").write_bytes(b"world")
            subprocess.run(["git", "-C", str(repo), "init", "-q"], check=True, stdout=subprocess.DEVNULL)
            subprocess.run(["git", "-C", str(repo), "add", "."], check=True, stdout=subprocess.DEVNULL)
            subprocess.run(["git", "-C", str(repo), "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "init"], check=True, stdout=subprocess.DEVNULL)
            expected = subprocess.check_output(["git", "-C", str(repo), "rev-parse", "HEAD:apps/khitmee_ops"], text=True).strip()
            self.assertEqual(hasher.git_tree_hash(target), expected)
            # Mutating a mounted file must change the same Git-compatible digest.
            (target / "a.txt").write_bytes(b"mutated" + bytes([10]))
            self.assertNotEqual(hasher.git_tree_hash(target), expected)

        deploy = (ROOT / "deploy_candidate.py").read_text(encoding="utf-8")
        pre_pos = deploy.index("pre-migration mounted tree hash")
        migrate_pos = deploy.index("bench migrate for candidate tree")
        post_pos = deploy.index("post-migration mounted tree hash")
        marker_pos = deploy.index("record migrated candidate tree hash")
        self.assertLess(pre_pos, migrate_pos)
        self.assertLess(migrate_pos, post_pos)
        self.assertLess(post_pos, marker_pos)
        self.assertIn("expected_tree_hash == pre_migration_tree_hash == post_migration_tree_hash", deploy)
        self.assertIn("read_only: true", (ROOT / "khitmee-migration-readonly.yaml").read_text(encoding="utf-8"))

        module = self.decision_module()
        with tempfile.TemporaryDirectory() as td:
            self.write_decision_artifact(td)
            migration_path = Path(td) / "candidate-migration.json"
            migration = json.loads(migration_path.read_text())
            migration["post_migration_app_tree_hash"] = "c" * 40
            migration_path.write_text(json.dumps(migration))
            result = module.decide(td, 0, "run-1", "acceptance")
            self.assertFalse(result["migration_tree_hash_ok"])
            self.assertEqual(result["qualified"], "NO-GO")
        with tempfile.TemporaryDirectory() as td:
            self.write_decision_artifact(td)
            migration_path = Path(td) / "candidate-migration.json"
            migration = json.loads(migration_path.read_text())
            # The round-3 marker shape proved only that the script read back
            # its own expected input; it had no mounted-file pre/post digests.
            for key in ("pre_migration_app_tree_hash", "post_migration_app_tree_hash", "hash_algorithm"):
                migration.pop(key, None)
            migration_path.write_text(json.dumps(migration))
            result = module.decide(td, 0, "run-1", "acceptance")
            self.assertFalse(result["migration_tree_hash_ok"])
            self.assertEqual(result["qualified"], "NO-GO")

    def test_full_acceptance_requires_guest_and_oracle_and_can_qualify(self):
        module = self.decision_module()
        with tempfile.TemporaryDirectory() as td:
            self.write_decision_artifact(td)
            result = module.decide(td, 0, "run-1", "acceptance")
            self.assertTrue(result["qualification_evidence"], result["qualification_evidence_problems"])
            self.assertEqual(result["qualified"], "GO")
            self.assertEqual(result["fixture_sha256"], "0e9188bff3dbbfca937ae88451e2738c8da4d8780308e657cf58eb9c8af8e3dd")
            self.assertEqual(result["fixture_manifest_sha256"], "c" * 64)
            self.assertTrue(result["fixture_restore_passed"])
        with tempfile.TemporaryDirectory() as td:
            self.write_decision_artifact(td, oracle=False)
            result = module.decide(td, 0, "run-1", "acceptance")
            self.assertFalse(result["oracle_evidence_ok"])
            self.assertEqual(result["qualified"], "NO-GO")

    def test_decision_cli_exit_code_matches_qualification_receipt(self):
        from contextlib import redirect_stdout
        from io import StringIO

        module = self.decision_module()
        for oracle, expected_status in ((True, 0), (False, 7)):
            with self.subTest(oracle=oracle), tempfile.TemporaryDirectory() as root:
                self.write_decision_artifact(root, oracle=oracle)
                with redirect_stdout(StringIO()):
                    status = module.main([
                        "--artifact-dir", root, "--workload-exit", "0",
                        "--run-id", "run-1", "--seasonal-profile", "acceptance",
                    ])
                receipt = json.loads((Path(root) / "final-result.json").read_text(encoding="utf-8"))
                self.assertEqual(status, expected_status)
                self.assertEqual(status, receipt["exit_code"])

    def resource_module(self):
        spec = importlib.util.spec_from_file_location("resource_proof", ROOT / "resource_proof.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        return module

    def fake_guest_inspect(self, module, service, restart_count=0, include_restart=True, *, runtime_profile="adr-2gb-guest"):
        memory_limits = module.EXPECTED_MEMORY_MIB | module.PROFILE_MEMORY_OVERRIDES[runtime_profile]
        memory = memory_limits[service] * 1024**2
        info = {
            "Id": (service.replace("-", "0") + "0" * 64)[:64],
            "Name": "/khitmee-perf-" + service + "-1",
            "Created": "2026-01-01T00:00:00Z",
            "Config": {"Image": "perf", "Labels": {"com.docker.compose.service": service}},
            "HostConfig": {
                "Memory": memory,
                "NanoCpus": 0,
                "CpuShares": module.EXPECTED_CPU_SHARES.get(service, 1024),
                "CgroupParent": module.EXPECTED_CGROUP_PARENT,
            },
            "State": {"Running": service != "configurator", "Pid": 100 if service != "configurator" else 0, "StartedAt": "2026-01-01T00:00:00.000000001Z", "OOMKilled": False},
        }
        if include_restart:
            info["RestartCount"] = restart_count
        return info

    def collect_fake_resource_proof(
        self, module, restart_count=0, omit_restart=False, extra_containers=(), *,
        runtime_profile="adr-2gb-guest", omit_service=None,
    ):
        containers = [
            self.fake_guest_inspect(module, service, restart_count, not (omit_restart and service == "backend"),
                                    runtime_profile=runtime_profile)
            for service in module.EXPECTED_MEMORY_MIB | module.PROFILE_MEMORY_OVERRIDES[runtime_profile]
            if service != omit_service
        ]
        containers.extend(extra_containers)
        original_inspect = module.inspect_containers
        original_cgroup = module.cgroup_limits

        def fake_cgroup(info):
            running = bool((info.get("State") or {}).get("Running"))
            return {
                "cgroup_memory_max_bytes": (info.get("HostConfig") or {}).get("Memory") if running else None,
                "cgroup_cpu_limit": None,
                "cgroup_cpu_max_text": "max" if running else "",
                "cgroup_path": "/sys/fs/cgroup/khitmeeperf.slice/docker-test.scope" if running else "",
            }

        module.inspect_containers = lambda: containers
        module.cgroup_limits = fake_cgroup
        try:
            return module.proof(runtime_profile)
        finally:
            module.inspect_containers = original_inspect
            module.cgroup_limits = original_cgroup

    def test_resource_proof_requires_one_running_container_per_profile_service(self):
        resource = self.resource_module()
        extra = self.fake_guest_inspect(resource, "backend")
        extra.update(Id="f" * 64, Name="/khitmee-perf-backend-extra", Created="2025-12-31T23:59:59Z")
        for service, problem in (
            ("backend", "multiple running containers for service backend"),
            ("counter-read", "unexpected running project service counter-read"),
            ("configurator", "unexpected running project service configurator"),
        ):
            with self.subTest(service=service):
                extra["Config"]["Labels"]["com.docker.compose.service"] = service
                measured = self.collect_fake_resource_proof(resource, extra_containers=(extra,))
                self.assertFalse(measured["measurement_passed"], measured["problems"])
                self.assertIn(problem, " ".join(measured["measurement_problems"]))

    def test_resource_proof_enforces_each_declared_profile_roster(self):
        resource = self.resource_module()
        for profile, extra_services, limit in (
            ("adr-2gb-guest", set(), 1728),
            ("adr0009-control", {"sale-posting"}, 1984),
            ("adr0009-write-admission", {"sale-posting", "counter-read"}, 1936),
        ):
            with self.subTest(profile=profile):
                exact = self.collect_fake_resource_proof(resource, runtime_profile=profile)
                self.assertTrue(exact["passed"], exact["problems"])
                self.assertEqual(exact["workload_memory_limit_total_mib"], limit)
                roster = {row["service"] for row in exact["services"]}
                self.assertEqual(roster, set(resource.SERVICES) | extra_services)
                for service in sorted(extra_services):
                    missing = self.collect_fake_resource_proof(resource, runtime_profile=profile, omit_service=service)
                    self.assertFalse(missing["measurement_passed"])
                    self.assertIn(f"missing container for service {service}", missing["problems"])
                    duplicate = self.fake_guest_inspect(resource, service, runtime_profile=profile)
                    doubled = self.collect_fake_resource_proof(
                        resource, runtime_profile=profile, extra_containers=(duplicate,),
                    )
                    self.assertFalse(doubled["measurement_passed"])
                    self.assertTrue(any(
                        problem.startswith(f"multiple running containers for service {service}:")
                        for problem in doubled["problems"]
                    ))

    def test_qualification_rejects_measured_diagnostics_and_falsely_relabeled_resource_evidence(self):
        resource = self.resource_module()
        module = self.decision_module()
        with tempfile.TemporaryDirectory() as td:
            self.write_decision_artifact(td)
            artifact = Path(td)
            before = artifact / "resource-proof-before.json"
            after = artifact / "resource-proof-after.json"
            frozen = json.loads(before.read_text())

            def decide():
                return module.decide(artifact, 0, "run-1", "acceptance")

            self.assertTrue(decide()["qualified_passed"])
            for profile, headroom in (("adr0009-control", 64), ("adr0009-write-admission", 112)):
                observed = self.collect_fake_resource_proof(resource, runtime_profile=profile)
                self.assertTrue(observed["passed"])
                self.assertEqual(observed["os_headroom_mib"], headroom)
                disguised = {**frozen, "services": observed["services"]}
                for report in (observed, disguised):
                    with self.subTest(profile=profile, relabeled=report is disguised):
                        for path in (before, after):
                            path.write_text(json.dumps(report))
                        result = decide()
                        self.assertTrue(result["qualification_resource_measurement_ok"])
                        self.assertTrue(result["qualification_resource_budget_ok"])
                        self.assertFalse(result["qualification_frozen_resource_envelope_ok"])
                        self.assertEqual(result["qualified"], "NO-GO")
                        self.assertIn("alternate profiles are diagnostic only", " ".join(result["qualification_evidence_problems"]))
            before.write_text(json.dumps(frozen))
            truncated = {**frozen, "services": frozen["services"][:-1]}
            kernel_limits_disagree = {
                **frozen,
                "services": [
                    {**row, "cgroup_memory_max_bytes": row["memory_limit_bytes"] + 1024**2}
                    if row["running"] else row for row in frozen["services"]
                ],
            }
            for report in (truncated, kernel_limits_disagree):
                after.write_text(json.dumps(report))
                result = decide()
                self.assertTrue(result["qualification_resource_measurement_ok"])
                self.assertFalse(result["qualification_frozen_resource_envelope_ok"])
                self.assertEqual(result["qualified"], "NO-GO")

    def test_resource_proof_accepts_older_stopped_copy_of_running_service(self):
        resource = self.resource_module()
        stale = self.fake_guest_inspect(resource, "backend")
        stale.update(Id="f" * 64, Created="2025-12-31T23:59:59Z")
        stale["State"].update(Running=False, Pid=0)
        measured = self.collect_fake_resource_proof(resource, extra_containers=(stale,))
        self.assertTrue(measured["measurement_passed"], measured["problems"])
        backend = next(row for row in measured["services"] if row["service"] == "backend")
        self.assertNotEqual(backend["id"], stale["Id"])

    def test_restart_counter_is_collected_from_top_level_and_drives_no_go(self):
        resource = self.resource_module()
        before = self.collect_fake_resource_proof(resource, 0)
        after = self.collect_fake_resource_proof(resource, 1)
        self.assertTrue(before["measurement_passed"], before["problems"])
        backend = next(row for row in after["services"] if row["service"] == "backend")
        self.assertEqual(backend["restart_count"], 1)
        missing = self.collect_fake_resource_proof(resource, 0, omit_restart=True)
        self.assertFalse(missing["measurement_passed"])
        self.assertIn("missing top-level Docker RestartCount evidence", " ".join(missing["measurement_problems"]))

        original_inspect = resource.inspect_containers
        original_cgroup = resource.cgroup_limits
        quota_containers = [self.fake_guest_inspect(resource, service, 0) for service in resource.SERVICES]
        backend_info = next(row for row in quota_containers if row["Config"]["Labels"]["com.docker.compose.service"] == "backend")
        backend_info["HostConfig"]["NanoCpus"] = 500000000
        resource.inspect_containers = lambda: quota_containers
        resource.cgroup_limits = lambda info: {"cgroup_memory_max_bytes": (info.get("HostConfig") or {}).get("Memory"), "cgroup_cpu_limit": None, "cgroup_cpu_max_text": "max 100000", "cgroup_path": "scope"}
        try:
            quota = resource.proof()
        finally:
            resource.inspect_containers = original_inspect
            resource.cgroup_limits = original_cgroup
        self.assertFalse(quota["measurement_passed"])
        self.assertIn("backend has a child CPU quota", " ".join(quota["measurement_problems"]))

        module = self.decision_module()
        with tempfile.TemporaryDirectory() as td:
            self.write_decision_artifact(td)
            (Path(td) / "resource-proof-before.json").write_text(json.dumps(before))
            (Path(td) / "resource-proof-after.json").write_text(json.dumps(after))
            result = module.decide(td, 0, "run-1", "acceptance")
            self.assertFalse(result["resource_window_ok"])
            self.assertEqual(result["qualified"], "NO-GO")
            self.assertIn("backend: restart count changed 0 -> 1", result["resource_window_problems"])

    def test_guest_membership_checks_running_extras_and_allows_completed_configurator(self):
        spec = importlib.util.spec_from_file_location("guest_attestation", ROOT / "guest_attestation.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        parent = "/sys/fs/cgroup/khitmeeperf.slice"
        names = [*module.SERVICES, "counter-read", "configurator"]
        inspected = {
            name: {
                "Id": name, "Config": {"Labels": {"com.docker.compose.service": name}},
                "State": {"Running": True, "Pid": index},
            }
            for index, name in enumerate(names, 1)
        }
        inspected["configurator"]["State"] = {"Running": False, "Status": "exited", "ExitCode": 0}
        extra_pid = inspected["counter-read"]["State"]["Pid"]
        with (
            patch.object(module.subprocess, "run", return_value=SimpleNamespace(returncode=0, stdout="\n".join(names))),
            patch.object(module, "docker_json", side_effect=lambda command: [inspected[command[-1]]]),
            patch.object(module, "container_cgroup", side_effect=lambda pid: f"{parent}/child-{pid}.scope") as cgroups,
        ):
            members, problems = module.service_membership("khitmee-perf", parent)
            self.assertEqual(problems, [])
            self.assertEqual({row["service"] for row in members}, set(names) - {"configurator"})
            self.assertTrue(all(row["member"] for row in members))
            cgroups.assert_any_call(extra_pid)
            self.assertNotIn(0, [call.args[0] for call in cgroups.call_args_list])

            cgroups.side_effect = lambda pid: "/sys/fs/cgroup/other.scope" if pid == extra_pid else f"{parent}/child.scope"
            inspected["configurator"]["State"]["ExitCode"] = 1
            _, problems = module.service_membership("khitmee-perf", parent)
            self.assertIn("counter-read is not inside the attested parent cgroup", problems)
            self.assertIn("configurator stopped before membership attestation", problems)

    def test_oversized_guest_memory_is_diagnostic_under_one_sided_window(self):
        spec = importlib.util.spec_from_file_location("guest_attestation", ROOT / "guest_attestation.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        # Reproduce the old two-sided acceptance shape: 2200 MiB was inside
        # 2048 MiB +/- 10%, so the former check would have qualified it.
        self.assertLessEqual(2200.0, 2048.0 * 1.10)
        with tempfile.TemporaryDirectory() as td:
            parent = Path(td) / "khitmeeperf.slice"
            parent.mkdir()
            (parent / "cpuset.cpus.effective").write_text("2-3")
            (parent / "cpu.max").write_text("200000 100000")
            (parent / "memory.max").write_text(str(2 * 1024**3))
            (parent / "memory.swap.max").write_text("0")
            members = ([{"service": service, "member": True} for service in module.SERVICES], [])

            def facts(memory_mib):
                return {
                    "online_cpu_count": 2,
                    "nproc_count": 2,
                    "guest_mem_total_bytes": int(memory_mib * 1024**2),
                    "guest_swap_total_bytes": 0,
                }

            def attest(memory_mib):
                return module.attest(
                    str(parent),
                    fact_reader=lambda: facts(memory_mib),
                    membership_reader=lambda project, parent_path: members,
                )

            oversized = attest(2200)
            self.assertFalse(oversized["dedicated_guest_passed"])
            self.assertFalse(oversized["passed"])
            self.assertEqual(oversized["attestation"], "diagnostic")
            self.assertIn("no more than 2048 MiB", " ".join(oversized["guest_problems"]))

            reserved = attest(1980)
            self.assertTrue(reserved["dedicated_guest_passed"], reserved["guest_problems"])
            self.assertTrue(reserved["passed"], reserved["problems"])
            self.assertEqual(reserved["attestation"], "qualifying")

    def test_larger_host_slice_is_diagnostic_and_never_qualified(self):
        spec = importlib.util.spec_from_file_location("guest_attestation", ROOT / "guest_attestation.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        with tempfile.TemporaryDirectory() as td:
            parent = Path(td) / "khitmeeperf.slice"
            parent.mkdir()
            (parent / "cpuset.cpus.effective").write_text("2-3")
            (parent / "cpu.max").write_text("200000 100000")
            (parent / "memory.max").write_text(str(2 * 1024**3))
            (parent / "memory.swap.max").write_text("0")
            members = ([{"service": service, "member": True} for service in module.SERVICES], [])

            def facts(online, nproc_count, memory_mib, swap_mib):
                return {
                    "online_cpu_count": online,
                    "nproc_count": nproc_count,
                    "guest_mem_total_bytes": int(memory_mib * 1024**2),
                    "guest_swap_total_bytes": int(swap_mib * 1024**2),
                }

            membership_reader = lambda project, parent_path: members
            large = module.attest(
                str(parent),
                fact_reader=lambda: facts(8, 8, 16 * 1024, 4 * 1024),
                membership_reader=membership_reader,
            )
            self.assertTrue(large["parent_slice_passed"])
            self.assertFalse(large["dedicated_guest_passed"])
            self.assertFalse(large["passed"])
            self.assertEqual(large["attestation"], "diagnostic")
            joined = " ".join(large["guest_problems"])
            self.assertIn("8 online CPUs", joined)
            self.assertIn("16384.0 MiB", joined)
            self.assertIn("swap is enabled", joined)

            qualifying = module.attest(
                str(parent),
                fact_reader=lambda: facts(2, 2, 2000, 0),
                membership_reader=membership_reader,
            )
            self.assertTrue(qualifying["passed"], qualifying["problems"])
            self.assertEqual(qualifying["attestation"], "qualifying")

            decision = self.decision_module()
            artifact = Path(td) / "decision-artifact"
            artifact.mkdir()
            self.write_decision_artifact(artifact)
            (artifact / "guest-attestation-before.json").write_text(json.dumps(large))
            (artifact / "guest-attestation-after.json").write_text(json.dumps(large))
            result = decision.decide(artifact, 0, "run-1", "acceptance")
            self.assertFalse(result["guest_attestation_ok"])
            self.assertFalse(result["qualification_evidence"])
            self.assertEqual(result["qualified"], "NO-GO")



class Adr0008BackgroundPostingTests(unittest.TestCase):
    def fixture(self, name):
        return json.loads((ROOT / "fixtures" / "real" / name).read_text(encoding="utf-8"))

    def modern_large_sale_summary(self):
        summary = self.fixture("adr0008-k6-summary.json")
        summary["metrics"] = {
            key.replace("line_count:200}", "line_count:200,basket_class:large}"): metric
            for key, metric in summary["metrics"].items()
        }
        return summary

    def evaluator_module(self):
        import sys
        k6_dir = str((ROOT.parent / "k6").resolve())
        if k6_dir not in sys.path:
            sys.path.insert(0, k6_dir)
        spec = importlib.util.spec_from_file_location("evaluate_seasonal_adr0008", ROOT.parent / "k6" / "evaluate_seasonal.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        return module

    def complete_large_latency_events(self):
        import copy
        events = copy.deepcopy(self.fixture("adr0008-events.json")["events"])
        for phase in ("margin", "recovery"):
            for index in range(4):
                client_id = f"K6S-test-{phase}-large-{index}"
                events.append({
                    "event": "voucher_start", "type": "sale", "phase": phase, "segment": phase, "line_count": 200,
                    "client_voucher_id": client_id,
                })
                events.append({
                    "event": "sale_accepted", "type": "sale", "phase": phase, "segment": phase, "line_count": 200,
                    "client_voucher_id": client_id, "acceptance_observed": True, "acceptance_latency_ms": 500.0,
                })
                events.append({
                    "event": "sale_terminal", "type": "sale", "phase": phase, "segment": phase, "line_count": 200,
                    "client_voucher_id": client_id, "terminal_status": "posted", "confirmation_latency_ms": 1000.0,
                })
        return events

    def test_real_shaped_tagged_metric_parsing_and_terminal_counts(self):
        import background_posting
        summary = self.fixture("adr0008-k6-summary.json")
        acceptance = background_posting.large_basket_metric_rows(summary, "acceptance_latency")
        confirmation = background_posting.large_basket_metric_rows(summary, "confirmation_latency")
        self.assertEqual(len(acceptance), 3)
        self.assertEqual(len(confirmation), 3)
        self.assertEqual({row["phase"] for row in acceptance}, {"baseline", "margin", "recovery"})
        self.assertTrue(all(row["line_count"] == 200 for row in acceptance))
        self.assertAlmostEqual(next(row for row in acceptance if row["phase"] == "baseline")["p95"], 920)
        polls, _rows = background_posting.tagged_counter_total(summary, "sale_status_polls", voucher_type="sale", line_count="200")
        self.assertEqual(polls, 8)
        failures = background_posting.terminal_failure_counts(summary)
        self.assertEqual(failures[("failed", "stock_unavailable")], 1)
        self.assertEqual(failures[("needs_review", "needs_review")], 1)

    def test_large_basket_sla_verdict_is_inclusive_and_fails_closed_when_missing(self):
        evaluator = self.evaluator_module()
        events = self.complete_large_latency_events()
        summary = self.fixture("adr0008-k6-summary.json")
        gate = evaluator.large_basket_latency_gate("Large-basket acceptance p95", {"events": events}, summary, "acceptance_latency", 1500.0)
        self.assertEqual(gate.status, "PASS", gate)
        for metric in summary["metrics"].values():
            values = metric.get("values") or {}
            if values.get("p(95)") == 1490:
                values["p(95)"] = 1500
        boundary = evaluator.large_basket_latency_gate("Large-basket acceptance p95", {"events": events}, summary, "acceptance_latency", 1500.0)
        self.assertEqual(boundary.status, "PASS", boundary)
        missing = evaluator.large_basket_latency_gate("Large-basket confirmation p95", {"events": events}, {"metrics": {}}, "confirmation_latency", 10000.0)
        self.assertEqual(missing.status, "FAIL")
        self.assertIn("n=0", missing.observed)

    def test_large_basket_latency_gates_reconcile_event_and_sample_counts(self):
        evaluator = self.evaluator_module()

        def metric_summary(acceptance_count, confirmation_count):
            metrics = {}
            for phase in ("baseline", "margin", "recovery"):
                metrics[f"acceptance_latency{{phase:{phase},voucher_type:sale,line_count:200}}"] = {
                    "type": "trend", "values": {"count": acceptance_count if phase == "baseline" else 1, "p(95)": 500.0}
                }
                metrics[f"confirmation_latency{{phase:{phase},voucher_type:sale,line_count:200}}"] = {
                    "type": "trend", "values": {"count": confirmation_count if phase == "baseline" else 1, "p(95)": 1000.0}
                }
            return {"metrics": metrics}

        def latency_events(observed_acceptances, confirmation_missing_indexes=()):
            events = []
            missing_confirmation = set(confirmation_missing_indexes)
            for index in range(100):
                client_id = f"K6S-coverage-{index}"
                events.append({
                    "event": "voucher_start", "type": "sale", "phase": "baseline", "line_count": 200,
                    "client_voucher_id": client_id,
                })
                observed = index < observed_acceptances
                events.append({
                    "event": "sale_accepted", "type": "sale", "phase": "baseline", "line_count": 200,
                    "client_voucher_id": client_id, "acceptance_observed": observed,
                    "acceptance_latency_ms": 500.0 if observed else None,
                })
                events.append({
                    "event": "sale_terminal", "type": "sale", "phase": "baseline", "line_count": 200,
                    "client_voucher_id": client_id, "terminal_status": "posted",
                    "confirmation_latency_ms": None if index in missing_confirmation else 1000.0,
                })
            return {"events": events}

        acceptance_events = latency_events(observed_acceptances=1)
        acceptance_gate = evaluator.large_basket_latency_gate(
            "Large-basket acceptance p95", acceptance_events, metric_summary(1, 100), "acceptance_latency", 1500.0
        )
        self.assertEqual(acceptance_gate.status, "FAIL", acceptance_gate)
        self.assertIn("acceptance", acceptance_gate.detail)

        confirmation_events = latency_events(observed_acceptances=100, confirmation_missing_indexes={99})
        confirmation_gate = evaluator.large_basket_latency_gate(
            "Large-basket confirmation p95", confirmation_events, metric_summary(100, 99), "confirmation_latency", 10000.0
        )
        self.assertEqual(confirmation_gate.status, "FAIL", confirmation_gate)
        self.assertIn("confirmation", confirmation_gate.detail)

    def test_large_basket_latency_gates_fail_metric_only_phase_groups(self):
        evaluator = self.evaluator_module()
        events = [event for event in self.complete_large_latency_events() if event.get("phase") != "margin"]
        summary = self.fixture("adr0008-k6-summary.json")
        for gate_name, metric_name, threshold in (
            ("Large-basket acceptance p95", "acceptance_latency", 1500.0),
            ("Large-basket confirmation p95", "confirmation_latency", 10000.0),
        ):
            gate = evaluator.large_basket_latency_gate(gate_name, {"events": events}, summary, metric_name, threshold)
            self.assertEqual(gate.status, "FAIL", gate)
            self.assertIn("margin", gate.detail)
            self.assertIn("without events", gate.detail)

    def test_large_basket_latency_checks_every_segment_of_a_core_phase(self):
        evaluator = self.evaluator_module()
        events = self.complete_large_latency_events()
        for event in events:
            if event.get("client_voucher_id") == "K6S-test-margin-large-0":
                event["segment"] = "first"
        summary = self.modern_large_sale_summary()
        for metric_name, threshold in (("acceptance_latency", 1500.0), ("confirmation_latency", 10000.0)):
            remaining_key = f"{metric_name}{{phase:margin,segment:margin,voucher_type:sale,line_count:200,basket_class:large}}"
            first_key = remaining_key.replace("segment:margin", "segment:first")
            summary["metrics"][remaining_key]["values"]["count"] = 3
            first_values = {"count": 1, "p(95)": threshold}
            summary["metrics"][first_key] = {"type": "trend", "values": first_values}
            gate = evaluator.large_basket_latency_gate(
                "Large-basket latency", {"events": events}, summary, metric_name, threshold,
            )
            self.assertEqual(gate.status, "PASS", gate)
            for invalid in (threshold + 1, None, -1, float("nan"), float("inf"), True, "100", 10**400):
                first_values["p(95)"] = invalid
                gate = evaluator.large_basket_latency_gate(
                    "Large-basket latency", {"events": events}, summary, metric_name, threshold,
                )
                self.assertEqual(gate.status, "FAIL", gate)
                self.assertIn("margin/first/sale/200-lines", gate.detail)
            first_values["p(95)"] = threshold
            duplicate_key = first_key.replace("phase:margin,segment:first", "segment:first,phase:margin")
            summary["metrics"][duplicate_key] = summary["metrics"][first_key]
            gate = evaluator.large_basket_latency_gate(
                "Large-basket latency", {"events": events}, summary, metric_name, threshold,
            )
            self.assertEqual(gate.status, "FAIL", gate)
            self.assertIn("duplicate large-sale metric group", gate.detail)

    def test_large_basket_latency_gates_reconcile_overload_groups(self):
        evaluator = self.evaluator_module()
        events = self.complete_large_latency_events()
        client_id = "K6S-test-overload-large-0"
        events.extend([
            {"event": "voucher_start", "type": "sale", "phase": "overload", "segment": "overload_1", "line_count": 200, "client_voucher_id": client_id},
            {"event": "sale_accepted", "type": "sale", "phase": "overload", "segment": "overload_1", "line_count": 200, "client_voucher_id": client_id, "acceptance_observed": True, "acceptance_latency_ms": 500.0},
            {"event": "sale_terminal", "type": "sale", "phase": "overload", "segment": "overload_1", "line_count": 200, "client_voucher_id": client_id, "terminal_status": "posted", "confirmation_latency_ms": 1000.0},
        ])
        summary = self.modern_large_sale_summary()
        for metric_name, p95 in (("acceptance_latency", 500.0), ("confirmation_latency", 1000.0)):
            summary["metrics"][f"{metric_name}{{phase:overload,segment:overload_1,voucher_type:sale,line_count:200,basket_class:large}}"] = {
                "type": "trend", "values": {"count": 1, "p(95)": p95}
            }
        for gate_name, metric_name, threshold in (
            ("Large-basket acceptance p95", "acceptance_latency", 1500.0),
            ("Large-basket confirmation p95", "confirmation_latency", 10000.0),
        ):
            gate = evaluator.large_basket_latency_gate(gate_name, {"events": events}, summary, metric_name, threshold)
            self.assertEqual(gate.status, "PASS", gate)

    def test_large_basket_latency_gates_fail_when_overload_samples_lack_basket_tag(self):
        evaluator = self.evaluator_module()
        events = self.complete_large_latency_events()
        client_id = "K6S-test-overload-large-0"
        events.extend([
            {"event": "voucher_start", "type": "sale", "phase": "overload", "segment": "overload_1", "line_count": 200, "client_voucher_id": client_id},
            {"event": "sale_accepted", "type": "sale", "phase": "overload", "segment": "overload_1", "line_count": 200, "client_voucher_id": client_id, "acceptance_observed": True, "acceptance_latency_ms": 500.0},
            {"event": "sale_terminal", "type": "sale", "phase": "overload", "segment": "overload_1", "line_count": 200, "client_voucher_id": client_id, "terminal_status": "posted", "confirmation_latency_ms": 1000.0},
        ])
        for metric_name, threshold in (("acceptance_latency", 1500.0), ("confirmation_latency", 10000.0)):
            summary = self.modern_large_sale_summary()
            untagged_key = f"{metric_name}{{phase:overload,segment:overload_1,voucher_type:sale,line_count:200}}"
            summary["metrics"][untagged_key] = {"type": "trend", "values": {"count": 1, "p(95)": 500.0}}
            gate = evaluator.large_basket_latency_gate("Large-basket latency", {"events": events}, summary, metric_name, threshold)
            self.assertEqual(gate.status, "FAIL", gate)
            self.assertIn("missing required tags", gate.detail)
            self.assertIn("basket_class", gate.detail)

    def test_large_basket_latency_gates_fail_plan_expected_group_without_events(self):
        evaluator = self.evaluator_module()
        config = {
            "phases": [{
                "name": "baseline", "phase": "baseline", "duration_seconds": 60,
                "arrival_bounds": {"regular_iterations": {"minimum": 1}},
                "template_iterations_per_block": 1,
                "voucher_template": [[0, "sale_large"]],
            }]
        }
        summary = {"metrics": {}}
        for gate_name, metric_name, threshold in (
            ("Large-basket acceptance p95", "acceptance_latency", 1500.0),
            ("Large-basket confirmation p95", "confirmation_latency", 10000.0),
        ):
            gate = evaluator.large_basket_latency_gate(gate_name, {"events": [], "config": config}, summary, metric_name, threshold)
            self.assertEqual(gate.status, "FAIL", gate)
            self.assertIn("plan-expected large-sale group has no events", gate.detail)

    def test_contract_shaped_acceptance_terminal_receipt_correlation(self):
        import background_posting
        events = self.fixture("adr0008-events.json")["events"]
        contract = self.fixture("adr0008-contract-examples.json")
        self.assertEqual(contract["accepted_202"]["status"], "pending")
        self.assertIn("get_sale_status", contract["accepted_202"]["status_url"])
        result = background_posting.correlate_background_sales({"events": events})
        self.assertTrue(result["passed"], result["defects"])
        self.assertEqual(result["counts"]["terminal_posted"], 2)
        self.assertEqual(result["counts"]["terminal_failed"], 1)

        broken = [dict(event) for event in events]
        for event in broken:
            if event.get("event") == "sale_terminal" and event.get("client_voucher_id") == "K6S-test-large-a":
                event["terminal_status"] = "posting"
        invalid = background_posting.correlate_background_sales({"events": broken})
        self.assertFalse(invalid["passed"])
        self.assertIn("invalid_terminal_status", {defect["kind"] for defect in invalid["defects"]})

        verification = {"background_posting": {"rows": [
            {"client_voucher_id": "K6S-test-large-a", "stock_ledger_count": 200, "gl_count": 2},
            {"client_voucher_id": "K6S-test-large-b", "stock_ledger_count": 200, "gl_count": 2},
        ], "defects": []}}
        ledgered = background_posting.correlate_background_sales({"events": events}, verification=verification, require_ledger=True)
        self.assertTrue(ledgered["passed"], ledgered["defects"])
        missing_ledger = background_posting.correlate_background_sales({"events": events}, verification={"background_posting": {"rows": [], "defects": []}}, require_ledger=True)
        self.assertFalse(missing_ledger["passed"])
        self.assertIn("ledger_correlation_missing", {defect["kind"] for defect in missing_ledger["defects"]})

    def test_queue_report_reports_age_backlog_slope_and_post_load_drain(self):
        import background_posting
        events = self.fixture("adr0008-events.json")["events"]
        report = background_posting.queue_report({"events": events})
        self.assertEqual(report["accepted"], 3)
        self.assertEqual(report["terminal"], 3)
        self.assertEqual(report["unresolved"], 0)
        self.assertEqual(report["backlog_peak"], 3)
        self.assertAlmostEqual(report["drain_time_seconds"], 1.0)
        self.assertEqual(report["max_queue_age_seconds"], 3.2)
        self.assertIsInstance(report["backlog_slope_per_minute"], float)

    def test_background_queue_gate_fails_without_queue_age_evidence(self):
        import copy
        import background_posting
        evaluator = self.evaluator_module()
        events = copy.deepcopy(self.fixture("adr0008-events.json")["events"])
        for event in events:
            if event.get("event") in {"sale_status_poll", "sale_terminal"}:
                event.pop("pending_age_seconds", None)
        report = background_posting.queue_report({"events": events})
        self.assertIsNone(report["max_queue_age_seconds"])
        gate = evaluator.background_queue_gate({"events": events})
        self.assertEqual(gate.status, "FAIL", gate)
        self.assertIn("queue-age", gate.detail)

    def test_background_queue_gate_rejects_defaulted_zero_without_provenance(self):
        import copy
        evaluator = self.evaluator_module()
        events = copy.deepcopy(self.fixture("adr0008-events.json")["events"])
        for event in events:
            if event.get("event") in {"sale_status_poll", "sale_terminal"}:
                event["pending_age_seconds"] = 0
                event["pending_age_observed"] = False
        gate = evaluator.background_queue_gate({"events": events})
        self.assertEqual(gate.status, "FAIL", gate)
        self.assertIn("queue-age", gate.detail)

    def test_background_queue_gate_treats_unprovenanced_numeric_age_as_unknown(self):
        import copy
        evaluator = self.evaluator_module()
        events = copy.deepcopy(self.fixture("adr0008-events.json")["events"])
        for event in events:
            if event.get("event") in {"sale_status_poll", "sale_terminal"}:
                event.pop("pending_age_observed", None)
        gate = evaluator.background_queue_gate({"events": events})
        self.assertEqual(gate.status, "FAIL", gate)
        self.assertIn("queue-age", gate.detail)

    def test_independent_verifier_correlates_large_sale_ledger_rows(self):
        import verify_run
        raw_events = self.fixture("adr0008-events.json")["events"]
        events = verify_run.normalize_events(raw_events) if hasattr(verify_run, "normalize_events") else None
        if events is None:
            events = {
                "events": raw_events,
                "config": raw_events[0]["config"],
                "started": {e["client_voucher_id"]: e for e in raw_events if e.get("event") == "voucher_start"},
                "completed": {e["client_voucher_id"]: e for e in raw_events if e.get("event") == "voucher_complete"},
                "rejected": {e["client_voucher_id"]: e for e in raw_events if e.get("event") == "voucher_reject"},
                "unknown": {},
            }
        db_rows = {
            "idempotency": {
                "K6S-test-large-a": [{"doctype": "Sales Invoice", "name": "SINV-0000"}],
                "K6S-test-large-b": [{"doctype": "Sales Invoice", "name": "SINV-0001"}],
            },
            "purchase_receipts": {},
            "purchase_invoices": {},
            "child_counts": {("Sales Invoice", "SINV-0000"): ["SINV-0000", "200"], ("Sales Invoice", "SINV-0001"): ["SINV-0001", "200"]},
            "stock_ledger": {("Sales Invoice", "SINV-0000"): ["SINV-0000", "200", "-200"], ("Sales Invoice", "SINV-0001"): ["SINV-0001", "200", "-200"]},
            "gl_entries": {("Sales Invoice", "SINV-0000"): ["SINV-0000", "2", "0"], ("Sales Invoice", "SINV-0001"): ["SINV-0001", "2", "0"]},
            "purchase_invoice_links": {},
        }
        outcome = verify_run.Reconciler(events, db_rows).reconcile()
        self.assertTrue(outcome["passed"], outcome["defects"])
        rows = outcome["background_posting"]["rows"]
        self.assertEqual(len(rows), 2)
        self.assertTrue(all(row["stock_ledger_count"] == 200 and row["gl_count"] == 2 for row in rows))

    def test_issue28_csv_multiset_and_currency_precision_rules(self):
        import csv_export_compare
        expected = "Item,Qty,Amount\nA,1,10.004\nB,2,20.00\nA,1,10.004\nTotal,3,30.004\n"
        reordered = "Item,Qty,Amount\nB,2,20.00\nA,1,10.004\nA,1,10.004\nTotal,3,30.0049\n"
        result = csv_export_compare.compare_csv_text(expected, reordered, currency_precision=2)
        self.assertTrue(result["passed"], result["mismatches"])
        self.assertIn("order-insensitive multiset", result["comparison_mode"])

        missing_duplicate = "Item,Qty,Amount\nB,2,20.00\nA,1,10.004\nTotal,3,30.00\n"
        duplicate_result = csv_export_compare.compare_csv_text(expected, missing_duplicate, currency_precision=2)
        self.assertFalse(duplicate_result["passed"])
        self.assertIn("detail_rows_missing", {row["kind"] for row in duplicate_result["mismatches"]})

        expected_label = "Item,Qty\nTotal Care,1.001\nTotal,1.001\n"
        changed_label = "Item,Qty\nTotal Care,1.004\nTotal,1.004\n"
        expected_single = "Item,Qty\nTotal Care,1.001\n"
        changed_single = "Item,Qty\nTotal Care,1.004\n"
        single_result = csv_export_compare.compare_csv_text(expected_single, changed_single, currency_precision=2)
        self.assertFalse(single_result["passed"], single_result)
        self.assertEqual(single_result["detail_rows_compared"], 1)
        self.assertEqual(single_result["total_rows_compared"], 0)

        unchanged_label = csv_export_compare.compare_csv_text(expected_label, expected_label, currency_precision=2)
        self.assertTrue(unchanged_label["passed"], unchanged_label["mismatches"])
        self.assertEqual(unchanged_label["detail_rows_compared"], 1)

        label_result = csv_export_compare.compare_csv_text(expected_label, changed_label, currency_precision=2)
        self.assertFalse(label_result["passed"], label_result)
        self.assertEqual(label_result["detail_rows_compared"], 1)
        self.assertIn("detail_rows_missing", {row["kind"] for row in label_result["mismatches"]})

        header_changed = reordered.replace("Amount", "Grand Total", 1)
        header_result = csv_export_compare.compare_csv_text(expected, header_changed, currency_precision=2)
        self.assertFalse(header_result["passed"])
        self.assertIn("header_mismatch", {row["kind"] for row in header_result["mismatches"]})

    def test_issue28_csv_identical_text_scans_once_without_detail_keys(self):
        import csv_export_compare

        expected = 'Item,Amount\r\n"A\r\nquoted",1.004\r\nA,1.004\r\nTotal,2.008\r\n'
        actual = expected.encode("utf-8").decode("utf-8")
        self.assertIsNot(expected, actual)
        with (
            patch.object(csv_export_compare, "scan_csv", wraps=csv_export_compare.scan_csv) as scan,
            patch.object(csv_export_compare.json, "dumps", side_effect=AssertionError("unexpected detail key")),
        ):
            comparison = csv_export_compare.compare_csv_text(expected, actual, currency_precision=3)
        self.assertEqual(scan.call_count, 1)
        self.assertTrue(comparison["passed"])
        self.assertEqual(comparison["detail_rows_compared"], 2)
        self.assertEqual(comparison["total_rows_compared"], 1)

    def test_issue28_csv_identical_text_preserves_empty_and_malformed_diagnostics(self):
        import csv_export_compare

        empty = csv_export_compare.compare_csv_text("", "")
        self.assertFalse(empty["passed"])
        self.assertEqual([row["kind"] for row in empty["mismatches"]], ["expected_empty", "actual_empty"])

        malformed = "Item,Amount\nA\nTotal,0.000\n"
        verdict = csv_export_compare.compare_csv_text(malformed, malformed)
        self.assertFalse(verdict["passed"])
        self.assertEqual(verdict["detail_rows_compared"], 1)
        self.assertEqual(verdict["total_rows_compared"], 1)
        left, right = verdict["mismatches"]
        self.assertEqual(left, {"kind": "column_count_mismatch", "side": "expected",
                                "row_indexes": [1], "expected_columns": 2})
        self.assertEqual(right, {**left, "side": "actual"})
        self.assertIsNot(left["row_indexes"], right["row_indexes"])

    def test_issue28_csv_identical_text_preserves_parser_and_currency_exceptions(self):
        import csv
        from decimal import InvalidOperation, localcontext

        import csv_export_compare

        with localcontext() as context:
            context.traps[InvalidOperation] = True
            with self.assertRaises(InvalidOperation):
                csv_export_compare.compare_csv_text("Item,Amount\nTotal,Inf\n", "Item,Amount\nTotal,Inf\n")

        limit = csv.field_size_limit(8)
        try:
            oversized = "a,b\n000000000,3\n"
            with self.assertRaises(csv.Error):
                csv_export_compare.compare_csv_text(oversized, oversized)
        finally:
            csv.field_size_limit(limit)


class FreshStockCsvTests(unittest.TestCase):
    def test_receipt_records_the_parsed_bytes_even_if_path_is_replaced(self):
        import csv_export_compare
        from hashlib import sha256
        from unittest.mock import patch

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            stock = root / "stock.csv"
            candidate = root / "measured.csv"
            replacement = root / "replacement.csv"
            compared_bytes = b"Item,Amount\r\nItem A,1\r\nTotal,1\r\n"
            stock.write_bytes(compared_bytes)
            candidate.write_bytes(compared_bytes)
            replacement.write_bytes(b"Item,Amount\r\nItem B,2\r\nTotal,2\r\n")
            compare_rows = csv_export_compare.compare_file_rows

            def compare_then_replace(*args):
                result = compare_rows(*args)
                replacement.replace(candidate)
                return result

            with patch.object(csv_export_compare, "compare_file_rows", side_effect=compare_then_replace):
                receipt = csv_export_compare.compare_csv_files(stock, candidate, {})
            self.assertTrue(receipt["passed"])
            self.assertEqual(receipt["actual_csv"]["sha256"], sha256(compared_bytes).hexdigest())
            self.assertNotEqual(receipt["actual_csv"]["sha256"], sha256(candidate.read_bytes()).hexdigest())

    def test_programmatic_comparison_rejects_a_shared_input(self):
        import csv_export_compare

        with tempfile.TemporaryDirectory() as td:
            stock = Path(td) / "stock.csv"
            stock.write_text("Item,Amount\nItem A,1\nTotal,1\n", encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "independent CSV"):
                csv_export_compare.compare_csv_files(stock, stock, {})

    def test_fresh_stock_csv_receipt_accepts_reordering_but_rejects_a_missing_duplicate(self):
        import csv_export_compare
        from hashlib import sha256

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            stock = root / "stock.csv"
            candidate = root / "measured-export.csv"
            filters = root / "stock-filters.json"
            output = root / "csv-export-verification.json"
            filters.write_text(json.dumps({
                "company": "Khit Me Distribution",
                "from_date": "2025-11-30",
                "to_date": "2026-11-29",
                "group_by": "Invoice",
                "actor_user": "exporter@example.invalid",
            }), encoding="utf-8")
            header = b"Item,Amount\r\n"
            detail = b'"Item\r\nname",1.234\r\n'
            other = b"Total Care,2.00\r\n"
            stock.write_bytes(header + detail + other + detail + b"Total,4.468\r\n")
            candidate.write_bytes(header + other + detail + detail + b"Total,4.469\r\n")
            args = [
                "--stock", str(stock), "--candidate", str(candidate),
                "--stock-filters", str(filters), "--output", str(output),
            ]
            self.assertEqual(csv_export_compare.main(args), 1)
            receipt = json.loads(output.read_text(encoding="utf-8"))
            self.assertEqual(receipt["logical_comparison"]["currency_precision"], 3)
            self.assertEqual(receipt["logical_comparison"]["mismatches"][0]["kind"], "total_row_mismatch")
            args.extend(("--currency-precision", "2"))
            self.assertEqual(csv_export_compare.main(args), 0)
            receipt = json.loads(output.read_text(encoding="utf-8"))
            self.assertTrue(receipt["passed"])
            self.assertFalse(receipt["exact_bytes"])
            self.assertEqual(receipt["stock_actor_user"], "exporter@example.invalid")
            self.assertNotIn("actor_user", receipt["filters"])
            self.assertEqual(receipt["expected_csv"]["sha256"], sha256(stock.read_bytes()).hexdigest())
            self.assertEqual(receipt["actual_csv"], {
                "sha256": sha256(candidate.read_bytes()).hexdigest(),
                "bytes": len(candidate.read_bytes()),
                "data_rows": 4,
            })

            candidate.write_bytes(header + other + detail + b"Total,4.469\r\n")
            self.assertEqual(csv_export_compare.main(args), 1)
            receipt = json.loads(output.read_text(encoding="utf-8"))
            self.assertFalse(receipt["passed"])
            self.assertFalse(receipt["row_count_exact"])
            self.assertEqual(receipt["logical_comparison"]["mismatches"], [
                {"kind": "detail_rows_missing", "rows": [["Item\r\nname", "1.234"]], "count": 1},
            ])


if __name__ == "__main__":
    unittest.main()
