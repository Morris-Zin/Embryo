#!/usr/bin/env python3
"""Architectural guardrails for the native migration workspace."""
from __future__ import annotations

import json
import re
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


def strip_global_token_blocks(text: str) -> str:
    lines = text.splitlines()
    output = []
    skipping = False
    depth = 0
    for line in lines:
        if not skipping and line.strip().startswith("export global ") and "{" in line:
            skipping = True
            depth = line.count("{") - line.count("}")
            continue
        if skipping:
            depth += line.count("{") - line.count("}")
            if depth <= 0:
                skipping = False
            continue
        output.append(line)
    return "\n".join(output)


def lint_design_token_centralization() -> list[str]:
    errors = []
    ui_dir = ROOT / "crates" / "khitmee-desktop" / "ui"
    for path in sorted(ui_dir.glob("*.slint")):
        if path.name == "theme.slint":
            continue
        text = strip_global_token_blocks(path.read_text(encoding="utf-8"))
        for line_number, line in enumerate(text.splitlines(), 1):
            if "#" in line and any(token in line for token in ("color", "background", "border", "#")):
                import re
                literals = re.findall(r"#[0-9a-fA-F]{3,8}\b", line)
                if literals:
                    errors.append(f"{path}:{line_number}: hard-coded color literal {', '.join(literals)} outside centralized design tokens")
    return errors


def lint_design_system_literal_warnings() -> list[str]:
    warnings = []
    ui_dir = ROOT / "crates" / "khitmee-desktop" / "ui"
    exempt = {"theme.slint", "design-system.slint"}
    hex_literal = re.compile(r"#[0-9a-fA-F]{3,8}\b")
    font_px_literal = re.compile(r"\bfont-size\s*:\s*[0-9]+(?:\.[0-9]+)?px\b")
    for path in sorted(ui_dir.glob("*.slint")):
        if path.name in exempt:
            continue
        for line_number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
            code = line.split("//", 1)[0]
            colors = hex_literal.findall(code)
            if colors:
                warnings.append(
                    f"{path}:{line_number}: R3.4 hard-coded color literal {', '.join(colors)} in screen file; use Theme tokens"
                )
            if font_px_literal.search(code):
                warnings.append(
                    f"{path}:{line_number}: R3.4 hard-coded font-size px literal in screen file; use Theme type-scale tokens"
                )
    return warnings


