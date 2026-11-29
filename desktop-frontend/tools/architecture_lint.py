#!/usr/bin/env python3
"""Architectural guardrails for the native migration workspace."""
from __future__ import annotations

import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
FORBIDDEN_DEPENDENCY_PARTS = ("tauri", "electron", "webview", "wry", "tao", "tiny_http", "axum")
REQUIRED_EVIDENCE_KINDS = {
    "reference-screenshot",
    "native-screenshot",
    "visual-comparison",
    "interaction-trace",
    "business-outcome",
    "performance",
}


def iter_cargo_manifests():
    yield ROOT / "Cargo.toml"
    yield from sorted(ROOT.glob("crates/*/Cargo.toml"))


def manifest_dependency_names(path: Path) -> set[str]:
    names = set()
    dependency_section = False
    for raw_line in path.read_text(encoding="utf-8").splitlines():
        line = raw_line.split("#", 1)[0].strip()
        if not line:
            continue
        if line.startswith("["):
            section = line.strip("[]").strip().strip('"')
            dependency_section = section == "dependencies" or section.endswith(".dependencies") or section in {"dev-dependencies", "build-dependencies"}
            continue
        if dependency_section:
            match = line.split("=", 1)[0].strip().strip('"')
            if match:
                names.add(match)
    return names


def lint_dependencies() -> list[str]:
    errors = []
    for manifest in iter_cargo_manifests():
        for dependency in manifest_dependency_names(manifest):
            lowered = dependency.lower()
            if any(part in lowered for part in FORBIDDEN_DEPENDENCY_PARTS):
                errors.append(f"{manifest}: forbidden browser/loopback dependency '{dependency}'")
    lock = ROOT / "Cargo.lock"
    if lock.exists():
        lock_text = lock.read_text(encoding="utf-8", errors="ignore").lower()
        for part in FORBIDDEN_DEPENDENCY_PARTS:
            if f'name = "{part}' in lock_text or f'name = "{part}"' in lock_text:
                errors.append(f"{lock}: forbidden dependency '{part}' appears in lockfile")
    return errors


def lint_design_token_centralization() -> list[str]:
    errors = []
    ui_dir = ROOT / "crates" / "khitmee-desktop" / "ui"
    for path in sorted(ui_dir.glob("*.slint")):
        if path.name == "theme.slint":
            continue
        for line_number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
            if "#" in line and any(token in line for token in ("color", "background", "border", "#")):
                import re
                literals = re.findall(r"#[0-9a-fA-F]{3,8}\b", line)
                if literals:
                    errors.append(f"{path}:{line_number}: hard-coded color literal {', '.join(literals)} outside theme.slint")
    return errors


def lint_registry() -> list[str]:
    registry_path = ROOT / "registry" / "screens.json"
    errors = []
    if not registry_path.exists():
        return [f"missing registry {registry_path}; run discover.py"]
    registry = json.loads(registry_path.read_text(encoding="utf-8"))
    if registry.get("framework") != "slint":
        errors.append("registry framework must remain 'slint' until framework qualification explicitly changes it")
    seen = set()
    for screen in registry.get("screens", []):
        screen_id = screen.get("id", "<missing>")
        if screen_id in seen:
            errors.append(f"duplicate registry screen id {screen_id}")
        seen.add(screen_id)
        acceptance = screen.get("acceptance", {})
        if acceptance.get("visual_max_failed_pixel_ratio") != 0.0:
            errors.append(f"{screen_id}: visual acceptance tolerance was weakened")
        for key in (
            "require_text_parity",
            "require_accessibility_parity",
            "require_keyboard_parity",
            "require_business_outcome_parity",
        ):
            if acceptance.get(key) is not True:
                errors.append(f"{screen_id}: acceptance criterion {key} was weakened")
        if screen.get("status") in {"verified", "regression-locked"}:
            kinds = {evidence.get("kind") for evidence in screen.get("evidence", [])}
            missing = sorted(REQUIRED_EVIDENCE_KINDS - kinds)
            if missing:
                errors.append(f"{screen_id}: marked {screen.get('status')} without evidence kinds {missing}")
    return errors


def main() -> int:
    errors = lint_dependencies() + lint_design_token_centralization() + lint_registry()
    if errors:
        for error in errors:
            print(f"architecture-lint: {error}", file=sys.stderr)
        return 1
    print("architecture-lint: passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
