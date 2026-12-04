"""Scenario loading and validation for the desktop/web differential E2E suite.

The JSON format intentionally uses the small action vocabulary shared by the
Playwright web driver and the Slint MCP native driver. String shorthand is
accepted for simple actions so scenarios stay close to the contract language
(for example: "click_sidebar Selling").
"""
from __future__ import annotations

import json
import re
from pathlib import Path
from typing import Any

SCHEMA_VERSION = 1

ACTIONS = {
    "open_route",
    "click_sidebar",
    "toggle_sidebar_section",
    "click_breadcrumb",
    "open_list_row",
    "set_field",
    "press",
    "click_action",
    "click_control",
    "select_field",
    "choose_link",
    "grid_action",
    "add_tag",
    "add_comment",
    "assign_to",
    "focus_field",
    "add_filter",
    "set_filter",
    "toggle_sort",
    "load_more",
    "set_page_size",
    "expand_grid_row",
    "toggle_tree_node",
    "move_kanban_card",
    "back",
    "forward",
}

ASSERTIONS = {
    "route_is",
    "title_contains",
    "breadcrumb_is",
    "breadcrumb_contains",
    "feedback_shown",
    "control_shown",
    "form_number",
    "server_state",
    "ssim_vs_web",
    "sidebar_matches_web",
    "rpc_shape",
    "dialog_fields",
    "dom_delta",
}

ACTION_REQUIRED_ARGS = {
    "open_route": ("route",),
    "click_sidebar": ("label",),
    "toggle_sidebar_section": ("label",),
    "click_breadcrumb": ("index",),
    "open_list_row": (),
    "set_field": ("field", "value"),
    "press": ("keys",),
    "click_action": ("action_name",),
    "click_control": ("label",),
    "select_field": ("field", "label", "value"),
    "choose_link": ("field", "label", "target", "query", "choice"),
    "grid_action": ("table", "label", "operation"),
    "add_tag": ("tag",),
    "add_comment": ("text",),
    "assign_to": ("user",),
    "focus_field": ("field",),
    "add_filter": ("field", "value"),
    "set_filter": ("field", "value"),
    "toggle_sort": ("field",),
    "load_more": (),
    "set_page_size": ("size",),
    "expand_grid_row": ("field", "index"),
    "toggle_tree_node": ("index",),
    "move_kanban_card": ("card", "column"),
    "back": (),
    "forward": (),
}

SHORTHAND = {
    "open_route": "route",
    "click_sidebar": "label",
    "toggle_sidebar_section": "label",
    "click_breadcrumb": "index",
    "open_list_row": "index",
    "press": "keys",
    "click_action": "action_name",
    "click_control": "label",
    "add_tag": "tag",
    "add_comment": "text",
    "assign_to": "user",
    "focus_field": "field",
    "toggle_sort": "field",
    "set_page_size": "size",
    "toggle_tree_node": "index",
}


class ScenarioError(ValueError):
    """Raised when a scenario file is not in the supported schema."""


_TOKEN_RE = re.compile(r"\{([a-zA-Z0-9_.-]+)\}")


def interpolate(value: Any, context: dict[str, Any]) -> Any:
    """Recursively expand `{name}` tokens in strings."""
    if isinstance(value, str):
        def replace(match: re.Match[str]) -> str:
            key = match.group(1)
            current: Any = context
            for part in key.split("."):
                if isinstance(current, dict) and part in current:
                    current = current[part]
                else:
                    return match.group(0)
            return str(current)
        return _TOKEN_RE.sub(replace, value)
    if isinstance(value, list):
        return [interpolate(item, context) for item in value]
    if isinstance(value, dict):
        return {key: interpolate(item, context) for key, item in value.items()}
    return value