def lint_frappe_generic_architecture() -> list[str]:
    errors = []
    frappe_ui = ROOT / "crates" / "khitmee-desktop" / "ui" / "frappe.slint"
    if not frappe_ui.exists():
        return ["missing generic original-Frappe primitive file frappe.slint"]
    text = frappe_ui.read_text(encoding="utf-8")
    form_ui = frappe_ui.with_name("frappe_form.slint")
    if form_ui.exists():
        # The form renderer is allowed to live in frappe_form.slint; keep these
        # generic-architecture checks independent of which file owns a primitive.
        text += "\n" + form_ui.read_text(encoding="utf-8")
    for forbidden in ("Sales Invoice", "Stock Entry", "Khit Customer", "ACC-SINV", "MAT-STE"):
        if forbidden in text:
            errors.append(f"frappe.slint contains doctype/data-specific literal {forbidden!r}")
    for forbidden in ("row-index * 40px", "cell.row-index * 40px", "root.rows.length * 40px"):
        if forbidden in text:
            errors.append(f"frappe.slint contains obsolete detached 40px row pitch {forbidden!r}; Frappe rows use shared 41px pitch")
    for required in ("FrappeListView", "FrappeTreeView", "FrappeTreeNode", "FrappeFormView", "FrappeNavItem", "FrappeField", "FrappeChildColumn"):
        if required not in text:
            errors.append(f"frappe.slint missing reusable primitive {required}")
    if 'import "fonts/Inter-VariableFont.ttf";' not in text or not (frappe_ui.parent / "fonts" / "Inter-VariableFont.ttf").exists():
        errors.append("frappe.slint must embed the original Frappe Inter variable font; system fallback fonts invalidate visual parity")
    if "desc-height" not in text:
        errors.append("frappe.slint missing description-height geometry propagation for metadata descriptions")
    if "section-breaks" not in text or "FrappeSectionBreak" not in text:
        errors.append("frappe.slint missing original Frappe card-section border primitives")
    if "assign-icon" not in text or "attachment-icon" not in text:
        errors.append("frappe.slint missing original Frappe sidebar action icon primitives")
    if "description-blocks" not in text or "FrappeDescriptionBlock" not in text:
        errors.append("frappe.slint missing structured HTML description block primitives")
    if "child-tables" not in text or "FrappeChildTable" not in text:
        errors.append("frappe.slint missing multi-child-table primitives")
    if "height: 44px" not in text:
        errors.append("frappe.slint missing original Frappe 44px child-table row geometry")
    if "show-add-row" not in text or "show-add-multiple" not in text:
        errors.append("frappe.slint missing generic child-grid action footer primitives")
    if "show-dropdown" not in text:
        errors.append("frappe.slint missing generic Select dropdown affordance")
    if "dashboard-border-y" not in text:
        errors.append("frappe.slint missing dashboard section border geometry required by original Frappe form dashboards")
    if "custom-actions" not in text:
        errors.append("frappe.slint missing bounded custom-action primitives for interpreted declarative subsets of form JavaScript")
    if "title-prefix" not in text:
        errors.append("frappe.slint missing two-tone breadcrumb title primitives (muted doctype prefix + strong document title)")
    if 'y: parent.height - 1px; width: parent.width; height: 1px' not in text:
        errors.append("frappe.slint missing oracle nav-link.active bottom-underline tab indicator; box-bordered tabs are a regression")
    if "pill-text.preferred-width" not in text:
        errors.append("frappe.slint missing font-measured pill width; character-count pill width estimation truncates oracle-fitting labels")
    if "character-count * 6.8px" in text:
        errors.append("frappe.slint contains character-count pill width estimation; pills must hug font-measured content")
    for required in ("function column-x", "level-left-width", "right-rail-width", "row-inset", "root.row-count * 41px", "y: row.y;", "for cell in row.cells", "width-at", "natural-row-width", "right-rail-x"):
        if required not in text:
            errors.append(f"frappe.slint missing shared Frappe list flex geometry primitive {required}")
    main_rs = ROOT / "crates" / "khitmee-desktop" / "src" / "main.rs"
    main_text = main_rs.read_text(encoding="utf-8") if main_rs.exists() else ""
    for required in ("doctype_metadata", "document_list", "get_document", "frappe_list_definition", "frappe_depends_visible", "frappe_meta_is_tree", "append_frappe_tree_nodes", "is_root", "frappe_metadata_width", "frappe_boot_user_can",
        "frappe_currency_symbol_for_field",
        "frappe_parse_list_js",
        "frappe_execute_list_formatter",
        "frappe_tab_has_visible_content",
        "active_filter_count",
        "frappe_child_rows",
        "frappe_form_js_disables_form",
        "frappe_form_js_hidden_fields",
        "frappe_meta_is_tree_view", "hide_empty_read_only_fields", "set_frappe_show_add",
        "frappe_custom_action_labels", "frappe_scan_custom_actions", "set_frappe_custom_actions",
        "read_only_depends_on", "frappe_form_js_read_only_fields", "dashboard_border_y", "set_frappe_content_height",
        "append_frappe_child_table", "frappe_html_description_parts", "navigation_start", "value_text.split",
        "frappe_document_indicator", "frappe_relative_time", "link_titles", "FrappeSectionBreak", "field_read_only && is_multiline_control",
        "frappe_html_description_height", "frappe_child_table_multiple_add", "column_width",
        "frappe_split_top_level", "frappe_array_member_search", "frappe_eval_in_list", "bounded_dependency_expressions_match_declarative_frappe_semantics",
        "LEGACY_COLSIZE_TO_PX", "legacy_px"):
        if required not in main_text:
            errors.append(f"main.rs missing metadata-driven architecture hook {required}")
    if '"in_create"' in main_text and 'frappe_boot_user_can(boot.as_ref(), "in_create", &doctype)' in main_text:
        errors.append("main.rs must not use in_create for the list Add button; oracle base_list.js uses can_create only")
    if re_search := __import__("re").search(r"frappe_(?:form|list)_(?:sales_invoice|stock_entry)", main_text):
        errors.append(f"main.rs contains doctype-specific layout hook {re_search.group(0)}")
    for forbidden in ("frappe_column_layout", "first_text_x", "level_left_width = 704"):
        if forbidden in main_text:
            errors.append(f"main.rs contains detached absolute list geometry {forbidden!r}; list geometry must be computed by the shared Slint row primitives")
    proof = ROOT / "tools" / "prove_frappe_generalization.py"
    proof_text = proof.read_text(encoding="utf-8") if proof.exists() else ""
    for required in ("tree_ancestor_chain", "is_tree_meta", "treeShellPresent", "backToTreeRestoresNode", "port = free_port()", "allowed_identifiers" if False else "root_identifiers", "includes", "indexOf"):
        if required not in proof_text:
            errors.append(f"prove_frappe_generalization.py missing generic tree-view verification hook {required}")
    begin = main_text.find("// BEGIN GENERIC FRAPPE RENDERER")
    end = main_text.find("// END GENERIC FRAPPE RENDERER")
    if begin < 0 or end <= begin:
        errors.append("main.rs missing generic renderer sentinel boundaries")
    else:
        engine = main_text[begin:end]
        for forbidden in (
            "Sales Invoice", "Stock Entry", "Material Request", "Purchase Order", "Customer", "Supplier",
            "ACC-SINV", "MAT-STE", "MAT-MR", "PUR-ORD", "KM-BUNDLE", "KM-CUST", "KM-SUP", "Negotiation/Review",
        ):
            if forbidden in engine:
                errors.append(f"generic Frappe renderer contains fixture/doctype-specific literal {forbidden!r}")
        import re
        for conditional in re.finditer(r"if\s+[^\n]*doctype\s*==|match\s+doctype", engine):
            errors.append(f"generic Frappe renderer contains a doctype-specific branch near byte {conditional.start()}")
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


