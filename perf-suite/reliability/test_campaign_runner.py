import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import campaign_runner


class CampaignRunnerTests(unittest.TestCase):
    def test_campaign_writes_machine_readable_results(self):
        calls = []
        resets = []

        def fake_command_log(path, command, env):
            calls.append((path.name, command[1], env["RELIABILITY_LANE"]))
            return 0

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory) / "run"
            with patch.object(campaign_runner, "command_log", fake_command_log), patch.object(
                campaign_runner.reset_lane, "reset_pair", lambda lane: resets.append(lane) or 0
            ):
                rc = campaign_runner.run_campaign(root, 7, 2, [11], 2, skip=["concurrency", "stateful"])
            self.assertEqual(rc, 0)
            results = json.loads((root / "results.json").read_text())
            self.assertEqual(len(results), len(calls))
            self.assertTrue(all(row["exit"] == 0 for row in results))
            self.assertIn(("paired.log", "paired.py", "2"), calls)
            self.assertIn(2, resets)
            self.assertIn(6, resets)


if __name__ == "__main__":
    unittest.main()