def parse_step(raw: Any, index: int) -> dict[str, Any]:
    """Normalize one scenario step into an action or assertion mapping."""
    where = f"step {index}"
    if isinstance(raw, str):
        parts = raw.split()
        if not parts:
            raise ScenarioError(f"{where}: empty string step")
        verb = parts[0]
        if verb in ASSERTIONS:
            if len(parts) < 2:
                raise ScenarioError(f"{where}: assertion {verb!r} needs a value")
            return {"assert": verb, "value": " ".join(parts[1:])}
        if verb not in ACTIONS:
            raise ScenarioError(f"{where}: unsupported action/assertion {verb!r}")
        required = ACTION_REQUIRED_ARGS[verb]
        result: dict[str, Any] = {"action": verb}
        if verb in {"set_field", "add_filter", "set_filter"}:
            if len(parts) < 3:
                raise ScenarioError(f"{where}: {verb} requires <fieldname> <value>")
            result["field"] = parts[1]
            result["value"] = " ".join(parts[2:])
        elif verb == "expand_grid_row":
            if len(parts) != 3:
                raise ScenarioError(f"{where}: expand_grid_row requires <fieldname> <index>")
            result["field"] = parts[1]
            try:
                result["index"] = int(parts[2])
            except ValueError as error:
                raise ScenarioError(f"{where}: grid row index must be an integer") from error
        elif verb in SHORTHAND:
            key = SHORTHAND[verb]
            if len(parts) < 2:
                raise ScenarioError(f"{where}: {verb} requires {'/'.join(required)}")
            value_arg: Any = " ".join(parts[1:])
            if key in {"index", "size"}:
                try:
                    value_arg = int(value_arg)
                except ValueError as error:
                    raise ScenarioError(f"{where}: {key} must be an integer") from error
            result[key] = value_arg
        return result

    if not isinstance(raw, dict):
        raise ScenarioError(f"{where}: step must be an object or string")
    if "action" in raw and "assert" in raw:
        raise ScenarioError(f"{where}: cannot contain both action and assert")
    if "action" in raw:
        action = raw["action"]
        if action not in ACTIONS:
            raise ScenarioError(f"{where}: unsupported action {action!r}")
        missing = [key for key in ACTION_REQUIRED_ARGS[action] if key not in raw]
        if missing:
            raise ScenarioError(f"{where}: action {action!r} missing {', '.join(missing)}")
        if action == "open_list_row" and "index" not in raw and "name" not in raw:
            raise ScenarioError(f"{where}: open_list_row missing index or name")
        for key in ("index", "size"):
            if key in raw and type(raw[key]) is not int:
                raise ScenarioError(f"{where}: {key} must be an integer")
        return dict(raw)
    if "assert" in raw:
        assertion = raw["assert"]
        if assertion not in ASSERTIONS:
            raise ScenarioError(f"{where}: unsupported assertion {assertion!r}")
        if "timeout" in raw:
            timeout = raw["timeout"]
            if type(timeout) not in (int, float) or not 0 < timeout <= 60:
                raise ScenarioError(f"{where}: timeout must be in (0, 60] seconds")
        if assertion not in {"server_state", "ssim_vs_web", "sidebar_matches_web", "feedback_shown", "rpc_shape", "dom_delta"} and "value" not in raw and assertion != "route_is":
            raise ScenarioError(f"{where}: assertion {assertion!r} missing value")
        if assertion == "route_is" and "route" not in raw and "value" not in raw:
            raise ScenarioError(f"{where}: route_is missing route")
        if assertion == "form_number" and not all(isinstance(raw.get(key), str) for key in ("field", "label")):
            raise ScenarioError(f"{where}: form_number requires a field and label")
        if assertion in {"server_state", "rpc_shape", "dom_delta"} and not isinstance(raw.get("check"), dict):
            raise ScenarioError(f"{where}: {assertion} missing object-valued check")
        if assertion in {"server_state", "feedback_shown"} and "value" not in raw:
            raise ScenarioError(f"{where}: {assertion} missing value")
        if assertion == "ssim_vs_web":
            margin = raw.get("margin")
            if type(margin) not in (float, int) or not 0 <= margin < 1:
                raise ScenarioError(f"{where}: ssim_vs_web needs a margin in [0, 1)")
            if raw.get("region") not in {"form_header", "sidebar"}:
                raise ScenarioError(f"{where}: unknown screenshot region")
        return dict(raw)
    raise ScenarioError(f"{where}: step needs an action or assert key")


def validate_scenario(data: dict[str, Any], path: Path) -> dict[str, Any]:
    if data.get("schema") != SCHEMA_VERSION:
        raise ScenarioError(f"{path}: schema must be {SCHEMA_VERSION}")
    name = data.get("name")
    if not isinstance(name, str) or not re.fullmatch(r"[a-z0-9][a-z0-9_]*", name):
        raise ScenarioError(f"{path}: name must be snake_case lowercase")
    if path.stem != name:
        raise ScenarioError(f"{path}: file name must match scenario name {name!r}")
    if not isinstance(data.get("steps"), list) or not data["steps"]:
        raise ScenarioError(f"{path}: steps must be a non-empty list")
    for key in ("doctype", "document", "route"):
        if key in data and not isinstance(data[key], str):
            raise ScenarioError(f"{path}: {key} must be a string")
    native = data.get("native", {})
    if not isinstance(native, dict):
        raise ScenarioError(f"{path}: native must be an object")
    cleanup = data.get("cleanup", [])
    if not isinstance(cleanup, list) or not all(isinstance(item, dict) for item in cleanup):
        raise ScenarioError(f"{path}: cleanup must be a list of objects")
    coverage = data.get("coverage", [])
    if not isinstance(coverage, list):
        raise ScenarioError(f"{path}: coverage must be a list of objects")
    for entry in coverage:
        if not isinstance(entry, dict) or set(entry) != {"archetype", "control", "action"}:
            raise ScenarioError(f"{path}: coverage entries need archetype, control, and action")
        if not all(isinstance(entry[key], str) and entry[key] and "/" not in entry[key]
                   for key in ("archetype", "control", "action")):
            raise ScenarioError(f"{path}: coverage archetype, control, and action must be non-empty strings")
    out = dict(data)
    out["steps"] = [parse_step(step, index) for index, step in enumerate(data["steps"])]
    return out


def load_scenario(path: str | Path) -> dict[str, Any]:
    scenario_path = Path(path)
    try:
        data = json.loads(scenario_path.read_text(encoding="utf-8"))
    except json.JSONDecodeError as error:
        raise ScenarioError(f"{scenario_path}: invalid JSON: {error}") from error
    if not isinstance(data, dict):
        raise ScenarioError(f"{scenario_path}: top level must be an object")
    return validate_scenario(data, scenario_path)


def load_scenarios(directories: str | Path | list[str | Path] | tuple[str | Path, ...]) -> dict[str, dict[str, Any]]:
    if isinstance(directories, (str, Path)):
        roots = [Path(directories)]
    else:
        roots = [Path(directory) for directory in directories]
    scenarios: dict[str, dict[str, Any]] = {}
    for root in roots:
        for path in sorted(root.glob("*.json")):
            scenario = load_scenario(path)
            if scenario["name"] in scenarios:
                raise ScenarioError(f"{path}: duplicate scenario name {scenario['name']!r}")
            scenarios[scenario["name"]] = scenario
    return scenarios
