"""Offline unit tests for perf_bench_inner sidecar/HTTP modes and dev_loop helpers."""

from __future__ import annotations

from pathlib import Path
import sys
import unittest

TOOLS_DIR = Path(__file__).resolve().parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import dev_loop
import perf_bench_inner


class TestPerfBenchInnerExtensions(unittest.TestCase):
    def test_validate_http_url_blocks_live_stack(self):
        with self.assertRaises(perf_bench_inner.SafetyGuardError):
            perf_bench_inner.validate_http_url("http://127.0.0.1:18085")
        with self.assertRaises(perf_bench_inner.SafetyGuardError):
            perf_bench_inner.validate_http_url("http://khitmee.localhost:8080")
        with self.assertRaises(perf_bench_inner.SafetyGuardError):
            perf_bench_inner.validate_http_url("https://sub.khitmee.localhost")
        self.assertEqual(
            perf_bench_inner.validate_http_url("http://127.0.0.1:18086/"),
            "http://127.0.0.1:18086",
        )

    def test_build_sidecar_command_pins_memory_and_strips_hostname(self):
        cmd = perf_bench_inner.build_sidecar_command(
            backend="khitmee-perf-backend-1",
            image="frappe/erpnext:v16.60.0",
            network="khitmee-perf_default",
            memory="1536m",
            inner_argv=["--seed", "1"],
            name="khitmee-perf-bench-1",
            env=["HOSTNAME=abc", "HOME=/root", "PYTHONPATH=/app"],
            docker_prefix=["docker"],
        )
        self.assertIn("--volumes-from", cmd)
        self.assertIn("khitmee-perf-backend-1", cmd)
        self.assertIn("--memory", cmd)
        self.assertIn("1536m", cmd)
        self.assertIn("--memory-swap", cmd)
        self.assertIn("PYTHONPATH=/app", cmd)
        self.assertNotIn("HOSTNAME=abc", cmd)
        self.assertNotIn("HOME=/root", cmd)
        self.assertEqual(cmd[-3:], ["--inside-backend", "--seed", "1"])

    def test_strip_host_only_args(self):
        argv = [
            "--runner",
            "sidecar",
            "--sidecar-memory=1024m",
            "--output",
            "out.json",
            "--http-url",
            "http://127.0.0.1:18086",
            "--allow-http-writes",
            "--seed",
            "42",
        ]
        self.assertEqual(perf_bench_inner._strip_host_only_args(argv), ["--seed", "42"])

    def test_dev_loop_windows_path_to_wsl(self):
        self.assertEqual(dev_loop.windows_path_to_wsl(r"E:\Khitmee-ERPNext\tools"), "/mnt/e/Khitmee-ERPNext/tools")
        self.assertEqual(dev_loop.windows_path_to_wsl("/tmp/cache"), "/tmp/cache")


if __name__ == "__main__":
    unittest.main()
