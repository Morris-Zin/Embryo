"""Declarative configuration for a Git-hosted verification project."""

from __future__ import annotations

import re
import subprocess
import tomllib
from collections.abc import Mapping
from dataclasses import dataclass
from pathlib import Path, PurePosixPath, PureWindowsPath
from types import MappingProxyType

from verify.kernel.model import KernelError, Tier

_PROJECT_FIELDS = {"schema_version", "inventory", "fixtures", "packs"}
_LAW_GROUPS = frozenset({"all_tiers", *(tier.value for tier in Tier)})
_MODULE_NAME = re.compile(r"[A-Za-z_]\w*(?:\.[A-Za-z_]\w*)*\Z", re.ASCII)


@dataclass(frozen=True)
class Pack:
	"""One trusted module and its independently declared minimum evidence."""

	canaries: str
	law_groups: Mapping[str, tuple[str, ...]]
	source: str

	def required_ids(self, tier: Tier) -> tuple[str, ...]:
		return tuple(sorted(set(self.law_groups.get("all_tiers", ())) | set(self.law_groups.get(tier.value, ()))))


@dataclass(frozen=True)
class Project:
	"""Resolved portable project policy and its fixed Git evidence revision."""

	root: Path
	descriptor: Path
	commit: str
	inventory: tuple[str, ...]
	pinned_inputs: tuple[str, ...]
	fixtures: str
	packs: Mapping[str, Pack]

	def pack(self, name: str) -> Pack:
		try:
			return self.packs[name]
		except KeyError as exc:
			raise KernelError(f"pack {name!r} is not declared in {self.descriptor}") from exc


def _relative_path(value, field: str, *, pattern: bool = False) -> str:
	if not isinstance(value, str) or not value or "\\" in value or any(ord(c) < 32 for c in value):
		raise KernelError(f"{field} must be a repository-relative POSIX path")
	path = PurePosixPath(value)
	if not path.parts or path.is_absolute() or PureWindowsPath(value).drive or ".." in path.parts or path.as_posix() != value:
		raise KernelError(f"{field} must be a repository-relative POSIX path")
	if not pattern and "*" in value:
		raise KernelError(f"{field} must be a literal directory path")
	return value


def _strings(value, field: str) -> tuple[str, ...]:
	if not isinstance(value, list) or not value or not all(isinstance(item, str) and item.strip() for item in value):
		raise KernelError(f"{field} must be a non-empty list of strings")
	if len(set(value)) != len(value):
		raise KernelError(f"{field} contains duplicate entries")
	return tuple(value)


def _git(root: Path, *args: str) -> bytes:
	try:
		result = subprocess.run(
			["git", "--no-replace-objects", *args], cwd=root, stdin=subprocess.DEVNULL, capture_output=True, timeout=10, check=False
		)
	except (OSError, subprocess.TimeoutExpired) as exc:
		raise KernelError(f"cannot resolve verification project with Git: {exc}") from exc
	if result.returncode:
		message = result.stderr.decode("utf-8", errors="replace").strip()
		raise KernelError(f"cannot resolve verification project with Git: {message}")
	return result.stdout


def _pack_source(root: Path, name: str) -> str:
	module = root.joinpath(*name.split("."))
	package_init = module / "__init__.py"
	source = package_init if package_init.is_file() else module.with_suffix(".py")
	if not source.is_file() or source.resolve() != source:
		raise KernelError(f"pack {name!r} must name a regular Python module or package in the project")
	return source.relative_to(root).as_posix()


def _parse_pack(root: Path, name: str, data) -> Pack:
	if (
		not _MODULE_NAME.fullmatch(name)
		or name.split(".")[0] == "verify"
		or not isinstance(data, dict)
		or set(data) - (_LAW_GROUPS | {"canaries"})
	):
		raise KernelError(f"invalid portable pack declaration: {name!r}")
	canaries = _relative_path(data.get("canaries"), f"{name}.canaries")
	groups = {group: _strings(data[group], f"{name}.{group}") for group in sorted(_LAW_GROUPS & data.keys())}
	if not groups:
		raise KernelError(f"portable pack {name!r} declares no required laws")
	return Pack(canaries, MappingProxyType(groups), _pack_source(root, name))


def load_project(path: str | Path) -> Project:
	"""Load a tracked project descriptor and freeze the Git revision it specifies."""
	descriptor = Path(path).resolve()
	try:
		root = Path(_git(descriptor.parent, "rev-parse", "--show-toplevel").decode("utf-8").rstrip("\n"))
		descriptor_path = descriptor.relative_to(root).as_posix()
		commit = _git(root, "rev-parse", "--verify", "HEAD^{commit}").decode("ascii").strip()
		content = _git(root, "show", f"{commit}:{descriptor_path}")
		if descriptor.read_bytes() != content:
			raise KernelError(f"working-tree project descriptor differs from {commit}: {descriptor}")
		data = tomllib.loads(content.decode("utf-8"))
	except (OSError, ValueError) as exc:
		raise KernelError(f"cannot load verification project {descriptor}: {exc}") from exc
	if set(data) != _PROJECT_FIELDS or type(data.get("schema_version")) is not int or data["schema_version"] != 1:
		raise KernelError(f"invalid verification project schema in {descriptor}")
	inventory = tuple(_relative_path(glob, "inventory", pattern=True) for glob in _strings(data["inventory"], "inventory"))
	fixtures = _relative_path(data["fixtures"], "fixtures")
	if not isinstance(data["packs"], dict) or not data["packs"]:
		raise KernelError("verification project must declare at least one pack")
	packs = {name: _parse_pack(root, name, spec) for name, spec in sorted(data["packs"].items())}
	sources = set()
	for pack in packs.values():
		source = PurePosixPath(pack.source)
		sources.add(f"{source.parent}/**" if source.name == "__init__.py" else pack.source)
		sources.update(f"{parent}/__init__.py" for parent in source.parents if parent.parts)
	# Policy and committed evidence belong to the manifest independently of authored globs.
	pinned_paths = (descriptor_path, f"{fixtures}/**", *(f"{pack.canaries}/**" for pack in packs.values()))
	return Project(
		root, descriptor, commit, tuple(sorted(set(inventory + pinned_paths) | sources)),
		pinned_paths, fixtures, MappingProxyType(packs),
	)
