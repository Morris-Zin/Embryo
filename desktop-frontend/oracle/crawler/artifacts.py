"""Compile observations into a deterministic, bounded corpus and runner scenarios."""

from collections import defaultdict
import json
from pathlib import Path
from urllib.parse import unquote

from discovery import slug


def canonical(value):
    return json.dumps(value, sort_keys=True, ensure_ascii=False, separators=(",", ":"))


class Corpus:
    def __init__(self):
        self.entries = {}
        self.scenarios = {}
        self.visits = defaultdict(dict)
        self.shortcuts = defaultdict(set)

    def visit(self, target, outcome):
        self.visits[target.archetype][target.route] = outcome

    def record(self, target, control, action, observation):
        key = target.archetype, control, action
        entry = self.entries.setdefault(key, {"count": 0, "doctypes": set(), "routes": set(), "examples": {}})
        entry["count"] += 1
        if target.doctype:
            entry["doctypes"].add(target.doctype)
        entry["routes"].add(target.route)
        example = {"source_route": target.route, **observation}
        # Keep the lexicographically first distinct example for each observable effect.
        shape = canonical({key: example.get(key) for key in ("calls", "route_changed", "feedback")})
        previous = entry["examples"].get(shape)
        if previous is None or canonical(example) < canonical(previous):
            entry["examples"][shape] = example

    def add_scenario(self, target, result, element=None, *, source=None):
        if not target.stable_route or not result or "{" in result or "{" in target.route:
            return
        source = unquote(source or target.route)
        result = unquote(result)
        steps = [{"action": "open_route", "route": source}]
        if element is not None:
            if element["kind"] != "sidebar" or element["label"] not in {"Selling", "Stock", "Buying", "Accounting"}:
                return
            if result == source:
                return
            steps.append({"action": "click_sidebar", "label": element["label"]})
        steps.append({"assert": "route_is", "route": result})
        name = "oracle_" + slug(target.route).replace("-", "_")
        if element:
            name += "_sidebar_" + slug(element["label"]).replace("-", "_")
        self.scenarios[name] = {"schema": 1, "name": name, "steps": steps}

    def write(self, root):
        output = {}
        matrix = defaultdict(dict)
        for (archetype, control, action), entry in sorted(self.entries.items()):
            key = slug(control) + "__" + action
            example_keys = sorted(entry["examples"], key=lambda shape: (
                not bool(entry["examples"][shape].get("calls")), shape,
            ))[:3]
            summary = {"observed_count": entry["count"], "example_doctypes": sorted(entry["doctypes"]),
                       "example_routes": sorted(entry["routes"])[:8]}
            matrix[archetype][key] = summary
            output[f"corpus/{archetype}/{key}.json"] = {
                "schema": 1, "archetype": archetype, "control_type": control, "action": action, **summary,
                "observations": [entry["examples"][shape] for shape in example_keys],
            }
        for name, scenario in self.scenarios.items():
            output[f"scenarios/{name}.json"] = scenario
        output["coverage.json"] = {
            "schema": 1, "matrix": dict(matrix), "route_attempts": dict(self.visits),
            "scenarios": len(self.scenarios),
            "shortcut_registrations": {key: sorted(values) for key, values in self.shortcuts.items()},
        }
        for relative, value in sorted(output.items()):
            path = root / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(json.dumps(value, indent=2, sort_keys=True, ensure_ascii=False) + "\n",
                            encoding="utf-8", newline="\n")
        for path in [*root.glob("corpus/*/*.json"), *root.glob("scenarios/oracle_*.json")]:
            if path.relative_to(root).as_posix() not in output:
                path.unlink()
