#!/usr/bin/env python3
"""Conservative one-to-one migration verification orchestrator.

Evidence is state-based: each screen has an `initial` state stored directly in its
capture directory and may have named interaction states in child directories. Missing
or incomparable evidence is always a failure.
"""
from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
from collections import Counter
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]


def load_json(path: Path, default: Any = None) -> Any:
    if not path.exists():
        return default
    return json.loads(path.read_text(encoding="utf-8"))


def write_json(path: Path, value: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")


def norm_text(value: Any) -> str:
    return re.sub(r"\s+", " ", str(value or "")).strip()


def canonical_role(role: str) -> str:
    normalized = norm_text(role).lower().replace("-", "").replace("_", "")
    equivalents = {
        "link": "button",
        "popupbutton": "button",
        "togglebutton": "button",
        "searchbox": "textinput",
        "radio": "radiobutton",
            "textbox": "textinput",
            "listbox": "list",
            "option": "listitem",
            "group": "groupbox",
    }
    return equivalents.get(normalized, normalized)


def web_role(control: dict[str, Any]) -> str:
    explicit = norm_text(control.get("role")).lower()
    if explicit:
        return explicit
    tag = norm_text(control.get("tag")).lower()
    if tag == "button":
        return "button"
    if tag == "a":
        return "link"
    if tag == "select":
        return "combobox"
    if tag == "textarea":
        return "textbox"
    if tag == "input":
        input_type = norm_text(control.get("inputType") or control.get("type")).lower()
        if input_type == "search":
            return "searchbox"
        if input_type == "radio":
            return "radio"
        if input_type == "checkbox":
            return "checkbox"
        return "textbox"
    return tag or "unknown"


def parse_color(value: Any) -> tuple[int, int, int, int] | None:
    if isinstance(value, dict):
        try:
            return (int(value.get("red", value.get("r", 0))), int(value.get("green", value.get("g", 0))), int(value.get("blue", value.get("b", 0))), int(value.get("alpha", value.get("a", 255))))
        except (TypeError, ValueError):
            return None
    text = norm_text(value).lower()
    if not text:
        return None
    if text == "transparent":
        return (0, 0, 0, 0)
    if text.startswith("#"):
        hex_value = text[1:]
        if len(hex_value) == 6:
            hex_value += "ff"
        if len(hex_value) != 8 or not re.fullmatch(r"[0-9a-f]{8}", hex_value):
            return None
        return tuple(int(hex_value[index:index + 2], 16) for index in range(0, 8, 2))  # type: ignore[return-value]
    match = re.fullmatch(r"rgba?\(([^)]+)\)", text)
    if match:
        parts = [part.strip() for part in match.group(1).split(",")]
        if len(parts) < 3:
            return None
        try:
            red, green, blue = (int(float(parts[index])) for index in range(3))
            alpha_float = float(parts[3]) if len(parts) > 3 else 1.0
            alpha = round(alpha_float * 255) if alpha_float <= 1 else round(alpha_float)
            return (red, green, blue, alpha)
        except ValueError:
            return None
    return None


def parse_px(value: Any) -> float | None:
    if isinstance(value, (int, float)):
        return float(value)
    text = norm_text(value).lower()
    if text.endswith("px"):
        text = text[:-2]
    try:
        return float(text)
    except ValueError:
        return None


def primary_font_family(value: Any) -> str:
    first = norm_text(value).split(",", 1)[0].strip().strip('"\'').lower()
    return first


def testable_style(element: dict[str, Any]) -> dict[str, Any]:
    props = element.get("testableProperties") or element.get("testable_properties") or []
    result = {}
    if isinstance(props, list):
        for prop in props:
            if isinstance(prop, dict) and prop.get("name"):
                result[str(prop["name"])] = prop.get("value")
    return result


def compare_control_style(control: str, reference: dict[str, Any], native: dict[str, Any], font_size_tolerance: float) -> list[dict[str, Any]]:
    reference_style = reference.get("computedStyle") or {}
    native_style = testable_style(native)
    failures: list[dict[str, Any]] = []
    if not native_style:
        return [{"control": control, "missingNativeTestableStyle": True}]

    color_pairs = (
        ("backgroundColor", "test-background"),
        ("color", "test-foreground"),
        ("borderColor", "test-border-color"),
    )
    for reference_key, native_key in color_pairs:
        if reference_key == "borderColor":
            reference_border_width = parse_px(reference_style.get("borderWidth"))
            native_border_width = parse_px(native_style.get("test-border-width"))
            if reference_border_width == 0 or native_border_width == 0:
                continue
        expected = parse_color(reference_style.get(reference_key))
        actual = parse_color(native_style.get(native_key))
        if expected is not None and actual is not None and expected != actual:
            failures.append({"control": control, "property": reference_key, "reference": reference_style.get(reference_key), "native": native_style.get(native_key)})
        elif expected is not None and actual is None:
            failures.append({"control": control, "property": reference_key, "missingNativeValue": native_key})

    length_pairs = (
        ("fontSize", "test-font-size", font_size_tolerance),
        ("borderRadius", "test-border-radius", 0.0),
        ("borderWidth", "test-border-width", 0.0),
    )
    for reference_key, native_key, tolerance in length_pairs:
        expected = parse_px(reference_style.get(reference_key))
        actual = parse_px(native_style.get(native_key))
        if expected is not None and actual is not None and abs(expected - actual) > tolerance:
            failures.append({"control": control, "property": reference_key, "reference": reference_style.get(reference_key), "native": native_style.get(native_key), "tolerancePx": tolerance})
        elif expected is not None and actual is None and norm_text(reference_style.get(reference_key)) not in ("", "none"):
            failures.append({"control": control, "property": reference_key, "missingNativeValue": native_key})

    expected_weight = parse_px(reference_style.get("fontWeight"))
    actual_weight = parse_px(native_style.get("test-font-weight"))
    if expected_weight is not None and actual_weight is not None and abs(expected_weight - actual_weight) > 0:
        failures.append({"control": control, "property": "fontWeight", "reference": reference_style.get("fontWeight"), "native": native_style.get("test-font-weight")})
    elif expected_weight is not None and actual_weight is None:
        failures.append({"control": control, "property": "fontWeight", "missingNativeValue": "test-font-weight"})

    expected_family = primary_font_family(reference_style.get("fontFamily"))
    actual_family = primary_font_family(native_style.get("test-font-family"))
    if expected_family and actual_family and expected_family != actual_family:
        failures.append({"control": control, "property": "fontFamily", "reference": reference_style.get("fontFamily"), "native": native_style.get("test-font-family")})
    elif expected_family and not actual_family:
        failures.append({"control": control, "property": "fontFamily", "missingNativeValue": "test-font-family"})
    return failures


def occurrence_keyed(rows: list[dict[str, Any]]) -> dict[str, dict[str, Any]]:
    counts: Counter[tuple[str, str]] = Counter()
    result = {}
    for row in rows:
        base = (row["role"], row["label"])
        counts[base] += 1
        result[f"{base[0]}|{base[1]}|{counts[base]}"] = row
    return result


def web_controls(dom: dict[str, Any]) -> dict[str, dict[str, Any]]:
    rows = []
    for control in dom.get("controls", []) if isinstance(dom, dict) else []:
        if not control.get("visible", True):
            continue
        fallback = control.get("ariaLabel") or ""
        if not fallback:
            if control.get("tag") in ("input", "textarea"):
                fallback = control.get("placeholder") or control.get("id") or control.get("text")
            else:
                fallback = control.get("text") or control.get("placeholder") or control.get("id")
        accessibility_name = norm_text(control.get("accessibilityName"))
        if not accessibility_name and control.get("tag") == "select" and control.get("text"):
            accessibility_name = norm_text(str(control.get("text")).split("\n", 1)[0])
        label = accessibility_name or norm_text(fallback)
        geometry = control.get("geometry") or {}
        rows.append({
            "role": canonical_role(web_role(control)),
            "label": label,
            "x": float(geometry.get("x", 0) or 0),
            "y": float(geometry.get("y", 0) or 0),
            "width": float(geometry.get("width", 0) or 0),
            "height": float(geometry.get("height", 0) or 0),
            "disabled": bool(control.get("disabled")),
            "expanded": control.get("ariaExpanded") or None,
            "value": norm_text(control.get("selectedText") if control.get("tag") == "select" and control.get("selectedText") else (control.get("value") or (control.get("text") if control.get("tag") in ("input", "textarea") else ""))),
            "computedStyle": control.get("computedStyle") or {},
        })
    return occurrence_keyed(rows)


def native_controls(tree: dict[str, Any]) -> dict[str, dict[str, Any]]:
    rows = []
    for element in tree.get("elements", []) if isinstance(tree, dict) else []:
        size = element.get("size") or {}
        if not size.get("width") or not size.get("height") or element.get("computedOpacity", 1) == 0:
            continue
        label = norm_text(element.get("accessibleLabel") or element.get("accessibleValue") or element.get("accessiblePlaceholder"))
        raw_role = norm_text(element.get("accessibleRole") or element.get("role")).lower()
        live_region = norm_text(element.get("accessibleLiveRegion") or element.get("liveRegion")).lower()
        role = "status" if raw_role in ("text", "statictext") and live_region and live_region != "off" else raw_role
        if raw_role in ("text", "statictext") and role != "status":
            continue
        role = canonical_role(role)
        if not label and role in ("unknown", "", "image", "list"):
            continue
        position = element.get("absolutePosition") or {}
        rows.append({
            "role": role or "unknown",
            "label": label,
            "x": float(position.get("x", 0) or 0),
            "y": float(position.get("y", 0) or 0),
            "width": float(size.get("width", 0) or 0),
            "height": float(size.get("height", 0) or 0),
            "disabled": element.get("accessibleEnabled") is not True,
            "expanded": element.get("accessibleExpanded") if element.get("accessibleExpanded") is not None else ("false" if canonical_role(element.get("accessibleRole") or "") == "combobox" else None),
            "value": norm_text(element.get("accessibleValue") or ""),
            "testableProperties": element.get("testableProperties") or element.get("testable_properties") or [],
        })
    return occurrence_keyed(rows)


def compare_visual(reference_png: Path, native_png: Path, report_path: Path, acceptance: dict[str, Any]) -> dict[str, Any]:
    script = ROOT / "tools" / "compare_screenshots.py"
    command = [sys.executable, str(script), str(reference_png), str(native_png), "--report", str(report_path), "--max-failed-pixel-ratio", str(float(acceptance.get("visual_max_failed_pixel_ratio", 0.0)))]
    if acceptance.get("visual_min_mean_ssim") is not None:
        command.extend(["--min-mean-ssim", str(float(acceptance["visual_min_mean_ssim"]))])
    if acceptance.get("visual_max_mean_absolute_channel_delta") is not None:
        command.extend(["--max-mean-absolute-channel-delta", str(float(acceptance["visual_max_mean_absolute_channel_delta"]))])
    result = subprocess.run(command, text=True, capture_output=True)
    report = load_json(report_path, {"passed": False, "error": "comparison did not write a report"})
    report["exitCode"] = result.returncode
    if result.stderr.strip():
        report["stderr"] = result.stderr.strip()
    return report


def compare_structure(reference_dom: dict[str, Any], native_tree: dict[str, Any], tolerance: float, font_size_tolerance: float = 0.0) -> dict[str, Any]:
    reference = web_controls(reference_dom)
    native = native_controls(native_tree)
    missing = sorted(set(reference) - set(native))
    unexpected = sorted(set(native) - set(reference))
    geometry_failures = []
    style_failures = []
    style_checked = 0
    unmanaged_style_controls = []
    for key in sorted(set(reference) & set(native)):
        left = reference[key]
        right = native[key]
        deltas = {axis: abs(left[axis] - right[axis]) for axis in ("x", "y", "width", "height")}
        if any(delta > tolerance for delta in deltas.values()):
            geometry_failures.append({"control": key, "reference": {axis: left[axis] for axis in deltas}, "native": {axis: right[axis] for axis in deltas}, "deltas": deltas})
        interactive = canonical_role(left["role"]) in {"button", "combobox", "textinput", "radiobutton", "checkbox", "slider", "spinbox", "switch", "tab"}
        if (interactive and left["disabled"] != right["disabled"]) or (left.get("expanded") is not None and left.get("expanded") != right.get("expanded")) or left.get("value") != right.get("value"):
            geometry_failures.append({"control": key, "stateMismatch": {"referenceDisabled": left["disabled"], "nativeDisabled": right["disabled"], "referenceExpanded": left.get("expanded"), "nativeExpanded": right.get("expanded"), "referenceValue": left.get("value"), "nativeValue": right.get("value")}})
        if interactive:
            if testable_style(right):
                style_checked += 1
                style_failures.extend(compare_control_style(key, left, right, font_size_tolerance))
            else:
                unmanaged_style_controls.append(key)
    return {
        "passed": not missing and not unexpected and not geometry_failures and not style_failures,
        "referenceControlCount": len(reference),
        "nativeControlCount": len(native),
        "missingControls": missing,
        "unexpectedControls": unexpected,
        "geometryTolerancePx": tolerance,
        "geometryFailures": geometry_failures,
        "fontSizeTolerancePx": font_size_tolerance,
        "styleCheckedControls": style_checked,
        "unmanagedStyleControls": unmanaged_style_controls,
        "styleFailures": style_failures,
    }


def design_token_check(path: Path) -> dict[str, Any]:
    data = load_json(path, None)
    tokens = data.get("tokens", {}) if isinstance(data, dict) else {}
    body = tokens.get("body", {}) if isinstance(tokens, dict) else {}
    typography = tokens.get("typography", {}) if isinstance(tokens, dict) else {}
    colors = tokens.get("colors", {}) if isinstance(tokens, dict) else {}
    evidence = {
        "fontFamilies": bool(typography.get("fontFamilies")),
        "fontSizes": bool(typography.get("fontSizes")),
        "textColors": bool(colors.get("text")),
        "bodyFont": bool(body.get("fontFamily") and body.get("fontSize")),
    }
    return {
        "passed": all(evidence.values()),
        "path": str(path),
        "evidence": evidence,
    }


def keyboard_check(screen_dir: Path, reference_dom: dict[str, Any]) -> dict[str, Any]:
    required = sorted(set(reference_dom.get("pageShortcuts", [])) | {key for control in reference_dom.get("controls", []) for key in control.get("keyboard", [])})
    path = screen_dir / "keyboard-results.json"
    data = load_json(path, None)
    outcomes = data.get("shortcuts", {}) if isinstance(data, dict) else {}
    missing = [key for key in required if outcomes.get(key, {}).get("passed") is not True]
    return {
        "passed": not missing,
        "requiredShortcuts": required,
        "missingBehavioralResults": missing,
        "path": str(path),
    }


def state_dirs(base: Path) -> dict[str, Path]:
    states = {}
    if (base / "reference.png").exists() or (base / "native.png").exists():
        states["initial"] = base
    if base.exists():
        for child in sorted(base.iterdir()):
            if child.is_dir() and ((child / "reference.png").exists() or (child / "native.png").exists()):
                states[child.name] = child
    return states


def compare_state(screen: dict[str, Any], state: str, reference_dir: Path, native_dir: Path, evidence_out: Path) -> dict[str, Any]:
    failures = []
    checks: dict[str, Any] = {}
    reference_png = reference_dir / "reference.png"
    native_png = native_dir / "native.png"
    reference_dom_path = reference_dir / "dom.json"
    native_tree_path = native_dir / "element-tree.json"
    required = {
        "reference-screenshot": reference_png,
        "native-screenshot": native_png,
        "reference-dom": reference_dom_path,
        "reference-trace": reference_dir / "trace.json",
        "native-element-tree": native_tree_path,
    }
    for kind, path in required.items():
        exists = path.exists()
        checks[kind] = {"passed": exists, "path": str(path)}
        if not exists:
            failures.append(f"missing {kind}: {path}")

    token_check = design_token_check(reference_dir / "design-tokens.json")
    checks["design-token-extraction"] = token_check
    if not token_check["passed"]:
        failures.append("ERPNext design-token evidence missing or incomplete")

    acceptance = screen.get("acceptance", {})
    if reference_png.exists() and native_png.exists():
        visual = compare_visual(reference_png, native_png, evidence_out / screen["id"] / state / "visual-comparison.json", acceptance)
        checks["visual-comparison"] = visual
        if not visual.get("passed"):
            failures.append("visual comparison failed or inputs were incomparable")

    reference_dom = load_json(reference_dom_path, {})
    native_tree = load_json(native_tree_path, {})
    if not reference_dom or not native_tree:
        checks["structure"] = {"passed": False, "error": "empty or missing structured evidence"}
        if reference_dom_path.exists() or native_tree_path.exists():
            failures.append("structured evidence is empty; structural checks cannot run")
    else:
        structure = compare_structure(reference_dom, native_tree, float(acceptance.get("geometry_tolerance_px", 0.0)), float(acceptance.get("font_size_tolerance_px", 0.0)))
        checks["structure"] = structure
        if not structure["passed"]:
            failures.append("control identity, text/accessibility semantics, geometry, state, or exposed style comparison failed")
        keyboard = keyboard_check(native_dir, reference_dom)
        checks["keyboard"] = keyboard
        if acceptance.get("require_keyboard_parity", True) and not keyboard["passed"]:
            failures.append("behavioral keyboard evidence missing or failing")

    return {"state": state, "passed": not failures, "failures": failures, "checks": checks}



def performance_check(performance: dict[str, Any], acceptance: dict[str, Any]) -> dict[str, Any]:
    failures: list[str] = []
    if not performance.get("passed"):
        failures.extend(str(failure) for failure in performance.get("failures", [])) or failures.append("performance harness reported failure")
    interactions = performance.get("interactions") or {}
    max_input = acceptance.get("max_p95_input_latency_ms")
    if max_input is not None:
        for key in ("scanP95Ms", "searchP95Ms"):
            value = interactions.get(key)
            if not isinstance(value, (int, float)):
                failures.append(f"performance {key} missing")
            elif value > float(max_input):
                failures.append(f"performance {key} {value:.2f}ms exceeds {float(max_input):.2f}ms")
    max_memory = acceptance.get("max_idle_memory_bytes")
    startup_runs = performance.get("startupRuns")
    if not isinstance(startup_runs, list) or not startup_runs:
        failures.append("performance startupRuns missing")
        startup_runs = []
    if max_memory is not None:
        for run in startup_runs:
            memory = run.get("idleWorkingSetBytes")
            if not isinstance(memory, (int, float)):
                failures.append(f"performance idle memory missing for {run.get('rows', 'unknown')} rows")
            elif memory > float(max_memory):
                failures.append(f"performance idle memory {memory} exceeds {float(max_memory):.0f} for {run.get('rows', 'unknown')} rows")
    max_startup = acceptance.get("max_cold_startup_ms")
    if max_startup is not None:
        for run in startup_runs:
            startup = run.get("coldStartupMs")
            if not isinstance(startup, (int, float)):
                failures.append(f"performance cold startup missing for {run.get('rows', 'unknown')} rows")
            elif startup > float(max_startup):
                failures.append(f"performance cold startup {startup:.2f}ms exceeds {float(max_startup):.2f}ms for {run.get('rows', 'unknown')} rows")
    return {"passed": not failures, "failures": failures, "report": performance}

def evaluate_screen(screen: dict[str, Any], web_reference: Path, native_evidence: Path, evidence_out: Path, business_report: Path | None, performance_report: Path | None) -> dict[str, Any]:
    reference_id = screen["source_route"].strip("/").replace("/", "-").replace("#", "--") or "root"
    aliases = [reference_id, screen["source_route"].strip("/").replace("_", "-").replace("#", "--"), screen["id"]]
    reference_base = next((web_reference / alias for alias in aliases if (web_reference / alias).exists()), web_reference / reference_id)
    native_base = native_evidence / screen["id"]
    reference_states = state_dirs(reference_base)
    native_states = state_dirs(native_base)
    state_names = sorted(set(reference_states) | set(native_states) | {"initial"}, key=lambda value: (value != "initial", value))
    result = {"screen": screen["id"], "passed": False, "failures": [], "states": [], "checks": {}}
    if not state_names:
        result["failures"].append(f"no reference or native capture states found for {screen['id']}")
    for state in state_names:
        if state not in reference_states:
            state_result = {"state": state, "passed": False, "failures": ["reference state capture missing"], "checks": {}}
        elif state not in native_states:
            state_result = {"state": state, "passed": False, "failures": ["native state capture missing"], "checks": {}}
        else:
            state_result = compare_state(screen, state, reference_states[state], native_states[state], evidence_out)
        result["states"].append(state_result)
        result["failures"].extend(f"{state}: {failure}" for failure in state_result["failures"])

    screen_business_report = business_report or (ROOT / "evidence" / "business" / f"{screen['id']}-business.json")
    if not screen_business_report.exists():
        result["checks"]["business-outcome"] = {"passed": False, "error": "business outcome report missing"}
        result["failures"].append("business outcome evidence missing")
    else:
        business = load_json(screen_business_report, {})
        result["checks"]["business-outcome"] = business
        if not business.get("passed"):
            result["failures"].append("business outcome comparison failed")
    if performance_report is None or not performance_report.exists():
        result["checks"]["performance"] = {"passed": False, "error": "performance report missing"}
        result["failures"].append("performance evidence missing")
    else:
        performance = performance_check(load_json(performance_report, {}), screen.get("acceptance", {}))
        result["checks"]["performance"] = performance
        if not performance.get("passed"):
            result["failures"].append("performance qualification failed")
    result["passed"] = not result["failures"]
    return result


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--registry", default=str(ROOT / "registry" / "screens.json"))
    parser.add_argument("--web-reference", default=str(ROOT / "evidence" / "web-reference"))
    parser.add_argument("--native-evidence", default=str(ROOT / "evidence" / "native"))
    parser.add_argument("--evidence-out", default=str(ROOT / "evidence" / "verification"))
    parser.add_argument("--business-report")
    parser.add_argument("--performance-report")
    parser.add_argument("--screen", action="append", default=[])
    parser.add_argument("--update-registry", action="store_true")
    args = parser.parse_args()

    registry_path = Path(args.registry)
    registry = load_json(registry_path)
    if registry is None:
        print(f"missing registry {registry_path}; run discover.py", file=sys.stderr)
        return 2
    selected = set(args.screen)
    screens = [screen for screen in registry.get("screens", []) if not selected or screen.get("id") in selected]
    business_report = Path(args.business_report) if args.business_report else None
    performance_report = Path(args.performance_report) if args.performance_report else None
    results = [evaluate_screen(screen, Path(args.web_reference), Path(args.native_evidence), Path(args.evidence_out), business_report, performance_report) for screen in screens]
    report = {
        "schemaVersion": 2,
        "generatedAt": datetime.now(timezone.utc).replace(microsecond=0).isoformat().replace("+00:00", "Z"),
        "passed": bool(results) and all(item["passed"] for item in results),
        "results": results,
    }
    write_json(Path(args.evidence_out) / "verification-report.json", report)

    if args.update_registry:
        for screen in registry.get("screens", []):
            matched = next((item for item in results if item["screen"] == screen.get("id")), None)
            if matched and matched["passed"]:
                screen["failures"] = []
                if screen.get("status") != "regression-locked":
                    screen["status"] = "verified"
            elif matched:
                screen["failures"] = matched["failures"]
        write_json(registry_path, registry)

    print(json.dumps({"passed": report["passed"], "report": str(Path(args.evidence_out) / "verification-report.json"), "screens": len(results)}))
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
