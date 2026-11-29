from __future__ import annotations

import hashlib
import json
import os
import re
import shlex
from datetime import datetime, timezone
from typing import Any, Optional


def canonical_provider(provider: object) -> str:
    text = str(provider or "unknown")
    lowered = text.lower()
    if "claude" in lowered:
        return "claude"
    if "codex" in lowered:
        return "codex"
    if "devin" in lowered or "acpregistry" in lowered:
        return "devin"
    return text


def parse_time(value: object) -> datetime | None:
    if not isinstance(value, str) or not value:
        return None
    text = value.strip()
    if len(text) == 10 and text[4] == "-":
        text += "T00:00:00Z"
    if text.endswith("Z"):
        text = text[:-1] + "+00:00"
    try:
        parsed = datetime.fromisoformat(text)
    except ValueError:
        return None
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=timezone.utc)
    return parsed.astimezone(timezone.utc)


def since_datetime(value: str) -> datetime:
    parsed = parse_time(value)
    if parsed is None:
        raise ValueError(f"invalid --since value: {value!r}")
    return parsed


def is_since(value: object, since: datetime) -> bool:
    parsed = parse_time(value)
    return parsed is not None and parsed >= since


def safe_int(value: object) -> int | None:
    if isinstance(value, bool) or value is None:
        return None
    if isinstance(value, int):
        return value
    if isinstance(value, float) and value.is_integer():
        return int(value)
    return None


def safe_float(value: object) -> float | None:
    if isinstance(value, bool) or value is None:
        return None
    if isinstance(value, (int, float)):
        return float(value)
    return None


def payload_bytes(value: Any) -> int | None:
    if value is None:
        return None
    if isinstance(value, bytes):
        return len(value)
    if isinstance(value, str):
        return len(value.encode("utf-8", errors="replace"))
    if isinstance(value, list):
        return sum(payload_bytes(item) or 0 for item in value)
    if isinstance(value, dict):
        return sum(payload_bytes(item) or 0 for item in value.values())
    return len(str(value).encode("utf-8", errors="replace"))


def normalized_path_key(path: str) -> str:
    text = path.strip().strip('"').strip("'")
    text = text.replace("/", "\\")
    text = os.path.normpath(text)
    return os.path.normcase(text)


def path_hash(path: str) -> str:
    return hashlib.sha256(normalized_path_key(path).encode("utf-8", errors="replace")).hexdigest()[:16]


def _split_shell_words(command: str) -> list[str]:
    try:
        words = shlex.split(command, posix=False)
    except ValueError:
        words = command.split()
    cleaned: list[str] = []
    for word in words:
        if len(word) >= 2 and word[0] == word[-1] and word[0] in {"'", '"'}:
            word = word[1:-1]
        cleaned.append(word)
    return cleaned


_SEGMENT_SEPARATORS = frozenset({"&&", ";", "|", "||", "&"})
_OUTPUT_REDIRECT = re.compile(r"^\d*(>>?|>&)\S*$|^&>>?\S*$")
# Options that consume the following word as their value (unless written as
# --opt=value or with the value attached, e.g. -n50).
_HEAD_TAIL_VALUE_OPTIONS = frozenset({"-n", "-c", "--lines", "--bytes", "-s", "--sleep-interval", "--pid", "--max-unchanged-stats"})
_GET_CONTENT_VALUE_PARAMS = frozenset(
    {"-totalcount", "-tail", "-head", "-first", "-last", "-encoding", "-readcount", "-delimiter", "-stream", "-filter", "-include", "-exclude", "-credential"}
)
_GET_CONTENT_PATH_PARAMS = frozenset({"-path", "-literalpath", "-lp", "-pspath"})


def _command_base(word: str) -> str:
    return word.rsplit("/", 1)[-1].rsplit("\\", 1)[-1].lower()


def _segment_operands(words: list[str], value_options: frozenset[str]) -> tuple[list[str], list[str]]:
    """Split one command's arguments into (operands, input-redirect targets).

    Stops at the end of the shell segment; drops output redirections and the
    values of options that take an argument.
    """
    operands: list[str] = []
    inputs: list[str] = []
    index = 0
    while index < len(words):
        word = words[index]
        if word in _SEGMENT_SEPARATORS:
            break
        if word == "<":
            if index + 1 < len(words) and words[index + 1] not in _SEGMENT_SEPARATORS:
                inputs.append(words[index + 1])
            index += 2
            continue
        if word.startswith("<") and len(word) > 1 and not word.startswith("<<"):
            inputs.append(word[1:])
            index += 1
            continue
        if _OUTPUT_REDIRECT.match(word):
            # A bare ">" / ">>" / "2>" also consumes the following target word.
            index += 2 if re.fullmatch(r"\d*>>?|&>>?", word) else 1
            continue
        if word.startswith("-") and word != "-":
            index += 2 if word.lower() in value_options else 1
            continue
        if word != "-":
            operands.append(word)
        index += 1
    return operands, inputs


_ENV_ASSIGNMENT = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*=")
_COMMAND_WRAPPERS = frozenset({"sudo", "env", "command", "nohup", "time", "exec", "builtin"})
_POSIX_SHELLS = frozenset({"bash", "sh", "zsh", "dash", "bash.exe", "sh.exe"})
_POWERSHELLS = frozenset({"pwsh", "pwsh.exe", "powershell", "powershell.exe"})


