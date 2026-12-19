import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import concurrency_matrix
from bench import Log


class ConcurrencyMatrixTests(unittest.TestCase):
    def test_collects_invariant_latency_and_resource_results(self):
        with tempfile.TemporaryDirectory() as temporary:
            output = Path(temporary)
            (output / "audit.json").write_text(json.dumps({
                "planned": 7,
                "acknowledged": 7,
                "missing": [],
                "distinct": 7,
                "errors": [],
            }))
            (output / "wave-0.json").write_text(json.dumps({
                "elapsed": 2.5,
                "completed": 7,
                "ms": {"n": 7, "p50": 10, "p95": 20, "p99": 25},
                "scheduled_ms": {"n": 7, "p50": 1, "p95": 2, "p99": 3},
                "searches": {"n": 7, "p50": 4, "p95": 5, "p99": 6},
                "failures": [],
                "resources": [
                    {"memory": 100, "usage_usec": 10},
                    {"memory": 180, "usage_usec": 70},
                ],
            }))
            row = concurrency_matrix.collect(output)
            self.assertEqual(row["planned"], 7)
            self.assertEqual(row["latency_ms"]["p95"], 20)
            self.assertEqual(row["resources"]["memory_bytes_max"], 180)
            self.assertEqual(row["resources"]["cpu_usage_usec_delta_max"], 60)

    def test_matrix_fails_when_any_level_is_not_exactly_once(self):
        with tempfile.TemporaryDirectory() as temporary:
            log = Log(Path(temporary) / "matrix")
            rows = []
            def fake(output, seed, count, users, rate, single, reports):
                output.mkdir(parents=True)
                row = {
                    "users": users,
                    "exit": 0,
                    "planned": count,
                    "acknowledged": count,
                    "distinct": count - int(users == 5),
                    "missing": 0,
                    "invariant_errors": 0,
                    "duplicate_acknowledgments": int(users == 5),
                }
                rows.append(row)
                return row
            with patch.object(concurrency_matrix, "LANE", 2), patch.object(
                concurrency_matrix, "run_level", side_effect=fake
            ):
                status = concurrency_matrix.run(log, 1, 3, [1, 5], 0, True, False, reset=False)
            self.assertEqual(status, 1)
            summary = json.loads((log.root / "summary.json").read_text())
            self.assertEqual(summary["failures"], [5])
            self.assertEqual([row["users"] for row in rows], [1, 5])


if __name__ == "__main__":
    unittest.main()
