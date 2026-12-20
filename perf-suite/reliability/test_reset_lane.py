import json
import unittest
from unittest.mock import patch

import reset_lane


class ResetLaneTests(unittest.TestCase):
    def test_reset_removes_only_lane_scoped_volumes_before_recreating_pair(self):
        removed = []
        downs = []
        started = []
        waited = []
        volumes = {
            "reliability-edge-2-perf-db-data",
            "reliability-edge-2-perf-sites",
            "reliability-edge-2-queue",
            "reliability-edge-2_perf-db-sock",
            "reliability-edge-2_perf-edge-sock",
            "reliability-stock-2-perf-db-data",
            "reliability-stock-2-perf-sites",
            "reliability-stock-2-queue",
            "reliability-stock-1-perf-db-data",
        }

        def fake_docker(*args):
            if args[:2] == ("volume", "ls"):
                return "\n".join(sorted(volumes))
            if args[:2] == ("volume", "rm"):
                removed.append(args[2])
                volumes.remove(args[2])
                return ""
            if args[:2] == ("ps", "-aq"):
                return ""
            raise AssertionError(args)

        def fake_run(command, check, stdout=None, input=None, text=None):
            downs.append((command, json.loads(input)))

        with patch.object(reset_lane, "docker", side_effect=fake_docker), patch.object(
            reset_lane.subprocess, "run", side_effect=fake_run
        ), patch.object(reset_lane.lanes, "start", side_effect=started.append), patch.object(
            reset_lane, "wait_pair_ready", side_effect=waited.append
        ):
            reset_lane.reset_pair(2)

        self.assertEqual(len(downs), 2)
        for command, overlay in downs:
            self.assertIn("-v", command)
            self.assertEqual(overlay["volumes"]["perf-db-data"]["external"], True)
            self.assertEqual(overlay["volumes"]["perf-sites"]["external"], True)
            self.assertNotEqual(overlay["volumes"]["perf-redis-queue-data"]["name"], "perf-redis-queue-data")
        self.assertNotIn("reliability-stock-1-perf-db-data", removed)
        self.assertIn("reliability-edge-2-perf-db-data", removed)
        self.assertIn("reliability-stock-2-perf-sites", removed)
        self.assertEqual(set(started), {(2, "edge"), (2, "stock")})
        self.assertEqual(waited, [2])

    def test_rejects_non_lane_project_reset(self):
        with self.assertRaises(ValueError):
            reset_lane.down("khitmee-erpnext", "4gb")


if __name__ == "__main__":
    unittest.main()