def _command_positions(words: list[str]) -> list[int]:
    """Indexes of words in shell command position (not arguments).

    A command starts each segment; leading VAR=value assignments and simple
    wrappers (sudo, env, time, ...) together with their dash options are skipped.
    """
    positions: list[int] = []
    expecting = True
    after_wrapper = False
    for index, word in enumerate(words):
        if word in _SEGMENT_SEPARATORS:
            expecting, after_wrapper = True, False
            continue
        if not expecting:
            continue
        if _ENV_ASSIGNMENT.match(word) or (after_wrapper and word.startswith("-")):
            continue
        if _command_base(word) in _COMMAND_WRAPPERS:
            after_wrapper = True
            continue
        positions.append(index)
        expecting, after_wrapper = False, False
    return positions


def _nested_shell_body(base: str, rest: list[str]) -> str | None:
    """The command string passed to `bash -c`, `pwsh -Command`, or `cmd /c`."""
    for position, candidate in enumerate(rest):
        if candidate in _SEGMENT_SEPARATORS:
            return None
        lowered = candidate.lower()
        if base in _POSIX_SHELLS and re.fullmatch(r"-[a-z]*c[a-z]*", lowered):
            return rest[position + 1] if position + 1 < len(rest) else None
        if base in _POWERSHELLS and lowered in {"-command", "-c"}:
            return rest[position + 1] if position + 1 < len(rest) else None
        if base in {"cmd", "cmd.exe"} and lowered in {"/c", "/k"}:
            tail = rest[position + 1 :]
            end = next((i for i, word in enumerate(tail) if word in _SEGMENT_SEPARATORS), len(tail))
            return " ".join(tail[:end]) or None
    return None


def extract_read_paths(command: object, _depth: int = 0) -> tuple[str, ...]:
    if not isinstance(command, str) or not command.strip() or _depth > 3:
        return ()
    paths: list[str] = []
    words = _split_shell_words(command)
    if not words:
        return ()
    read_commands = {"cat", "head", "tail", "less", "more", "type"}
    for index in _command_positions(words):
        base = _command_base(words[index])
        rest = words[index + 1 :]
        if not rest:
            continue
        nested = _nested_shell_body(base, rest)
        if nested is not None:
            paths.extend(extract_read_paths(nested, _depth + 1))
            continue
        if base in read_commands:
            value_options = _HEAD_TAIL_VALUE_OPTIONS if base in {"head", "tail"} else frozenset()
            operands, inputs = _segment_operands(rest, value_options)
            paths.extend(operands)
            paths.extend(inputs)
        elif base == "sed":
            # Without -e/-f/--expression/--file, the first positional is the script.
            script_given = any(
                candidate in {"-e", "-f", "--expression", "--file"} or candidate.startswith(("--expression=", "--file="))
                for candidate in rest[: next((i for i, c in enumerate(rest) if c in _SEGMENT_SEPARATORS), len(rest))]
            )
            operands, inputs = _segment_operands(rest, frozenset({"-e", "-f", "--expression", "--file", "-l", "--line-length"}))
            paths.extend(operands if script_given else operands[1:])
            paths.extend(inputs)
        elif base in {"get-content", "gc"}:
            explicit: list[str] = []
            positional: list[str] = []
            position = 0
            while position < len(rest):
                candidate = rest[position]
                lowered = candidate.lower()
                if candidate in _SEGMENT_SEPARATORS:
                    break
                if lowered in _GET_CONTENT_PATH_PARAMS:
                    if position + 1 < len(rest):
                        explicit.append(rest[position + 1])
                    position += 2
                    continue
                if lowered in _GET_CONTENT_VALUE_PARAMS:
                    position += 2
                    continue
                if candidate.startswith("-"):
                    position += 1
                    continue
                positional.append(candidate)
                position += 1
            paths.extend(explicit or positional[:1])
    return tuple(dict.fromkeys(paths))


def read_path_hashes_from_command(command: object) -> tuple[str, ...]:
    return tuple(path_hash(path) for path in extract_read_paths(command))


def infer_role(thread_id: object, title: object, sidechain: bool = False) -> str:
    if sidechain:
        return "sidechain"
    thread_text = str(thread_id or "").lower()
    title_text = str(title or "").lower()
    if "review" in title_text:
        return "review"
    if thread_text.startswith("thread:delegated-task") or "delegate-task" in thread_text:
        return "delegation"
    return "worker"


def infer_shard(title: object) -> str | None:
    if not isinstance(title, str):
        return None
    match = re.search(r"\bshard\s*[/=:-]\s*([a-z0-9_.-]+)", title, flags=re.I)
    if match:
        return match.group(1).strip("._-").lower() or None
    return None


def project_text_hit(project_filter: str | None, *values: object) -> bool:
    if not project_filter:
        return True
    needle = project_filter.lower().replace("\\", "/")
    for value in values:
        if value is None:
            continue
        text = str(value).lower().replace("\\", "/")
        if needle in text:
            return True
        compact = needle.replace("-", "").replace("_", "")
        if compact and compact in text.replace("-", "").replace("_", ""):
            return True
    return False


def json_dumps_compact(value: Any) -> str:
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=True)
