import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import implementation_comments
from implementation_comments import scan_changes, violations


class CommentPolicyTests(unittest.TestCase):
	def test_python_checks_only_added_prose(self):
		src = '''# existing explanation
def _allowed(actor):
    """always safe"""
    x = "# not a comment"
    return bool(actor)  # user is verified
v = 1  # noqa: E741
'''
		self.assertEqual(list(violations(Path("api.py"), src, range(2, 7))), [5, 3])

	def test_rust_notes_not_strings_and_safety_exception(self):
		src = '''pub fn sample() {
let sql = r###"
// inside raw string
"###;
let url = "https://example.test";
/* state always clean
nested /* invariant */ here */
// SAFETY: the allocation lives through the copy.
/// Returns the item name.
/// 15x faster
}
'''
		self.assertEqual(list(violations(Path("lib.rs"), src, range(1, 12))), [6, 7, 10])

	def test_performance_claim_in_public_docstring(self):
		src = 'def find():\n    """Always 3x faster than stock."""\n'
		self.assertEqual(list(violations(Path("api.py"), src, {2})), [2])

	def test_worktree_and_untracked_prose_fail_without_grandfathered_lines(self):
		with tempfile.TemporaryDirectory() as tmp:
			root = Path(tmp)
			def git(*args):
				subprocess.run(["git", "-c", "user.name=Test", "-c", "user.email=test@example.invalid",
					"-c", "commit.gpgSign=false", *args], cwd=root, check=True, capture_output=True)
			git("init", "-q")
			app = root / "apps/khitmee_ops/khitmee_ops"
			app.mkdir(parents=True)
			existing = app / "api.py"
			existing.write_text("# old claim\nx = 1\n", encoding="utf-8")
			git("add", ".")
			git("commit", "-qm", "base")
			existing.write_text("# old claim\nx = 2  # new claim\n", encoding="utf-8")
			(app / "new.py").write_text("# noqa: E402\n# skips parity\n", encoding="utf-8")
			result = sorted((Path(name).name, n) for name, n in scan_changes(root, "HEAD"))
			self.assertEqual(result, [("api.py", 2), ("new.py", 2)])

	def test_adoption_intersection_grandfathers_prepolicy_lines_on_divergent_main(self):
		with tempfile.TemporaryDirectory() as tmp:
			root = Path(tmp)
			def git(*args):
				subprocess.run(["git", "-c", "user.name=Test", "-c", "user.email=test@example.invalid",
					"-c", "commit.gpgSign=false", *args], cwd=root, check=True, capture_output=True)
			def head():
				return subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=root).decode().strip()
			git("init", "-q", "-b", "main")
			app = root / "apps/khitmee_ops/khitmee_ops"
			app.mkdir(parents=True)
			(app / "seed.py").write_text("x = 1\n", encoding="utf-8")
			git("add", ".")
			git("commit", "-qm", "base")
			git("checkout", "-qb", "topic")
			(app / "topic_file.py").write_text("# pre-policy topic note\ny = 1\n", encoding="utf-8")
			git("add", ".")
			git("commit", "-qm", "topic")
			commit_a = head()
			git("checkout", "-q", "main")
			(app / "main_file.py").write_text("# pre-policy main note\nz = 1\n", encoding="utf-8")
			git("add", ".")
			git("commit", "-qm", "main")
			commit_b = head()
			git("checkout", "-q", "topic")
			git("merge", "-q", "--no-edit", "main")
			(app / "topic_file.py").write_text("# pre-policy topic note\ny = 1  # fresh claim\n", encoding="utf-8")
			with patch.object(implementation_comments, "ADOPTION_PARENT", commit_a):
				result = sorted((Path(name).name, n) for name, n in scan_changes(root, commit_b))
			self.assertEqual(result, [("topic_file.py", 2)])