def lint_counter_invoice_totals() -> list[str]:
    counter = ROOT / "crates/khitmee-desktop/src/frappe_core/counter.rs"
    assignment = re.compile(r'\[\s*"(grand_total|rounded_total|outstanding_amount)"\s*\]\s*=(?!=)')
    # Counter edits apply the complete ERPNext preview. Keep the fixture and
    # regression-test documents free to declare the values they simulate.
    text = counter.read_text(encoding="utf-8")
    production = re.sub(r"#\[cfg\(test\)\]\nmod \w+ \{.*?^\}", "", text, flags=re.S | re.M)
    return [
        f"{counter}: apply {field} from the ERPNext invoice preview document"
        for field in assignment.findall(production)
    ]


def lint_control_contrast() -> list[str]:
    theme = ROOT / "crates/khitmee-desktop/ui/theme.slint"
    theme_body = theme.read_text(encoding="utf-8").split("export global Design", 1)[0]
    colors = dict(re.findall(r"out property <color> ([\w-]+): ([^;]+);", theme_body))
    pairs = (
        ("text-muted", "surface", 4.5),       # form and checkbox labels
        ("text-subtle", "surface", 4.5),      # helper and disabled checkbox labels
        ("text-subtle", "surface-muted", 4.5),
        ("text-subtle", "input-surface", 4.5),
        ("text", "input-surface", 4.5),
        ("on-primary", "primary", 4.5),
        ("on-primary", "primary-hover", 4.5),
        ("on-primary", "primary-active", 4.5),
        ("primary-text", "primary-soft", 4.5),
        ("control-border", "surface", 3.0),
        ("control-border", "surface-muted", 3.0),
        ("control-border", "input-surface", 3.0),
        ("checkbox-border", "surface", 3.0),
        ("checkbox-border", "input-surface", 3.0),
        ("checkbox-checked", "surface", 3.0),
        ("checkbox-mark", "checkbox-checked", 3.0),
        ("checkbox-mark", "checkbox-disabled-checked", 3.0),
        ("focus-ring", "surface", 3.0),
        ("focus-ring", "surface-muted", 3.0),
        ("focus-ring", "input-surface", 3.0),
        ("info", "info-soft", 4.5),
    )

    def luminance(token: str, dark: bool) -> float:
        value = colors[token]
        if value.startswith("dark ? "):
            dark_color, light_color = value.removeprefix("dark ? ").split(" : ")
            value = dark_color if dark else light_color
        if not value.startswith("#"):
            return luminance(value, dark)
        if not re.fullmatch(r"#[0-9a-fA-F]{6}", value):
            raise ValueError(f"{token} must resolve to an opaque RGB color")
        srgb = [int(value[i:i + 2], 16) / 255 for i in (1, 3, 5)]
        linear = [c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4 for c in srgb]
        return sum(c * weight for c, weight in zip(linear, (0.2126, 0.7152, 0.0722)))

    errors = []
    for dark in (False, True):
        mode = "dark" if dark else "light"
        for foreground, background, minimum in pairs:
            try:
                low, high = sorted((luminance(foreground, dark), luminance(background, dark)))
            except (KeyError, ValueError, RecursionError) as error:
                errors.append(f"{theme}: cannot verify {mode} contrast: {error}")
                continue
            contrast = (high + 0.05) / (low + 0.05)
            if contrast < minimum:
                errors.append(f"{theme}: {mode} {foreground} on {background} is {contrast:.2f}:1, expected {minimum}:1")
    return errors


def main() -> int:
    warnings = lint_design_system_literal_warnings()
    for warning in warnings:
        print(f"architecture-lint warning: {warning}", file=sys.stderr)
    errors = (
        lint_dependencies() + lint_design_token_centralization()
        + lint_frappe_generic_architecture() + lint_registry() + lint_counter_invoice_totals()
        + lint_control_contrast()
    )
    if errors:
        for error in errors:
            print(f"architecture-lint: {error}", file=sys.stderr)
        return 1
    print("architecture-lint: passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
