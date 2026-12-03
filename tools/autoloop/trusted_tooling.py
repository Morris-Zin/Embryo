"""Materialize the coordinator's trusted gate sources from immutable Git blobs."""

from __future__ import annotations

import json
import hashlib
from dataclasses import dataclass
from pathlib import Path, PurePosixPath
from typing import Any

from .guard import (
    EXTRA_SKILL_POLICY_GLOBS,
    GuardError,
    assert_safe_local_path,
    check_tree_modes,
    contract_sha256,
    detect_case_collisions,
    git_diff_tree_entries,
    git_is_ancestor,
    git_ls_tree,
    git_read_blob,
    git_read_tree_blobs,
    git_rev_parse,
    matches_any_glob,
)
from .lessons import globs_overlap

CONFIG_PATH = ".autoloop/config.json"
CORE_PATHS = ("tools/autoloop/__init__.py", "tools/autoloop/guard.py", "tools/autoloop/static_rules.py")
RUNTIME_DIR = ".autoloop-runtime"


@dataclass(frozen=True)
class CheckProfile:
    driver: str | None = None
    name: str = "repository check"
    tooling_paths: tuple[str, ...] = ()
    legacy: bool = False


def _relative_tooling_path(value: Any) -> str:
    if not isinstance(value, str) or not value or "\\" in value or ":" in value or "\0" in value:
        raise GuardError("verification tooling paths must be relative repository paths")
    path = PurePosixPath(value)
    if path.is_absolute() or value != path.as_posix() or any(
        part in {".", "..", ".git", RUNTIME_DIR} for part in value.split("/")
    ):
        raise GuardError(f"unsafe verification tooling path: {value!r}")
    return value


def check_profile(config: dict[str, Any], *, legacy_layout: bool) -> CheckProfile:
    if "verification" not in config:
        if legacy_layout:
            # Existing v1 checkpoints predate explicit driver configuration.
            return CheckProfile("tools/fast_check.py", "fast_check.py", ("tools",), legacy=True)
        return CheckProfile()
    data = config["verification"]
    if not isinstance(data, dict) or set(data) - {"driver", "driver_name", "tooling_paths"}:
        raise GuardError("verification must be an object with driver, driver_name, or tooling_paths")
    driver = _relative_tooling_path(data["driver"]) if "driver" in data else None
    if driver and not driver.endswith(".py"):
        raise GuardError("verification.driver must be a Python file")
    paths = data.get("tooling_paths", [])
    if not isinstance(paths, list):
        raise GuardError("verification.tooling_paths must be a list")
    name = data.get("driver_name", PurePosixPath(driver).name if driver else "repository check")
    if not isinstance(name, str) or not name.strip() or any(char in name for char in "\r\n\0/"):
        raise GuardError("verification.driver_name must be a single-line check label")
    return CheckProfile(driver, name, tuple(_relative_tooling_path(path) for path in paths))


def read_check_profile(tooling: Path) -> CheckProfile:
    from .guard import load_config

    return check_profile(load_config(tooling), legacy_layout=all((tooling / path).is_file() for path in CORE_PATHS))


def check_policy_paths(profile: CheckProfile, *, repository_core: bool) -> tuple[str, ...]:
    protected = [CONFIG_PATH, ".autoloop/rules/**"]
    if profile.driver is not None:
        protected.append(profile.driver)
    for path in profile.tooling_paths:
        if path != "tools" or not repository_core:
            protected.extend((path, path + "/**"))
    return tuple(protected)


