"""Conservative file-to-archetype selection for the existing Desk scenario inventory."""

from fnmatch import fnmatchcase
from pathlib import PurePosixPath
import subprocess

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
    "tools/verify/packs/desktop/*": {ALL},
    ".github/workflows/desktop-oracle-tapes.yml": {ALL},
    ".github/workflows/desktop-build.yml": {ALL},
}
SCENARIO_PATHS = (
    DESKTOP + "e2e/scenarios/",
    DESKTOP + "oracle/crawler/scenarios/",
)


def changed_paths(base):
    result = subprocess.run(
        ["git", "diff", "--name-only", "--no-renames", "-z", f"{base}...HEAD", "--"],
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
