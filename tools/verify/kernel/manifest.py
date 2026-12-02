"""Judge inventory manifests and change classification (ADR 0011 sections 10 and 13)."""

from __future__ import annotations

import hashlib
import json
import os
import re
import stat
import subprocess
from collections.abc import Iterable, Mapping
from dataclasses import dataclass
from functools import cache
from pathlib import Path

from verify.kernel.model import KernelError

DEFAULT_INVENTORY = ("tools/verify/**",)
ADDITIVE_GLOBS = (
	"tools/verify/packs/*/laws/**",
	"tools/verify/packs/*/canaries/**",
	"tools/verify/fixtures/**",
	"tools/verify/canaries/**",
)


@dataclass(frozen=True)
class Manifest:
	"""A deterministic inventory of judge-side files: path -> (mode, sha256)."""

	entries: Mapping[str, tuple[str, str]]

	@property
	def digest(self) -> str:
		canonical = {
			path: [mode, file_sha256]
			for path, (mode, file_sha256) in sorted(self.entries.items())
		}
		encoded = json.dumps(canonical, sort_keys=True, separators=(",", ":")).encode("utf-8")
		return hashlib.sha256(encoded).hexdigest()


def _posix_parts(value: str) -> tuple[str, ...]:
	while value.startswith("./"):
		value = value[2:]
	return tuple(part for part in value.split("/") if part not in ("", "."))


@cache
def _segment_pattern(pattern: str) -> re.Pattern[str]:
	regex = "".join(".*" if char == "*" else re.escape(char) for char in pattern)
	return re.compile(rf"\A{regex}\Z")


def _glob_match(pattern: str, path: str) -> bool:
	"""Match posix paths: `*` within one segment and `**` across segments."""
	pattern_parts = _posix_parts(pattern)
	path_parts = _posix_parts(path)

	@cache
	def match(pattern_index: int, path_index: int) -> bool:
		if pattern_index == len(pattern_parts):
			return path_index == len(path_parts)
		part = pattern_parts[pattern_index]
		if part == "**":
			return match(pattern_index + 1, path_index) or (
				path_index < len(path_parts) and match(pattern_index, path_index + 1)
			)
		return (
			path_index < len(path_parts)
			and _segment_pattern(part).match(path_parts[path_index]) is not None
			and match(pattern_index + 1, path_index + 1)
		)

	return match(0, 0)


def _as_tuple(globs: Iterable[str] | str) -> tuple[str, ...]:
	if isinstance(globs, str):
		return (globs,)
	return tuple(globs)


def _is_ignored(path: str) -> bool:
	return "__pycache__" in _posix_parts(path)


def _fixed_prefix(pattern: str) -> tuple[str, ...]:
	prefix = []
	for part in _posix_parts(pattern):
		if "*" in part:
			break
		prefix.append(part)
	return tuple(prefix)


def _raise_walk_error(error: OSError) -> None:
	raise KernelError(f"cannot scan judge inventory: {error}") from error


def _iter_pattern_files(root: Path, pattern: str) -> Iterable[Path]:
	prefix = _fixed_prefix(pattern)
	start = root.joinpath(*prefix) if prefix else root
	if start.is_file() or start.is_symlink():
		relative = start.relative_to(root).as_posix()
		if not _is_ignored(relative) and _glob_match(pattern, relative):
			yield start
		return
	if not start.is_dir():
		return
	for directory, dirnames, filenames in os.walk(start, onerror=_raise_walk_error, followlinks=False):
		directory_path = Path(directory)
		symlinked_dirs = []
		for name in list(dirnames):
			if name == "__pycache__":
				dirnames.remove(name)
				continue
			candidate = directory_path / name
			if candidate.is_symlink():
				dirnames.remove(name)
				symlinked_dirs.append(candidate)
		for candidate in sorted(symlinked_dirs + [directory_path / name for name in filenames]):
			relative = candidate.relative_to(root).as_posix()
			if not _is_ignored(relative) and _glob_match(pattern, relative):
				yield candidate


def _sha256_file(path: Path) -> str:
	digest = hashlib.sha256()
	with path.open("rb") as file:
		for chunk in iter(lambda: file.read(1024 * 1024), b""):
			digest.update(chunk)
	return digest.hexdigest()


def _worktree_entry(path: Path) -> tuple[str, str]:
	try:
		file_stat = os.lstat(path)
		if stat.S_ISLNK(file_stat.st_mode):
			return "120000", hashlib.sha256(os.fsencode(os.readlink(path))).hexdigest()
		if not stat.S_ISREG(file_stat.st_mode):
			raise KernelError(f"judge inventory path is not a regular file: {path}")
		mode = "100755" if file_stat.st_mode & stat.S_IXUSR else "100644"
		return mode, _sha256_file(path)
	except OSError as exc:
		raise KernelError(f"cannot read judge inventory path {path}: {exc}") from exc


