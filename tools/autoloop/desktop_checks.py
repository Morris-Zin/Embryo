"""Preconditions and resource isolation for Autoloop desktop checks."""

from __future__ import annotations

from contextlib import contextmanager
import os
from pathlib import Path
import re
from typing import Any

from .guard import EXTRA_SKILL_POLICY_GLOBS, GuardError, matches_any_glob
from .leases import LeaseError, acquire_lease, release_lease
from .lessons import globs_overlap

_DESKTOP = "desktop-frontend/**"
_NATIVE_PATHS = (
    "desktop-frontend/crates/**", "desktop-frontend/packaging/**",
    "desktop-frontend/Cargo.toml", "desktop-frontend/Cargo.lock",
    "desktop-frontend/.cargo/**", "desktop-frontend/cargo-msvc.cmd",
)
_GENERATED_UI = "desktop-frontend/crates/khitmee-desktop/ui/generated/"
_CARGO_WRAPPER = r".\cargo-msvc.cmd"
_CARGO_COMMAND = re.compile(
    r'(?:^|[/\\\s&|;("])(?:cargo(?:\.exe)?|cargo-msvc\.cmd)"?\s+'
    r'(?=(?:cargo(?:\.exe)?\s+)?(?:\+[\w.-]+\s+)?(?:b|build|c|check|clippy|doc|fmt|install|r|run|t|test|bench|clean)\b)',
    re.IGNORECASE,
)
_WRAPPED_CARGO = re.compile(
    r'(?:^|(?<=[&|;(]))\s*(?:call\s+)?(?:"\.\\cargo-msvc\.cmd"|\.\\cargo-msvc\.cmd)\s+cargo(?:\.exe)?\s+',
    re.IGNORECASE,
)
_DESKTOP_CD = re.compile(
    r'(?:^|(?<=[&;]))\s*cd\s+(?:/d\s+)?"?(?:\.[/\\])?desktop-frontend"?\s*&&\s*$',
    re.IGNORECASE,
)
_TARGET_OVERRIDE = re.compile(r"\b(?:CARGO_(?:BUILD_)?TARGET_DIR|build\.target-dir)\b|--target-dir\b", re.IGNORECASE)
_RELEASE_PROFILE = re.compile(r"(?:^|\s)(?:--release\b|--profile(?:=|\s+)(?!dev\b|test\b)\S+)", re.IGNORECASE)
_JOBS_OVERRIDE = re.compile(r"\bCARGO_BUILD_JOBS\b|(?:^|\s)(?:-j(?:\s|=|[0-9]|$)|--jobs\b|build\.jobs\b)", re.IGNORECASE)
# Older frozen contracts used plain Cargo. Amendments and new runs use the wrapper.
_LEGACY_REVISION_ONE = {"frappe-list-form-architecture-20261129", "frappe-full-desktop-20261201"}


def desktop_scope(paths: list[str]) -> bool:
    return any(globs_overlap(path, _DESKTOP) for path in paths)


def desktop_check_issues(shard: dict[str, Any], *, run_id: str, revision: int) -> list[str]:
    paths = shard.get("allowed_paths") or []
    if not desktop_scope(paths):
        return []
    checks = shard.get("checks") or []
    issues = []
    if revision != 1 or run_id not in _LEGACY_REVISION_ONE:
        wrapper_in_desktop = False
        for check in checks:
            for match in _WRAPPED_CARGO.finditer(check):
                if _DESKTOP_CD.search(check[:match.start()]):
                    wrapper_in_desktop = True
                else:
                    issues.append("enter desktop-frontend before invoking the Cargo wrapper")
            if _CARGO_COMMAND.search(_WRAPPED_CARGO.sub(" ", check)):
                issues.append(rf"invoke desktop Cargo checks through {_CARGO_WRAPPER} cargo")
        uses_native_paths = any(
            globs_overlap(path, native)
            for path in paths if not path.replace("\\", "/").startswith(_GENERATED_UI)
            for native in _NATIVE_PATHS
        )
        if uses_native_paths and not wrapper_in_desktop:
            issues.append(rf"native desktop shards require a check using cd desktop-frontend && {_CARGO_WRAPPER} cargo")
    for check in checks:
        if _CARGO_COMMAND.search(check) and _TARGET_OVERRIDE.search(check):
            issues.append("desktop Cargo checks must use the worktree-local target directory")
        if _CARGO_COMMAND.search(check) and _RELEASE_PROFILE.search(check) and _JOBS_OVERRIDE.search(check):
            issues.append("desktop release checks use the Autoloop job cap; remove the Cargo jobs override")
    return issues


def require_desktop_check(
    shard_id: str, shard: dict[str, Any], *, run_id: str, revision: int,
) -> None:
    issues = desktop_check_issues(shard, run_id=run_id, revision=revision)
    if issues:
        raise GuardError(f"shard {shard_id!r}: {'; '.join(issues)}")


def require_desktop_fast_check(
    *, skip: bool, integrated: bool, changed_paths: list[str], policy_globs: list[str],
) -> None:
    if not skip:
        return
    if integrated or any(matches_any_glob(path, (*policy_globs, *EXTRA_SKILL_POLICY_GLOBS)) for path in changed_paths):
        raise GuardError("desktop --skip-fast-check is only for local individual checks without policy changes")


def require_perf_lease_purpose(resource: str, purpose: str | None) -> None:
    if resource == "khitmee-perf" and purpose not in ("perf", "timing"):
        raise LeaseError("khitmee-perf lease acquisition requires --purpose perf or --purpose timing")


@contextmanager
def desktop_cargo_environment(worktree: Path, command: str, *, desktop: bool):
    """Keep desktop Cargo artifacts local and serialize release invocations on the host."""
    if not desktop or not _CARGO_COMMAND.search(command):
        yield None
        return

    env = {**os.environ, "CARGO_TARGET_DIR": str(worktree / "desktop-frontend/target")}
    if not _RELEASE_PROFILE.search(command):
        yield env
        return

    env["CARGO_BUILD_JOBS"] = "2"
    owner = f"desktop-check:{os.getpid()}"
    try:
        lease = acquire_lease("cargo-release", owner, holder_pid=os.getpid())
    except LeaseError as error:
        raise GuardError(f"cannot run a desktop release check: {error}") from error
    try:
        yield env
    finally:
        release_lease("cargo-release", owner, token=lease["token"])
