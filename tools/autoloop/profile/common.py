from __future__ import annotations

import json
from typing import Any

from .model import UsageRecord

CORE_FIELDS = (
    "run",
    "shard",
    "task",
    "model",
    "role",
    "retry",
    "turn",
    "cached_input",
    "cache_write",
    "uncached_input",
    "output",
    "reasoning",
    "cost",
    "currency",
)


def finish_record(record: UsageRecord, default_reason: str = "not_observed") -> UsageRecord:
    for field_name in CORE_FIELDS:
        if getattr(record, field_name) is None and field_name not in record.unknowns:
            record.unknowns[field_name] = default_reason
    return record


def loads_object(text: object) -> dict[str, Any]:
    if not isinstance(text, str) or not text:
        return {}
    try:
        value = json.loads(text)
    except Exception:
        return {}
    return value if isinstance(value, dict) else {}


def has_numeric_usage(values: object) -> bool:
    if not isinstance(values, dict):
        return False
    return any(isinstance(value, (int, float)) and not isinstance(value, bool) for value in values.values())


FILE_READ_TOOL_NAMES = frozenset({"read", "read_file", "readfile", "file_read", "notebookread", "notebook_read", "view", "view_file"})


def is_file_read_tool(tool_name: object) -> bool:
    """True only for tools whose path argument is a file they read (not Write/Edit/Grep)."""
    if not isinstance(tool_name, str) or not tool_name.strip():
        return False
    # MCP tools are named mcp__<server>__<tool>; judge the tool part.
    normalized = tool_name.strip().lower().rsplit("__", 1)[-1]
    return normalized in FILE_READ_TOOL_NAMES


def tool_read_hashes(tool_input: object, tool_name: object = None) -> tuple[str, ...]:
    from .util import path_hash, read_path_hashes_from_command

    hashes: list[str] = []
    if isinstance(tool_input, dict):
        # A path argument is read evidence only for tools known to read that file;
        # Write/Edit also take file_path, and Grep/Glob take a search root.
        if is_file_read_tool(tool_name):
            for key in ("file_path", "path", "notebook_path"):
                value = tool_input.get(key)
                if isinstance(value, str) and value:
                    hashes.append(path_hash(value))
        for key in ("command", "cmd", "input"):
            value = tool_input.get(key)
            if isinstance(value, str):
                hashes.extend(read_path_hashes_from_command(value))
    elif isinstance(tool_input, str):
        hashes.extend(read_path_hashes_from_command(tool_input))
    return tuple(dict.fromkeys(hashes))
