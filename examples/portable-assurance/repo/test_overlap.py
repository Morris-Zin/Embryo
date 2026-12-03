"""Ordinary smoke tests for the shell entrypoint."""

import subprocess
import unittest


class OverlapTests(unittest.TestCase):
    def test_separation_and_overlap(self):
        for args, expected in (([0, 1, 2, 3], "separate"), ([-2, 1, 0, 2], "overlap")):
            result = subprocess.run(
                ["sh", "src/overlap.sh", *map(str, args)], check=True, capture_output=True, text=True,
            )
            self.assertEqual(result.stdout.strip(), expected)
