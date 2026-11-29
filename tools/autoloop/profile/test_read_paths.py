from __future__ import annotations

import unittest

from autoloop.profile.common import tool_read_hashes
from autoloop.profile.model import ToolActivity
from autoloop.profile.report import build_sinks
from autoloop.profile.util import extract_read_paths


class ExtractReadPathsTest(unittest.TestCase):
    def test_option_values_and_operands(self) -> None:
        cases = {
            "head -n 50 src/a.py": ("src/a.py",),
            "head -n50 src/a.py": ("src/a.py",),
            "tail --lines=20 a.log": ("a.log",),
            "tail -n 5 -f x.log": ("x.log",),
            "tail -c 10 b.py": ("b.py",),
            "cat a.py b.py | grep x": ("a.py", "b.py"),
            "cat a.py > out.txt": ("a.py",),
            "cat a.py 2> err.txt": ("a.py",),
            "cat a.py 2>&1": ("a.py",),
            "cat < in.txt": ("in.txt",),
            "cat -": (),
            "sed -n 1,20p src/a.py": ("src/a.py",),
            "sed -n '1,20p' a.py b.py": ("a.py", "b.py"),
            "sed -e s/x/y/ a.py": ("a.py",),
            "sed -i.bak -e s/x/y/ a.py": ("a.py",),
            "Get-Content -TotalCount 50 a.py": ("a.py",),
            "Get-Content -Path b.py -Tail 3": ("b.py",),
            "gc a.py": ("a.py",),
            "cd x && head -n 3 a.py && tail -c 10 b.py": ("a.py", "b.py"),
        }
        for command, expected in cases.items():
            with self.subTest(command=command):
                self.assertEqual(extract_read_paths(command), expected)

    def test_head_n_on_two_files_is_not_a_repeated_read(self) -> None:
        activities = [
            ToolActivity(
                provider="codex",
                source="codex_rollout",
                activity_id=f"codex-tool:s:{name}",
                native_call_id=name,
                observed_at=f"2026-11-28T01:00:0{index}Z",
                native_session_id="s",
                tool_name="exec",
                output_bytes=10,
                read_path_hashes=tool_read_hashes({"command": f"head -n 50 src/{name}.py"}, "exec"),
            )
            for index, name in enumerate(("a", "b"))
        ]
        self.assertNotEqual(activities[0].read_path_hashes, activities[1].read_path_hashes)
        repeated = [row for row in build_sinks([], activities) if row["kind"] == "repeated_file_read"]
        self.assertEqual(repeated, [])


if __name__ == "__main__":
    unittest.main()
