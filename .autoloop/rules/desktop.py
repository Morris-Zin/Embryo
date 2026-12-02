"""Static regressions from the desktop parity run."""

from __future__ import annotations

import json
import re
from pathlib import PurePosixPath

from autoloop.desktop_checks import desktop_check_issues

_DESKTOP_SRC = "desktop-frontend/crates/khitmee-desktop/src/"
_DESKTOP_MAIN = _DESKTOP_SRC + "main.rs"
_REPEATED_TIMER = re.compile(r"\bTimerMode\s*::\s*Repeated\b|\bTimerMode\s*::\s*\{[^}]*\bRepeated\b")
_RUST_COMMENT = re.compile(r"//[^\n]*|/\*.*?\*/", re.DOTALL)
_RELATIVE_ENV = re.compile(r"(?<![\w:/\\$%.-])(?:[\w.-]+[/\\])+khitmee\.env\b", re.IGNORECASE)
_SCRIPT_SUFFIXES = {".bat", ".cmd", ".js", ".json", ".mjs", ".ps1", ".py", ".sh", ".yaml", ".yml"}
_DOCKER_UPDATE = re.compile(r"\bdocker(?:\.exe)?\s+(?:container\s+)?update\b", re.IGNORECASE)
_MEMORY_FLAG = re.compile(r"(?<!\S)(?:--memory(?:-swap|-reservation)?|-m)(?=\s|=)", re.IGNORECASE)
_PERF_CONTAINER = re.compile(r"\bkhitmee-perf(?:-[\w.-]+)?\b", re.IGNORECASE)


def _violation(rule: str, path: str, message: str, line: int = 1) -> dict:
    return {"rule_id": rule, "path": path, "line": line, "message": message}


def _rust_source(raw: bytes) -> str:
    return _RUST_COMMENT.sub(lambda match: "\n" * match[0].count("\n") + " ", raw.decode("utf-8"))


def no_polling_timer(files: dict[str, bytes]) -> list[dict]:
    results = []
    for path, raw in files.items():
        if path.startswith(_DESKTOP_SRC) and path.endswith(".rs"):
            source = _rust_source(raw)
            for match in _REPEATED_TIMER.finditer(source):
                results.append(_violation(
                    "desktop-no-polling-timer", path,
                    "Use the UI-thread completion callback to deliver background results.",
                    source.count("\n", 0, match.start()) + 1,
                ))
    return results


def absolute_env_docs(files: dict[str, bytes]) -> list[dict]:
    results = []
    for path, raw in files.items():
        agent_doc = not path.startswith(".autoloop/rules/fixtures/") and path.endswith(".md") and (
            PurePosixPath(path).name == "AGENTS.md"
            or path.startswith((".agents/", ".claude/", ".devin/", "docs/agents/"))
        )
        if agent_doc:
            for line_no, line in enumerate(raw.decode("utf-8").splitlines(), 1):
                if _RELATIVE_ENV.search(line):
                    results.append(_violation(
                        "desktop-absolute-env-docs", path,
                        "Give live desktop workers an absolute khitmee.env path.", line_no,
                    ))
    return results


def preserve_perf_limits(files: dict[str, bytes]) -> list[dict]:
    results = []
    for path, raw in files.items():
        if path.startswith(".autoloop/") or PurePosixPath(path).suffix not in _SCRIPT_SUFFIXES:
            continue
        source = re.sub(r"[\\\x60^]\r?\n", " ", raw.decode("utf-8", errors="replace"))
        for line_no, line in enumerate(source.splitlines(), 1):
            for command in _DOCKER_UPDATE.split(line)[1:]:
                command = re.split(r"&&|\|\||;|(?<!\|)\|(?!\|)", command, maxsplit=1)[0]
                if _MEMORY_FLAG.search(command) and _PERF_CONTAINER.search(command):
                    results.append(_violation(
                        "desktop-preserve-perf-limits", path,
                        "Use a separate oracle stack for custom memory limits.", line_no,
                    ))
    return results


def isolate_automation_startup(files: dict[str, bytes]) -> list[dict]:
    raw = files.get(_DESKTOP_MAIN)
    if raw is None:
        return []
    source = _rust_source(raw)
    # Pin the entry-point wiring. Ordinary launches still use the single-instance
    # guard and the default state directory, while MCP launches bypass both.
    required = (
        r'let\s+automation_instance\s*=\s*env::var_os\(\s*"SLINT_MCP_PORT"\s*\)\s*\.is_some\(\s*\)',
        r'let\s+primary_instance\s*=\s*if\s+automation_instance\s*\{\s*None\s*\}\s*else\s*\{\s*'
        r'match\s+crate::app_state::acquire_single_instance\(',
        r'let\s+desktop_state_path\s*=.*?None\s+if\s+automation_instance\s*=>\s*env::temp_dir\(\s*\)'
        r'\s*\.join\(\s*format!\(\s*"khitmee-automation-\{\}"\s*,\s*std::process::id\(\s*\)\s*\)',
        r'load_state\(\s*&desktop_state_path\s*\)',
    )
    if all(re.search(pattern, source, re.DOTALL) for pattern in required):
        return []
    return [_violation(
        "desktop-isolate-automation-startup", _DESKTOP_MAIN,
        "Detect Slint MCP before single-instance acquisition and load state from a per-process directory.",
    )]


def frozen_desktop_checks(files: dict[str, bytes]) -> list[dict]:
    results = []
    for path, raw in files.items():
        if not re.fullmatch(r"\.autoloop/runs/[^/]+\.json", path):
            continue
        checkpoint = json.loads(raw)
        for shard_id, shard in (checkpoint.get("shards") or {}).items():
            for issue in desktop_check_issues(
                shard, run_id=PurePosixPath(path).stem, revision=checkpoint.get("contract_revision", 0),
            ):
                results.append(_violation("desktop-frozen-checks", path, f"{shard_id}: {issue}"))
    return results


RULES = [
    ("desktop-no-polling-timer", no_polling_timer),
    ("desktop-absolute-env-docs", absolute_env_docs),
    ("desktop-preserve-perf-limits", preserve_perf_limits),
    ("desktop-isolate-automation-startup", isolate_automation_startup),
    ("desktop-frozen-checks", frozen_desktop_checks),
]
