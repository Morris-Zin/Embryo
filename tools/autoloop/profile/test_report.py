from __future__ import annotations

import unittest

from autoloop.profile.model import ToolActivity
from autoloop.profile.report import build_sinks


def _read(activity_id: str, digest: str, output_bytes: int) -> ToolActivity:
    return ToolActivity(
        provider="codex",
        source="fixture",
        activity_id=activity_id,
        native_session_id="session-1",
        tool_name="read",
        output_bytes=output_bytes,
        read_path_hashes=(digest,),
    )


class RepeatedReadSinkTests(unittest.TestCase):
    def test_output_bytes_are_attributed_to_each_repeated_read_group(self) -> None:
        activities = [
            _read("a1", "file-a", 10),
            _read("a2", "file-a", 10),
            _read("b1", "file-b", 30),
            _read("b2", "file-b", 30),
        ]
        repeats = {
            row["key"].split(":")[1]: row
            for row in build_sinks([], activities)
            if row["scope"] == "read_count"
        }
        self.assertEqual(20, repeats["file-a"]["tool_output_bytes"])
        self.assertEqual(60, repeats["file-b"]["tool_output_bytes"])


if __name__ == "__main__":
    unittest.main()