def materialize_tooling(
    repo: Path, destination: Path, state: dict[str, Any], contract: dict[str, Any],
    *, checking_shard: str | None,
) -> dict[str, Any]:
    if not state.get("base_sha"):
        raise GuardError("check requires a recorded run base SHA for trusted tooling")
    base = git_rev_parse(repo, state["base_sha"])
    if base != state["base_sha"]:
        raise GuardError("trusted tooling requires a full base commit SHA; use refresh-base")
    config_blob = git_read_blob(repo, base, CONFIG_PATH)
    if config_blob is None:
        raise GuardError(f"run base {base} is missing trusted {CONFIG_PATH}")
    config = _decode_config(config_blob)
    legacy_entries = {}
    if "verification" not in config:
        legacy_entries = {entry.path: entry for entry in git_ls_tree(repo, base, (CONFIG_PATH, ".autoloop/rules", "tools"))}
    repository_layout = all(path in legacy_entries for path in CORE_PATHS)
    profile = check_profile(config, legacy_layout=repository_layout)
    driver_paths = (profile.driver,) if profile.driver is not None else ()
    tooling_paths = tuple(dict.fromkeys((CONFIG_PATH, ".autoloop/rules", *profile.tooling_paths, *driver_paths)))
    if legacy_entries:
        entries = {
            path: entry for path, entry in legacy_entries.items()
            if any(path == prefix or path.startswith(prefix + "/") for prefix in tooling_paths)
        }
    else:
        entries = {entry.path: entry for entry in git_ls_tree(repo, base, tooling_paths)}
    uses_repository_core = all(path in entries for path in CORE_PATHS)
    blobs = git_read_tree_blobs(repo, base, tree_entries=list(entries.values()))
    policy = [
        *(config.get("critical_policy_globs") or []), *EXTRA_SKILL_POLICY_GLOBS,
        *check_policy_paths(profile, repository_core=uses_repository_core),
    ]
    approved = contract.get("allow_policy_paths") or []
    policy_shas = {}
    overlays: dict[str, str] = {}
    updated_blobs = []
    for shard_id, shard in sorted(state["shards"].items()):
        if shard_id == checking_shard or shard["status"] != "passed" or not shard.get("has_passed_individually"):
            continue
        sha = shard.get("trusted_policy_pass_sha")
        if not sha:
            continue
        paths = contract["shards"][shard_id]["allowed_paths"]
        if not any(globs_overlap(path, protected) for path in paths for protected in policy):
            continue
        if not git_is_ancestor(repo, base, sha):
            raise GuardError(f"passed policy shard {shard_id!r} does not descend from the run base")
        changed = [
            item for item in git_diff_tree_entries(repo, base, sha)
            if any(item.path == prefix or item.path.startswith(prefix + "/") for prefix in tooling_paths)
            and matches_any_glob(item.path, paths) and matches_any_glob(item.path, policy)
            and (approved is True or matches_any_glob(item.path, approved))
        ]
        if not changed:
            continue
        errors = check_tree_modes(changed)
        if errors:
            raise GuardError("invalid trusted policy overlay: " + ", ".join(errors[:5]))
        tree = {entry.path: entry for entry in git_ls_tree(repo, sha, tooling_paths)}
        for item in changed:
            if item.path in overlays:
                raise GuardError(f"passed policy shards overlap at trusted tooling path {item.path!r}")
            overlays[item.path] = shard_id
            if item.path in tree:
                entry = tree[item.path]
                entries[item.path] = entry
                updated_blobs.append(entry)
            else:
                entries.pop(item.path, None)
                blobs.pop(item.path, None)
        policy_shas[shard_id] = sha
    errors = check_tree_modes(entries.values()) + detect_case_collisions(entries)
    if errors:
        raise GuardError("invalid trusted tooling tree: " + ", ".join(errors[:5]))
    if CONFIG_PATH not in entries:
        raise GuardError("trusted tooling is missing its config")
    if uses_repository_core and not set(CORE_PATHS) <= entries.keys():
        raise GuardError("trusted tooling is missing its guard or static lint")
    if profile.driver in overlays and profile.driver not in entries:
        raise GuardError(f"passed policy shard removed the trusted {profile.name}")
    blobs.update(git_read_tree_blobs(repo, base, tree_entries=updated_blobs))
    final_profile = check_profile(_decode_config(blobs[CONFIG_PATH]), legacy_layout=all(path in entries for path in CORE_PATHS))
    if final_profile.tooling_paths != profile.tooling_paths:
        raise GuardError("changed verification.tooling_paths require a new trusted run base")
    if final_profile != profile and final_profile.driver is not None and final_profile.driver not in entries:
        raise GuardError(f"trusted tooling is missing configured driver {final_profile.driver!r}")
    for relative, content in blobs.items():
        path = assert_safe_local_path(destination, destination / relative)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(content)
    digest_sources = {path: entry.sha for path, entry in entries.items()}
    if not set(CORE_PATHS) <= entries.keys():
        # Installed core code is part of the verifier identity as well. Use
        # the same copied bytes for execution and the checked tooling digest.
        source = Path(__file__).resolve().parent
        for path in sorted(source.rglob("*.py")):
            relative = Path(RUNTIME_DIR) / "autoloop" / path.relative_to(source)
            target = destination / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            content = path.read_bytes()
            target.write_bytes(content)
            digest_sources[relative.as_posix()] = hashlib.sha256(content).hexdigest()
    return {
        "sha256": contract_sha256(digest_sources),
        "base_sha": base, "policy_shas": policy_shas,
    }


def _decode_config(content: bytes) -> dict[str, Any]:
    try:
        value = json.loads(content)
    except (UnicodeError, json.JSONDecodeError) as exc:
        raise GuardError(f"invalid trusted {CONFIG_PATH}: {exc}") from exc
    if not isinstance(value, dict):
        raise GuardError(f"trusted {CONFIG_PATH} must be a JSON object")
    return value
