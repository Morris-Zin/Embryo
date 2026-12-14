"""Build a scratch headless Slint preview and exercise each generated component."""

from __future__ import annotations

import argparse
import os
import shutil
import subprocess
from pathlib import Path

from generate import BUTTONS, CHROME, FIELDS, GENERATED, PANELS, UI, component_name
from spec import FRONTEND, HERE
from structure_codegen import structural_kinds


def preview_source() -> str:
    chrome = (*CHROME, "field-button", *PANELS)
    controls = tuple(name for name in FIELDS if name not in chrome)
    structural = set(structural_kinds(FIELDS, CHROME))
    parts = [
        'import { DeskOracleStructure } from "generated/desk_structures.slint";',
        'import { DeskAdjustment } from "generated/desk_tokens.slint";',
        *(f'import {{ {", ".join(map(component_name, names))} }} from "generated/desk_{group}.slint";'
          for group, names in (("controls", controls), ("chrome", chrome))),
        *(f'import "fonts/Inter-{weight}.ttf";' for weight in (400, 420, 500, 600, 700)),
        "export { DeskAdjustment }",
        "export component Preview inherits Window {",
        "    in property <string> kind;",
        "    in property <string> visual-state;",
        "    in property <string> text;",
        "    in property <string> label;",
        "    in property <string> placeholder;",
        "    in property <bool> checked;",
        "    in property <bool> read-only;",
        "    in property <bool> dark;",
        "    in property <bool> structural;",
        "    in property <color> surface;",
        "    in property <DeskAdjustment> adjustment;",
        "    background: surface;",
    ]
    for name in (*controls, *chrome):
        bindings = [
            "width: parent.width;", "height: parent.height;", "dark: root.dark;",
            "visual-state: root.visual-state;", "adjustment: root.adjustment;",
            "text: root.text;",
        ]
        if name == "check":
            bindings.append("checked: root.checked;")
        elif name in controls:
            bindings += ["label: root.label;", "placeholder-text: root.placeholder;", "read-only: root.read-only;"]
        if name in BUTTONS:
            bindings.append('enabled: root.visual-state != "disabled";')
        if name == "primary-button":
            bindings += ["show-leading-icon: true;", "split: true;"]
        condition = f'root.kind == "{name}"'
        if name in structural:
            condition += " && !root.structural"
        parts.append(f"    if {condition}: {component_name(name)} {{")
        parts.extend(f"        {binding}" for binding in bindings)
        parts.append("    }")
    parts += [
        "    if root.structural: DeskOracleStructure {",
        "        width: parent.width;",
        "        height: parent.height;",
        "        kind: root.kind;",
        "        state: root.visual-state;",
        "        dark: root.dark;",
        "        text: root.text;",
        "        label: root.label;",
        "        adjustment: root.adjustment;",
        "    }",
    ]
    return "\n".join([*parts, "}", ""])


def build(scratch: Path, target: Path | None) -> Path:
    scratch.mkdir(parents=True, exist_ok=True)
    shutil.copytree(HERE / "preview", scratch, dirs_exist_ok=True)
    scratch_ui = scratch / "ui"
    shutil.copytree(GENERATED, scratch_ui / "generated", dirs_exist_ok=True)
    for folder in ("fonts", "icons"):
        shutil.copytree(UI / folder, scratch_ui / folder, dirs_exist_ok=True)
    (scratch_ui / "preview.slint").write_text(preview_source(), encoding="utf-8", newline="\n")
    if not (scratch / "Cargo.lock").exists():
        shutil.copyfile(FRONTEND / "Cargo.lock", scratch / "Cargo.lock")
    command = ["cargo", "build", "--offline", "--manifest-path", str(scratch / "Cargo.toml")]
    if os.name == "nt":
        command.insert(0, str(FRONTEND / "cargo-msvc.cmd"))
    target = target or scratch / "target"
    subprocess.run(command, cwd=FRONTEND, check=True, env={
        **os.environ, "CARGO_BUILD_JOBS": os.environ.get("CARGO_BUILD_JOBS", "2"), "CARGO_TARGET_DIR": str(target),
    })
    return target / "debug" / ("khitmee-desk-codegen-preview.exe" if os.name == "nt" else "khitmee-desk-codegen-preview")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--scratch", type=Path, required=True)
    parser.add_argument("--target", type=Path)
    args = parser.parse_args()
    print(build(args.scratch.resolve(), args.target.resolve() if args.target else None))