def manifest_from_worktree(root: str | Path, globs: Iterable[str] | str = DEFAULT_INVENTORY) -> Manifest:
	"""Hash every file below `root` matched by the inventory globs."""
	root_path = Path(root)
	if not root_path.is_dir():
		raise KernelError(f"manifest root is not a directory: {root_path}")
	candidates: dict[str, Path] = {}
	for pattern in _as_tuple(globs):
		for path in _iter_pattern_files(root_path, pattern):
			relative = path.relative_to(root_path).as_posix()
			candidates.setdefault(relative, path)
	entries = {
		relative: _worktree_entry(candidates[relative])
		for relative in sorted(candidates)
	}
	return Manifest(entries)


def _git_bytes(repo: str | Path, args: list[str]) -> bytes:
	try:
		result = subprocess.run(
			["git", "--no-replace-objects", *args],
			cwd=repo,
			stdin=subprocess.DEVNULL,
			capture_output=True,
			check=False,
		)
	except OSError as exc:
		raise KernelError(f"cannot run git for judge manifest: {exc}") from exc
	if result.returncode != 0:
		detail = result.stderr.decode("utf-8", errors="replace").strip()
		raise KernelError(f"git {' '.join(args)} failed for judge manifest: {detail}")
	return result.stdout


def manifest_from_git(repo: str | Path, rev: str, globs: Iterable[str] | str = DEFAULT_INVENTORY) -> Manifest:
	"""Hash inventory blobs at a git revision using `git ls-tree` and `git cat-file`."""
	patterns = _as_tuple(globs)
	raw = _git_bytes(repo, ["ls-tree", "-r", "-z", rev, "--"])
	entries: dict[str, tuple[str, str]] = {}
	for record in raw.split(b"\0"):
		if not record:
			continue
		try:
			metadata, raw_path = record.split(b"\t", 1)
			raw_mode, object_type, object_id = metadata.split(b" ", 2)
		except ValueError as exc:
			raise KernelError("malformed git ls-tree output for judge manifest") from exc
		path = raw_path.decode("utf-8", errors="surrogateescape")
		if _is_ignored(path) or not any(_glob_match(pattern, path) for pattern in patterns):
			continue
		if object_type != b"blob":
			raise KernelError(f"judge inventory git path is not a blob: {path}")
		blob = _git_bytes(repo, ["cat-file", "blob", object_id.decode("ascii")])
		entries[path] = (raw_mode.decode("ascii"), hashlib.sha256(blob).hexdigest())
	return Manifest(dict(sorted(entries.items())))


def verify_manifest(expected_digest: str, manifest: Manifest) -> None:
	"""Fail closed when a materialized judge inventory does not match its pinned digest."""
	if expected_digest != manifest.digest:
		raise KernelError(
			f"judge manifest digest mismatch: expected {expected_digest}, got {manifest.digest}"
		)


def _entries_of(manifest: Manifest | Mapping[str, tuple[str, str]]) -> Mapping[str, tuple[str, str]]:
	return manifest.entries if isinstance(manifest, Manifest) else manifest


def classify_changes(
	base: Manifest | Mapping[str, tuple[str, str]],
	head: Manifest | Mapping[str, tuple[str, str]],
) -> dict[str, list[str]]:
	"""Classify inventory differences. Renames are inherently removed plus added."""
	base_entries = _entries_of(base)
	head_entries = _entries_of(head)
	base_paths = set(base_entries)
	head_paths = set(head_entries)
	common = base_paths & head_paths
	return {
		"added": sorted(head_paths - base_paths),
		"modified": sorted(
			path for path in common if base_entries[path][1] != head_entries[path][1]
		),
		"removed": sorted(base_paths - head_paths),
		"mode_changed": sorted(
			path for path in common if base_entries[path][0] != head_entries[path][0]
		),
	}


def requires_rule_edit(
	changes: Mapping[str, Iterable[str]],
	additive_globs: Iterable[str] | str = ADDITIVE_GLOBS,
) -> tuple[str, ...]:
	"""Return sorted paths whose change requires the explicit `allow-rule-edit` label."""
	additive_patterns = _as_tuple(additive_globs)
	requiring = set()
	for key in ("modified", "removed", "mode_changed"):
		requiring.update(changes.get(key, ()))
	for path in changes.get("added", ()):
		if not any(_glob_match(pattern, path) for pattern in additive_patterns):
			requiring.add(path)
	return tuple(sorted(requiring))
