"""Conservative file-to-archetype selection for the existing Desk scenario inventory."""

import argparse
from fnmatch import fnmatchcase
from io import BytesIO
import json
from pathlib import Path, PurePosixPath
import subprocess
import sys
from zipfile import ZipFile

from tape import atomic_write, canonical_json, digest

DESKTOP = "desktop-frontend/"
APP = DESKTOP + "crates/khitmee-desktop/"
ERP = DESKTOP + "crates/khitmee-erp/src/"
ALL = "*"

FILE_ARCHETYPES = {
    APP + "ui/frappe_form.slint": {"form", "print"},
    APP + "ui/frappe_dialogs.slint": {"form", "list"},
    APP + "ui/frappe_report.slint": {"report", "query-report"},
    APP + "ui/frappe_views.slint": {"calendar", "dashboard", "kanban", "tree"},
    APP + "ui/frappe_workspace.slint": {"workspace", "page"},
    APP + "src/frappe_write/*": {"form"},
    APP + "src/frappe_core/form*": {"form", "print"},
    APP + "src/frappe_core/list*": {"list", "report"},
    APP + "src/frappe_core/report*": {"report", "query-report"},
    ERP + "report*": {"report", "query-report"},
    ERP + "views*": {"calendar", "dashboard", "kanban", "tree"},
    ERP + "write_path*": {"form"},
    ERP + "workspace*": {ALL},  # Session and Desk bootstrap are shared here.
    DESKTOP + "oracle/tapes/*": {ALL},
    DESKTOP + "e2e/drivers/*": {ALL},
    "tools/verify/packs/desktop/*": {ALL},
    ".github/workflows/support/*": {ALL},
    ".github/workflows/desktop-oracle-tapes.yml": {ALL},
    ".github/workflows/desktop-build.yml": {ALL},
}
SCENARIO_PATHS = (
    DESKTOP + "e2e/scenarios/",
    DESKTOP + "oracle/crawler/scenarios/",
)
REMOVALS_PATH = DESKTOP + "oracle/tapes/tape-removals.json"


def changed_paths(base):
    result = subprocess.run(
        ["git", "diff", "--name-only", "--no-renames", "-z", base, "HEAD", "--"],
        check=True, capture_output=True,
    )
    return [path.decode("utf-8", "surrogateescape") for path in result.stdout.split(b"\0") if path]


def archetypes_for(scenario, classify):
    name = scenario["name"]
    archetypes = {classify(name, scenario)}
    for step in scenario["steps"]:
        action = step.get("action")
        if action == "open_route":
            archetypes.add(classify("", {"steps": [step]}))
        if action == "open_list_row":
            archetypes.update({"list", "form"})
        if action == "click_sidebar":
            archetypes.add("workspace")
    return archetypes


def select_scenarios(scenarios, paths, classify):
    names, archetypes = set(), set()
    for raw_path in paths:
        path = raw_path.replace("\\", "/")
        if path.startswith(SCENARIO_PATHS) and path.endswith(".json"):
            name = PurePosixPath(path).stem
            if name in scenarios:
                names.add(name)
            else:
                archetypes.add(ALL)
            continue
        matches = [value for pattern, value in FILE_ARCHETYPES.items() if fnmatchcase(path, pattern)]
        if matches:
            for match in matches:
                archetypes.update(match)
        elif path.startswith(DESKTOP):
            archetypes.add(ALL)
    return [name for name, scenario in scenarios.items()
            if name in names or ALL in archetypes or archetypes & archetypes_for(scenario, classify)]


def plan_impact(base, base_scenarios, head_scenarios, paths, classify, approvals):
    if not base_scenarios or not head_scenarios:
        raise ValueError("The base and candidate Desk scenario inventories must both be nonempty")
    expected = set(select_scenarios(base_scenarios, paths, classify))
    deleted = base_scenarios.keys() - head_scenarios.keys()
    expected.update(deleted)
    added = head_scenarios.keys() - base_scenarios.keys()
    removals = {}
    for name in sorted(deleted):
        entry = approvals.get(name, {})
        reason = entry.get("reason")
        if (isinstance(reason, str) and reason.strip()
                and entry.get("scenario_hash") == digest(canonical_json(base_scenarios[name]))):
            removals[name] = reason
    return {
        "base_revision": base,
        "expected": sorted(expected),
        "added": sorted(added),
        "removals": removals,
        "no_impact": not (expected or added),
    }


def base_inventory(revision, validate):
    paths = [path.rstrip("/") for path in SCENARIO_PATHS] + [REMOVALS_PATH]
    present = subprocess.check_output(["git", "ls-tree", "--name-only", revision, "--", *paths], text=True)
    if not present:
        raise ValueError("No Desk scenario inventory at the base revision")
    archive = subprocess.check_output(["git", "archive", "--format=zip", revision, "--", *present.splitlines()])
    scenarios = {}
    with ZipFile(BytesIO(archive)) as snapshot:
        approvals = json.loads(snapshot.read(REMOVALS_PATH)) if REMOVALS_PATH in snapshot.namelist() else {}
        for member in sorted(snapshot.namelist()):
            path = PurePosixPath(member)
            if not member.endswith(".json") or f"{path.parent}/" not in SCENARIO_PATHS:
                continue
            scenario = validate(json.loads(snapshot.read(member)), path)
            name = scenario["name"]
            if name in scenarios:
                raise ValueError(f"Duplicate base scenario {name!r}")
            scenarios[name] = scenario
    return scenarios, approvals


def selection_for(base, head_scenarios, classify, validate):
    revision = subprocess.check_output(["git", "rev-parse", "--verify", f"{base}^{{commit}}"], text=True).strip()
    scenarios, approvals = base_inventory(revision, validate)
    return plan_impact(revision, scenarios, head_scenarios, changed_paths(revision), classify, approvals)


def main():
    sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "e2e"))
    from run import SCENARIO_DIRS, scenario_archetype
    from scenario import load_scenarios, validate_scenario

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", required=True)
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    selection = selection_for(args.base, load_scenarios(SCENARIO_DIRS), scenario_archetype, validate_scenario)
    atomic_write(args.out, canonical_json(selection) + b"\n")


if __name__ == "__main__":
    main()
