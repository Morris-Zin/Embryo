from __future__ import annotations

import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from verify.kernel.manifest import (
	Manifest,
	_glob_match,
	classify_changes,
	manifest_from_git,
	manifest_from_worktree,
	requires_rule_edit,
	verify_manifest,
)
from verify.kernel.model import KernelError


def write_file(root: Path, relative: str, content: bytes) -> Path:
	path = root / relative
	path.parent.mkdir(parents=True, exist_ok=True)
	path.write_bytes(content)
	return path


class GlobTests(unittest.TestCase):
	def test_globstar_crosses_segments_and_star_does_not(self):
		self.assertTrue(_glob_match("a/**/b", "a/b"))
		self.assertTrue(_glob_match("a/**/b", "a/x/y/b"))
		self.assertTrue(_glob_match("a/*/b", "a/x/b"))
		self.assertFalse(_glob_match("a/*/b", "a/x/y/b"))
		self.assertTrue(_glob_match("a/*.py", "a/mod.py"))
		self.assertFalse(_glob_match("a/*.py", "a/pkg/mod.py"))


class WorktreeManifestTests(unittest.TestCase):
	def test_digest_is_stable_and_changes_with_content(self):
		with tempfile.TemporaryDirectory() as directory:
			root = Path(directory)
			path = write_file(root, "tools/verify/kernel/example.py", b"value = 1\n")
			first = manifest_from_worktree(root)
			self.assertEqual(first.digest, manifest_from_worktree(root).digest)
			self.assertEqual(tuple(first.entries), ("tools/verify/kernel/example.py",))

			path.write_bytes(b"value = 2\n")
			changed = manifest_from_worktree(root)
			self.assertNotEqual(first.digest, changed.digest)
			self.assertEqual(
				classify_changes(first, changed)["modified"],
				["tools/verify/kernel/example.py"],
			)

	@unittest.skipUnless(os.name == "posix", "Windows does not preserve chmod execute bits")
	def test_worktree_digest_changes_with_mode(self):
		with tempfile.TemporaryDirectory() as directory:
			root = Path(directory)
			path = write_file(root, "tools/verify/kernel/script.py", b"print('x')\n")
			before = manifest_from_worktree(root)
			os.chmod(path, 0o755)
			after = manifest_from_worktree(root)
			relative = "tools/verify/kernel/script.py"
			self.assertNotEqual(before.entries[relative][0], after.entries[relative][0])
			self.assertNotEqual(before.digest, after.digest)
			self.assertEqual(classify_changes(before, after)["mode_changed"], [relative])

	def test_digest_is_independent_of_entries_insertion_order(self):
		first = Manifest({"b": ("100644", "2"), "a": ("100644", "1")})
		second = Manifest({"a": ("100644", "1"), "b": ("100644", "2")})
		self.assertEqual(first.digest, second.digest)

	def test_digest_includes_mode(self):
		non_executable = Manifest({"tools/verify/kernel/a.py": ("100644", "0" * 64)})
		executable = Manifest({"tools/verify/kernel/a.py": ("100755", "0" * 64)})
		self.assertNotEqual(non_executable.digest, executable.digest)


class GitManifestTests(unittest.TestCase):
	def test_git_manifest_matches_worktree_and_ignores_pycache(self):
		with tempfile.TemporaryDirectory() as directory:
			repo = Path(directory)
			write_file(repo, "tools/verify/kernel/example.py", b"value = 1\n")
			write_file(repo, "tools/verify/kernel/__pycache__/ignored.pyc", b"bytecode")

			def git(*args: str) -> None:
				subprocess.run(
					["git", *args],
					cwd=repo,
					stdin=subprocess.DEVNULL,
					capture_output=True,
					check=True,
				)

			git("init", "-q")
			git("config", "core.autocrlf", "false")
			git("add", "-f", "tools/verify/kernel/example.py", "tools/verify/kernel/__pycache__/ignored.pyc")
			git(
				"-c",
				"user.name=Verify Test",
				"-c",
				"user.email=verify@example.com",
				"commit",
				"-q",
				"-m",
				"initial",
			)

			from_git = manifest_from_git(repo, "HEAD")
			from_worktree = manifest_from_worktree(repo)
			self.assertEqual(from_git.entries, from_worktree.entries)
			self.assertEqual(from_git.digest, from_worktree.digest)
			self.assertNotIn("tools/verify/kernel/__pycache__/ignored.pyc", from_git.entries)


class ManifestVerificationTests(unittest.TestCase):
	def test_verify_manifest_accepts_match_and_rejects_mismatch(self):
		manifest = Manifest({"tools/verify/kernel/a.py": ("100644", "0" * 64)})
		verify_manifest(manifest.digest, manifest)
		with self.assertRaises(KernelError):
			verify_manifest("1" * 64, manifest)

	def test_classify_changes_and_rename_is_removed_plus_added(self):
		base = Manifest(
			{
				"same.py": ("100644", "same"),
				"modified.py": ("100644", "old"),
				"removed.py": ("100644", "gone"),
				"old_name.py": ("100644", "renamed"),
				"mode.py": ("100644", "mode"),
			}
		)
		head = Manifest(
			{
				"same.py": ("100644", "same"),
				"modified.py": ("100644", "new"),
				"new_name.py": ("100644", "renamed"),
				"mode.py": ("100755", "mode"),
			}
		)
		self.assertEqual(
			classify_changes(base, head),
			{
				"added": ["new_name.py"],
				"modified": ["modified.py"],
				"removed": ["old_name.py", "removed.py"],
				"mode_changed": ["mode.py"],
			},
		)


class RequiresRuleEditTests(unittest.TestCase):
	def test_additive_additions_need_no_label(self):
		changes = {
			"added": [
				"tools/verify/packs/toy/laws/new_law.py",
				"tools/verify/packs/toy/laws/nested/another_law.py",
				"tools/verify/fixtures/case.json",
				"tools/verify/canaries/case.py",
			],
			"modified": [],
			"removed": [],
			"mode_changed": [],
		}
		self.assertEqual(requires_rule_edit(changes), ())

	def test_non_additive_additions_and_any_other_change_need_label(self):
		changes = {
			"added": [
				"tools/verify/fixtures/case.json",
				"tools/verify/kernel/conftest.py",
				"tools/verify/kernel/helper.py",
			],
			"modified": ["tools/verify/fixtures/existing.json"],
			"removed": ["tools/verify/canaries/old.py"],
			"mode_changed": ["tools/verify/packs/toy/laws/existing.py"],
		}
		self.assertEqual(
			requires_rule_edit(changes),
			(
				"tools/verify/canaries/old.py",
				"tools/verify/fixtures/existing.json",
				"tools/verify/kernel/conftest.py",
				"tools/verify/kernel/helper.py",
				"tools/verify/packs/toy/laws/existing.py",
			),
		)


if __name__ == "__main__":
	unittest.main()
