"""Render captured Desk DOM structure as deterministic nested Slint."""

from __future__ import annotations

import copy
import hashlib
import json
import re
from pathlib import Path

from spec import STATES, THEMES

MAX_NODES = 170


def slint_string(value: str) -> str:
    return json.dumps("".join(char for char in value if char.isprintable()), ensure_ascii=False)


def length(value: float | int | None) -> str:
    pixels = f"{(value or 0):.3f}".rstrip("0").rstrip(".")
    return pixels + "px"


def color_literal(value: str) -> str:
    return value


def number(value) -> float:
    try:
        parsed = float(value)
    except (TypeError, ValueError):
        return 0
    return round(parsed, 3) or 0


def native_font(name: str) -> str:
    return {"InterVariable": "Inter", "system-ui": "", "-apple-system": ""}.get(name, name)


def shadow(css: str) -> tuple[str, float, float, float, float]:
    first = re.match(r"^(rgba?\([^)]+\)) (-?[\d.]+px) (-?[\d.]+px) ([\d.]+px)(?: (-?[\d.]+px))?(?=,|$)", css or "")
    if not first:
        return "#00000000", 0, 0, 0, 0
    paint, x, y, blur, spread = first.groups()
    rgba = re.fullmatch(r"rgba\(([^)]+)\)", paint)
    if rgba:
        red, green, blue, alpha = (float(part.strip()) for part in rgba[1].split(","))
        paint = "#" + "".join(f"{round(max(0, min(255, part))):02x}" for part in (red, green, blue, alpha * 255))
    elif re.fullmatch(r"rgb\(([^)]+)\)", paint):
        red, green, blue = (float(part.strip()) for part in paint[4:-1].split(","))
        paint = "#" + "".join(f"{round(max(0, min(255, part))):02x}" for part in (red, green, blue))
    else:
        paint = "#00000000"
    def px(value):
        return float(value[:-2]) if value.endswith("px") else 0
    return paint, px(x), px(y), px(blur), px(spread or "0px")


def node_count(node: dict) -> int:
    return 1 + sum(node_count(child) for child in node.get("children", []))


def prune(node: dict, budget: list[int], depth: int = 0) -> dict | None:
    if budget[0] <= 0 or depth > 12:
        return None
    rect = node.get("rect") or [0, 0, 0, 0]
    budget[0] -= 1
    result = node.copy()
    result["children"] = []
    for child in node.get("children", []):
        built = prune(child, budget, depth + 1)
        if built is not None:
            result["children"].append(built)
    if (rect[2] < 0.25 or rect[3] < 0.25) and not result["children"] and not result.get("text") and not result.get("icon"):
        return None
    return result


def annotate(node: dict, key: tuple[str, str], path: tuple[int, ...] = ()) -> None:
    node["_path"] = path
    node["_presence"] = {key}
    node["_variants"] = {key: node}
    for index, child in enumerate(node.get("children", [])):
        annotate(child, key, (*path, index))


def copy_for_variant(node: dict, key: tuple[str, str], path: tuple[int, ...] = ()) -> dict:
    result = node.copy()
    result["_path"] = path
    result["_presence"] = {key}
    result["_variants"] = {key: result}
    result["children"] = [
        copy_for_variant(child, key, (*path, index)) for index, child in enumerate(node.get("children", []))
    ]
    return result


def node_similarity(left: dict, right: dict) -> float:
    if left.get("tag") != right.get("tag"):
        return -1
    score = 0
    if left.get("className") == right.get("className"):
        score += 8
    elif left.get("className") and right.get("className"):
        left_classes = set(left["className"].split())
        right_classes = set(right["className"].split())
        score += 3 * len(left_classes & right_classes)
    lr = left.get("rect") or [0, 0, 0, 0]
    rr = right.get("rect") or [0, 0, 0, 0]
    distance = abs(lr[0] - rr[0]) + abs(lr[1] - rr[1])
    size = abs(lr[2] - rr[2]) + abs(lr[3] - rr[3])
    if distance < 2 and size < 2:
        score += 8
    elif distance < 8 and size < 8:
        score += 4
    elif distance > 30 or size > 20:
        return -1
    if left.get("text") and left.get("text") == right.get("text"):
        score += 4
    return score


def merge_node(base: dict, variant: dict, key: tuple[str, str]) -> None:
    base["_presence"].add(key)
    base["_variants"][key] = variant
    used = set()
    for index, variable_child in enumerate(variant.get("children", [])):
        best_index = None
        best_score = -1
        for candidate_index, candidate in enumerate(base.get("children", [])):
            if candidate_index in used:
                continue
            score = node_similarity(candidate, variable_child)
            if score < 0:
                continue
            if candidate_index == index:
                score += 2
            if score > best_score:
                best_index, best_score = candidate_index, score
        if best_index is not None and best_score >= 3:
            used.add(best_index)
            merge_node(base["children"][best_index], variable_child, key)
        else:
            insertion = copy_for_variant(variable_child, key, (*base["_path"], len(base["children"])))
            base.setdefault("children", []).append(insertion)


def visually_significant(node: dict) -> bool:
    box = node.get("box") or {}
    if node.get("text") or node.get("icon"):
        return True
    if box.get("background") not in (None, "#00000000"):
        return True
    if any((side or [0])[0] for side in box.get("border", [])):
        return True
    if box.get("shadow") not in (None, "none"):
        return True
    if number(box.get("opacity", 1)) < 1:
        return True
    if box.get("display") in ("flex", "grid"):
        return True
    if any(value in ("hidden", "clip") for value in box.get("overflow", [])):
        return True
    return node.get("tag") in ("input", "select", "textarea", "button", "svg", "img")


def compact_node(node: dict, root: bool = False) -> dict | None:
    children = []
    for child in node.get("children", []):
        compacted = compact_node(child)
        if compacted is not None:
            children.append(compacted)
    node["children"] = children
    if root or visually_significant(node) or children or node.get("text") or node.get("icon"):
        return node
    return None


def update_paths(node: dict, path: tuple[int, ...] = ()) -> None:
    node["_path"] = path
    for index, child in enumerate(node.get("children", [])):
        update_paths(child, (*path, index))


def prepare_tree(samples: dict[tuple[str, str], dict]) -> tuple[dict | None, list[tuple[str, str]]]:
    keys = [(theme, state) for theme in THEMES for state in STATES if (theme, state) in samples]
    if not keys:
        return None, []
    preferred = ("light", "default") if ("light", "default") in samples else keys[0]
    base = copy.deepcopy(samples[preferred])
    annotate(base, preferred)
    for key in keys:
        if key != preferred:
            merge_node(base, samples[key], key)
    compacted = compact_node(base, True) or base
    update_paths(compacted)
    return compacted, keys


def value_expression(node: dict, keys: list[tuple[str, str]], getter, formatter, default=None):
    values = {}
    fallback = default
    for theme in THEMES:
        key = (theme, "default")
        if key in node["_variants"]:
            fallback = getter(node["_variants"][key])
            break
    if fallback is None:
        first = next(iter(node["_variants"].values()))
        fallback = getter(first)
    for key in keys:
        theme, _state = key
        variant = node["_variants"].get(key) or node["_variants"].get((theme, "default")) or next(iter(node["_variants"].values()))
        values[key] = getter(variant)
    if fallback is None:
        fallback = values[keys[0]] if keys else default
    if all(value == fallback for value in values.values()):
        return formatter(fallback)

    def branch(theme: str) -> str:
        base_value = values.get((theme, "default"), fallback)
        expr = formatter(base_value)
        for state in reversed(STATES):
            if state == "default":
                continue
            key = (theme, state)
            if key not in values:
                continue
            value = values[key]
            if value != base_value:
                expr = f'(root.state == "{state}" ? {formatter(value)} : {expr})'
        return expr

    light = branch("light")
    dark = branch("dark")
    light_values = {state: values.get(("light", state), fallback) for state in STATES if ("light", state) in values}
    dark_values = {state: values.get(("dark", state), fallback) for state in STATES if ("dark", state) in values}
    if light_values == dark_values:
        return light
    return f"(root.dark ? {dark} : {light})"


def presence_expression(node: dict, keys: list[tuple[str, str]]) -> str | None:
    presence = node.get("_presence", set())
    if not presence or all(key in presence for key in keys):
        return None
    by_theme = {theme: sorted(state for item_theme, state in presence if item_theme == theme) for theme in THEMES}
    light_states, dark_states = by_theme["light"], by_theme["dark"]
    if light_states == dark_states:
        if not light_states:
            return "false"
        if len(light_states) == 1:
            return f'root.state == "{light_states[0]}"'
        return " || ".join(f'root.state == "{state}"' for state in light_states)
    parts = []
    for theme, states, inverse in (("light", light_states, "!root.dark"), ("dark", dark_states, "root.dark")):
        if not states:
            continue
        state_expr = " || ".join(f'root.state == "{state}"' for state in states)
        if len(states) > 1:
            state_expr = "(" + state_expr + ")"
        parts.append(f"({inverse} && {state_expr})")
    return " || ".join(parts) if parts else "false"


def display_layout(node: dict) -> str | None:
    box = node.get("box") or {}
    display = box.get("display", "")
    if not node.get("children"):
        return None
    if display in ("flex", "inline-flex"):
        direction = (box.get("flex") or {}).get("direction", "row")
        return "horizontal" if direction.startswith("row") else "vertical"
    if display in ("grid", "inline-grid"):
        return "grid"
    return None


def alignment(value: str, cross: bool = False) -> str:
    mapping = {
        "normal": "stretch" if cross else "start", "stretch": "stretch",
        "start": "start", "flex-start": "start", "self-start": "start",
        "end": "end", "flex-end": "end", "self-end": "end",
        "center": "center", "baseline": "start",
        "space-between": "space-between", "space-around": "space-around", "space-evenly": "space-evenly",
    }
    return mapping.get((value or "").split()[0], "stretch" if cross else "start")


def layout_insets(node: dict) -> list[float]:
    box = node.get("box") or {}
    padding = box.get("padding") or [0, 0, 0, 0]
    borders = box.get("border") or [[0, "none", "#00000000"]] * 4
    return [number(padding[index]) + number((borders[index] or [0])[0]) for index in range(4)]


def layout_properties(node: dict, kind: str, indent: str) -> list[str]:
    flex = (node.get("box") or {}).get("flex") or {}
    padding = layout_insets(node)
    gap = flex.get("gap") or [0, 0]
    lines = [
        f"{indent}x: 0px;", f"{indent}y: 0px;",
        f"{indent}width: parent.width;", f"{indent}height: parent.height;",
        f"{indent}padding-top: {length(padding[0])};", f"{indent}padding-right: {length(padding[1])};",
        f"{indent}padding-bottom: {length(padding[2])};", f"{indent}padding-left: {length(padding[3])};",
    ]
    if kind in ("horizontal", "vertical"):
        spacing = gap[1] if kind == "horizontal" else gap[0]
        if isinstance(spacing, (int, float)) and spacing:
            lines.append(f"{indent}spacing: {length(spacing)};")
        lines.append(f"{indent}alignment: {alignment(flex.get('justify'))};")
        lines.append(f"{indent}cross-axis-alignment: {alignment(flex.get('alignItems'), True)};")
    else:
        row_gap, column_gap = gap
        if isinstance(column_gap, (int, float)) and column_gap:
            lines.append(f"{indent}spacing-horizontal: {length(column_gap)};")
        if isinstance(row_gap, (int, float)) and row_gap:
            lines.append(f"{indent}spacing-vertical: {length(row_gap)};")
    return lines


def radius_values(box: dict) -> list[float]:
    return [min(corner) if isinstance(corner, list) else number(corner) for corner in box.get("radius", [[0, 0]] * 4)]


def border_parts(node: dict, keys: list[tuple[str, str]]) -> tuple[list[float], list[str], list[str]]:
    def width_at(index):
        return lambda variant: number((variant.get("box") or {}).get("border", [[0, "none", "#00000000"]] * 4)[index][0])
    def color_at(index):
        return lambda variant: ((variant.get("box") or {}).get("border", [[0, "none", "#00000000"]] * 4)[index][2])
    widths = [number((node.get("box") or {}).get("border", [[0, "none", "#00000000"]] * 4)[index][0]) for index in range(4)]
    colors = [((node.get("box") or {}).get("border", [[0, "none", "#00000000"]] * 4)[index][2]) for index in range(4)]
    width_exprs = [value_expression(node, keys, width_at(index), length, widths[index]) for index in range(4)]
    color_exprs = [value_expression(node, keys, color_at(index), color_literal, colors[index]) for index in range(4)]
    return widths, width_exprs, color_exprs


def border_strips(node: dict, keys: list[tuple[str, str]], indent: str, bottom_rule: str | None = None) -> list[str]:
    widths, width_exprs, color_exprs = border_parts(node, keys)
    if not any(widths) and all(expr in ("0px", "0.0px") for expr in width_exprs):
        return []
    # Slint has one border width. Uniform borders use the native border; side
    # strips preserve the common CSS pattern of a single bottom/top hairline.
    if widths[0] and len(set(width_exprs)) == len(set(color_exprs)) == 1:
        return []
    strips = []
    sides = (
        ("top", "x: 0px; y: 0px; width: parent.width;", width_exprs[0], color_exprs[0]),
        ("right", "y: 0px; x: parent.width - self.width; height: parent.height;", width_exprs[1], color_exprs[1]),
        ("bottom", "x: 0px; y: parent.height - self.height; width: parent.width;", width_exprs[2], color_exprs[2]),
        ("left", "x: 0px; y: 0px; height: parent.height;", width_exprs[3], color_exprs[3]),
    )
    for name, geometry, width_expr, color_expr in sides:
        if width_expr == "0px":
            continue
        if name == "bottom" and bottom_rule:
            width_expr = f"({bottom_rule} ? {width_expr} : 0px)"
        strips += [
            f"{indent}Rectangle {{",
            f"{indent}    {geometry}",
            f"{indent}    {'height' if 'width: parent' in geometry else 'width'}: max(0px, {width_expr});",
            f"{indent}    background: {color_expr};",
            f"{indent}}}",
        ]
    return strips


def first_font(box: dict) -> str:
    fonts = box.get("font") or ["Inter"]
    return native_font(fonts[0] if fonts else "Inter")


def line_height_factor(box: dict) -> float:
    measured = box.get("lineHeight")
    font_size = box.get("fontSize") or 14
    if not measured:
        return 1
    return round(max(0.5, min(2, measured / (font_size * 1.2))), 3)


def asset_for_node(node: dict, assets: dict[str, str]) -> str | None:
    icon = node.get("icon") or {}
    svg = icon.get("svg")
    if not svg:
        return None
    digest = hashlib.sha256(svg.encode("utf-8")).hexdigest()[:16]
    filename = f"icon-{digest}.svg"
    assets[filename] = svg
    return filename


def scaled_dimension(value: float, total: float, dim: str) -> str:
    """Position or size as a fraction of the containing surface dimension."""
    if not total or total <= 0:
        return length(value)
    fraction = round(value / total, 4)
    if fraction == 0:
        return "0px"
    if abs(fraction - 1) < 0.0005:
        return f"parent.{dim}"
    return f"parent.{dim} * {fraction:g}"


def is_label_node(node: dict) -> bool:
    return node.get("tag") == "label" or "control-label" in set((node.get("className") or "").split())


def first_display_text(node: dict) -> dict | None:
    if (node.get("text") or "").strip() and not is_label_node(node)             and node.get("tag") not in ("input", "textarea", "select"):
        return node
    for child in node.get("children", []):
        found = first_display_text(child)
        if found is not None:
            return found
    return None


def label_bottom(node: dict) -> float:
    bottom = 0.0
    if is_label_node(node):
        rect = node.get("rect") or [0, 0, 0, 0]
        bottom = max(bottom, number(rect[1]) + number(rect[3]))
    for child in node.get("children", []):
        bottom = max(bottom, label_bottom(child))
    return bottom


def node_at_path(tree: dict, path: tuple[int, ...]) -> dict | None:
    node = tree
    for index in path:
        children = node.get("children", [])
        if index >= len(children):
            return None
        node = children[index]
    return node


def unstacked_shift_target(tree: dict, input_path: tuple[int, ...]) -> tuple[tuple[int, ...], float] | None:
    """Topmost input ancestor below the captured label row, and its lift distance."""
    threshold = label_bottom(tree)
    if threshold <= 0:
        return None
    root_rect = tree.get("rect") or [0, 0, 0, 0]
    for depth in range(1, len(input_path) + 1):
        prefix = input_path[:depth]
        node = node_at_path(tree, prefix)
        if node is None:
            return None
        rect = node.get("rect") or [0, 0, 0, 0]
        if number(rect[1]) >= threshold and number(rect[1]) > number(root_rect[1]):
            return prefix, number(rect[1]) - number(root_rect[1])
    return None


def render_text(node: dict, keys: list[tuple[str, str]], indent: str, bind_text: bool) -> list[str]:
    text = node.get("text") or ""
    classes = set((node.get("className") or "").split())
    if classes & {"visually-hidden", "sr-only", "screen-reader-only"}:
        return []
    if node.get("tag") in ("input", "textarea", "select") and not bind_text:
        return []
    if not text and not bind_text:
        return []
    box = node.get("box") or {}
    rect = node.get("rect") or [0, 0, 0, 0]
    text_rect = node.get("textRect") or [
        rect[0] + (box.get("padding") or [0, 0, 0, 0])[3], rect[1] + (box.get("padding") or [0, 0, 0, 0])[0],
        max(1, rect[2] - (box.get("padding") or [0, 0, 0, 0])[1] - (box.get("padding") or [0, 0, 0, 0])[3]),
        max(1, box.get("lineHeight") or box.get("fontSize") or 14),
    ]
    x = number(text_rect[0] - rect[0])
    y = number(text_rect[1] - rect[1])
    height = max(1, number(text_rect[3]))
    node_width = number(rect[2])
    node_height = number(rect[3])
    x_expr = scaled_dimension(x, node_width, "width")
    y_expr = scaled_dimension(y, node_height, "height")
    # An inline range already locates the visible glyph run. Let the renderer
    # place it on one line even when its glyph advances are slightly wider.
    single_line = node.get("textRect") and height < (box.get("fontSize") or 14) * 1.6
    width = max(1, number(text_rect[2]))
    font_size = value_expression(
        node, keys, lambda variant: number((variant.get("box") or {}).get("fontSize")) or 14,
        length, number(box.get("fontSize")) or 14,
    )
    letter_spacing = value_expression(
        node, keys, lambda variant: number((variant.get("box") or {}).get("letterSpacing")),
        length, number(box.get("letterSpacing")),
    )
    color_expression = value_expression(
        node, keys, lambda variant: (variant.get("box") or {}).get("foreground", "#000000"),
        color_literal, box.get("foreground", "#000000"),
    )
    weight = number(box.get("fontWeight")) or 400
    family = first_font(box)
    alignment_name = {"start": "left", "end": "right"}.get(box.get("align"), box.get("align", "left"))
    if alignment_name not in ("left", "right", "center"):
        alignment_name = "left"
    if single_line:
        alignment_name = "left"
    wrap = "no-wrap" if single_line or box.get("whiteSpace") in ("nowrap", "pre") else "word-wrap"
    overflow = "elide" if box.get("textOverflow") == "ellipsis" else "clip"
    content = slint_string(text)
    label_node = is_label_node(node)
    if bind_text:
        content = "root.text"
    elif label_node:
        content = "root.label"
    width_expr = scaled_dimension(width, node_width, "width")
    lines = [
        f"{indent}Text {{",
        f"{indent}    x: ({x_expr}) + root.adjustment.left;",
        f"{indent}    y: ({y_expr}) + root.adjustment.top;",
        f"{indent}    width: {'max(self.preferred-width, ' + width_expr + ')' if single_line else width_expr};",
        f"{indent}    height: max(1px, {scaled_dimension(height, node_height, 'height')});",
        f"{indent}    text: {content};",
        f"{indent}    color: {color_expression};",
    ]
    if label_node:
        lines.append(f'{indent}    visible: root.label != "";')
    if family:
        lines.append(f"{indent}    font-family: {slint_string(family)};")
    lines += [
        f"{indent}    font-size: max(1px, ({font_size}) + root.adjustment.font-size);",
        f"{indent}    font-weight: {int(weight)};",
        f"{indent}    letter-spacing: ({letter_spacing}) + root.adjustment.letter-spacing;",
        f"{indent}    line-height-factor: max(0.5, {line_height_factor(box)} + root.adjustment.line-height);",
        f"{indent}    horizontal-alignment: {alignment_name};",
        f"{indent}    vertical-alignment: center;",
        f"{indent}    wrap: {wrap};",
        f"{indent}    overflow: {overflow};",
        f"{indent}    accessible-role: none;",
        f"{indent}}}",
    ]
    return lines


def render_icon(node: dict, keys: list[tuple[str, str]], assets: dict[str, str], indent: str) -> list[str]:
    filename = asset_for_node(node, assets)
    if not filename:
        return []
    color_expression = value_expression(
        node, keys, lambda variant: (variant.get("box") or {}).get("foreground", "#000000"),
        color_literal, (node.get("box") or {}).get("foreground", "#000000"),
    )
    lines = [
        f"{indent}Image {{",
        f"{indent}    x: root.adjustment.icon-x;",
        f"{indent}    y: root.adjustment.icon-y;",
        f"{indent}    width: max(0px, parent.width + root.adjustment.icon-size);",
        f"{indent}    height: max(0px, parent.height + root.adjustment.icon-size);",
        f"{indent}    source: @image-url(\"oracle-icons/{filename}\");",
    ]
    if (node.get("icon") or {}).get("usesCurrentColor"):
        lines.append(f"{indent}    colorize: {color_expression};")
    lines.append(f"{indent}}}")
    return lines


def render_node(node: dict, keys: list[tuple[str, str]], assets: dict[str, str], indent: str,
                parent_rect: list[float], bind_path: tuple[int, ...] | None, *,
                is_root: bool = False, paint_only: bool = False, bottom_rule: str | None = None,
                parent_size: tuple[float, float] = (0, 0),
                unstacked: tuple[tuple[int, ...], float] | None = None) -> list[str]:
    rect = node.get("rect") or [0, 0, 0, 0]
    x = number(rect[0] - parent_rect[0])
    y = number(rect[1] - parent_rect[1])
    width = max(0.25, number(rect[2]))
    height = max(0.25, number(rect[3]))
    parent_width, parent_height = parent_size
    box = node.get("box") or {}
    x_out = scaled_dimension(x, parent_width, "width")
    y_out = scaled_dimension(y, parent_height, "height")
    if unstacked and node.get("_path") == unstacked[0]:
        y_out = f'(root.label == "" ? 0px : {y_out})'
    width_out = "parent.width" if is_root else scaled_dimension(width, parent_width, "width")
    height_out = "parent.height" if is_root else scaled_dimension(height, parent_height, "height")
    lines = [f"{indent}Rectangle {{"]
    lines += [
        f"{indent}    x: {x_out};", f"{indent}    y: {y_out};",
        f"{indent}    width: {width_out};",
        f"{indent}    height: {height_out};",
    ]
    own_size = (number(rect[2]), number(rect[3]))
    visible = presence_expression(node, keys)
    if visible:
        lines.append(f"{indent}    visible: {visible};")
    background = value_expression(
        node, keys, lambda variant: (variant.get("box") or {}).get("background", "#00000000"),
        color_literal, box.get("background", "#00000000"),
    )
    lines.append(f"{indent}    background: {background};")
    radii = radius_values(box)
    radius_names = ("border-top-left-radius", "border-top-right-radius", "border-bottom-right-radius", "border-bottom-left-radius")
    for name, radius in zip(radius_names, radii, strict=True):
        if radius:
            lines.append(f"{indent}    {name}: max(0px, {length(radius)} + root.adjustment.radius);")
    widths, width_exprs, color_exprs = border_parts(node, keys)
    if widths[0] and len(set(width_exprs)) == len(set(color_exprs)) == 1:
        lines.append(f"{indent}    border-width: max(0px, ({width_exprs[0]}) + root.adjustment.stroke-width);")
        lines.append(f"{indent}    border-color: {color_exprs[0]};")
    shadow_values = shadow(box.get("shadow"))
    shadow_color = value_expression(
        node, keys, lambda variant: shadow((variant.get("box") or {}).get("shadow"))[0],
        color_literal, shadow_values[0],
    )
    shadow_parts = [
        value_expression(
            node, keys, lambda variant, index=index: shadow((variant.get("box") or {}).get("shadow"))[index],
            length, shadow_values[index],
        )
        for index in range(1, 5)
    ]
    if shadow_values[0] != "#00000000" or "root.state" in shadow_color:
        lines += [
            f"{indent}    drop-shadow-color: {shadow_color};",
            f"{indent}    drop-shadow-offset-x: {shadow_parts[0]};",
            f"{indent}    drop-shadow-offset-y: {shadow_parts[1]};",
            f"{indent}    drop-shadow-blur: {shadow_parts[2]};",
            f"{indent}    drop-shadow-spread: {shadow_parts[3]};",
        ]
    opacity = value_expression(
        node, keys, lambda variant: number((variant.get("box") or {}).get("opacity", 1)),
        lambda value: f"{value:g}", number(box.get("opacity", 1)),
    )
    if opacity != "1":
        lines.append(f"{indent}    opacity: {opacity};")
    overflow = box.get("overflow") or ["visible", "visible"]
    if not paint_only and (is_root or any(value in ("hidden", "clip") for value in overflow)):
        lines.append(f"{indent}    clip: true;")
    lines.extend(border_strips(node, keys, indent + "    ", bottom_rule))
    if paint_only:
        return [*lines, f"{indent}}}"]
    bind_text = bind_path is not None and node.get("_path") == bind_path
    lines.extend(render_text(node, keys, indent + "    ", bind_text))
    lines.extend(render_icon(node, keys, assets, indent + "    "))

    children = node.get("children", [])
    layout_kind = display_layout(node)
    if children and layout_kind:
        layout_name = {"horizontal": "HorizontalLayout", "vertical": "VerticalLayout", "grid": "GridLayout"}[layout_kind]
        lines.append(f"{indent}    {layout_name} {{")
        lines.extend(layout_properties(node, layout_kind, indent + "        "))
        lines += [
            f"{indent}        Rectangle {{",
            f"{indent}            background: #00000000;",
        ]
        padding = layout_insets(node)
        lines += [
            f"{indent}            width: max(0px, parent.width - {length(padding[1] + padding[3])});",
            f"{indent}            height: max(0px, parent.height - {length(padding[0] + padding[2])});",
        ]
        content_origin = [
            rect[0] + padding[3], rect[1] + padding[0],
        ]
        content_size = (
            max(0.0, number(rect[2]) - padding[1] - padding[3]),
            max(0.0, number(rect[3]) - padding[0] - padding[2]),
        )
        for child in children:
            lines.extend(render_node(child, keys, assets, indent + "            ", content_origin, bind_path,
                                     parent_size=content_size, unstacked=unstacked))
        lines.append(f"{indent}        }}")
        lines.append(f"{indent}    }}")
    else:
        for child in children:
            lines.extend(render_node(child, keys, assets, indent + "    ", rect, bind_path,
                                     parent_size=own_size, unstacked=unstacked))
    lines.append(f"{indent}}}")
    return lines


def first_input(node: dict) -> dict | None:
    if node.get("tag") in ("input", "textarea", "select") or (
        "like-disabled-input" in node.get("className", "").split()
    ):
        return node
    for child in node.get("children", []):
        found = first_input(child)
        if found is not None:
            return found
    return None


def bound_text_node(node: dict | None) -> dict | None:
    if node is None:
        return None
    input_node = first_input(node)
    return input_node if input_node is not None else first_display_text(node)


def live_surfaces(specs: dict) -> str:
    """Emit structural paint with live content and sizing supplied by callers."""
    surfaces = {
        "DeskListRowPaint": ("list-row", False),
        "DeskListHeaderPaint": ("list-header", False),
        "DeskTreeRowPaint": ("tree-row", False),
        "DeskPageHeadPaint": ("page-head", False),
        "DeskSectionRule": ("section-break", False),
        "DeskLineInputPaint": ("data", True),
        "DeskTextAreaPaint": ("small-text", True),
        "DeskReadOnlyPaint": ("read-only", True),
    }
    lines = ['import { DeskAdjustment } from "desk_tokens.slint";', ""]
    for name, (kind, input_only) in surfaces.items():
        samples = {}
        for theme in THEMES:
            for state, sample in specs[theme]["components"].get(kind, {}).items():
                node = sample.get("structure")
                if node and input_only:
                    node = first_input(node)
                if node:
                    samples[(theme, state)] = {**node, "children": [], "text": "", "icon": None}
        tree, keys = prepare_tree(samples)
        if tree is None:
            continue
        tree["rect"] = [0, 0, *tree["rect"][2:]]
        is_page_head = kind == "page-head"
        lines += [
            f"export component {name} inherits Rectangle {{",
            "    in property <bool> dark;",
            '    in property <string> state: "default";',
            "    in property <DeskAdjustment> adjustment;",
            *(["    in property <bool> show-bottom-rule: true;"] if is_page_head else []),
            *render_node(tree, keys, {}, "    ", [0, 0], None, is_root=True, paint_only=True,
                         bottom_rule="root.show-bottom-rule" if is_page_head else None),
            "    @children",
            "}", "",
        ]
    return "\n".join(lines)


def component_name(kind: str) -> str:
    return "DeskStructure" + "".join(part.capitalize() for part in kind.split("-"))


def structural_kinds(inventory_fields, inventory_chrome) -> tuple[str, ...]:
    # Buttons and checkboxes rely on dynamic labels and browser pseudo-element
    # chrome. Their pass-3 interactive renderers are already structurally
    # faithful, so keep those implementations instead of freezing a captured
    # label or losing native checkbox tick geometry.
    simple = {"primary-button", "secondary-button", "ghost-button", "field-button", "check"}
    return tuple(kind for kind in dict.fromkeys((*inventory_chrome, *inventory_fields)) if kind not in simple)


def structure_components(specs: dict, inventory_fields, inventory_chrome) -> tuple[str, dict[str, str], tuple[str, ...]]:
    kinds = structural_kinds(inventory_fields, inventory_chrome)
    parts = [
        'import { DeskAdjustment } from "desk_tokens.slint";',
        "",
        "export global DeskStructureCatalog {",
        "    public pure function has(kind: string) -> bool {",
        "        return false;",
    ]
    components = []
    assets: dict[str, str] = {}
    usable = []
    semantics = [
        "    in property <string> label;",
        "    in property <string> accessible-name;",
        "    in property <AccessibleRole> semantic-role: none;",
    ]
    for kind in kinds:
        samples = {}
        for theme in THEMES:
            for state, sample in (specs.get(theme, {}).get("components", {}).get(kind, {}) or {}).items():
                if sample.get("structure"):
                    budget = [MAX_NODES]
                    tree = prune(sample["structure"], budget)
                    if tree is not None:
                        samples[(theme, state)] = tree
        tree, keys = prepare_tree(samples)
        if tree is None:
            continue
        usable.append(kind)
        input_node = first_input(tree)
        bound = bound_text_node(tree)
        bind_path = bound["_path"] if bound is not None else None
        shift = unstacked_shift_target(tree, input_node["_path"]) if input_node is not None else None
        lines = [
            f"export component {component_name(kind)} inherits Rectangle {{",
            "    in property <bool> dark: false;",
            "    in property <string> state: \"default\";",
            "    in property <string> text;",
            "    in property <DeskAdjustment> adjustment;",
            *semantics,
            "    accessible-role: semantic-role;",
            '    accessible-label: accessible-name != "" ? accessible-name : label;',
        ]
        # The root node is the captured component itself. Render it as a child
        # rectangle occupying the full component surface so inheriting callers
        # can control the outer geometry.
        root_rect = tree.get("rect") or [0, 0, 1, 1]
        root_copy = {**tree, "rect": [0, 0, root_rect[2], root_rect[3]]}
        lines.extend(render_node(root_copy, keys, assets, "    ", [0, 0], bind_path, is_root=True,
                                 parent_size=(number(root_rect[2]), number(root_rect[3])),
                                 unstacked=shift))
        lines.append("}")
        components.append("\n".join(lines))
    if usable:
        parts[-1] = "        return " + " || ".join(f'kind == "{kind}"' for kind in usable) + ";"
    parts += ["    }", "}", ""]
    cases = [
        "export component DeskOracleStructure inherits Rectangle {",
        "    in property <string> kind;",
        "    in property <bool> dark: false;",
        "    in property <string> state: \"default\";",
        "    in property <string> text;",
        "    in property <DeskAdjustment> adjustment;",
        *semantics,
    ]
    for kind in usable:
        cases += [
            f'    if root.kind == "{kind}": {component_name(kind)} {{',
            "        width: parent.width;", "        height: parent.height;",
            "        dark: root.dark;", "        state: root.state;", "        text: root.text;",
            "        label: root.label;", "        accessible-name: root.accessible-name;",
            "        semantic-role: root.semantic-role;",
            "        adjustment: root.adjustment;",
            "    }",
        ]
    cases.append("}")
    return "\n".join([*parts, *components, "", *cases, ""]), assets, tuple(usable)


def write_icon_assets(output_dir: Path, assets: dict[str, str]) -> None:
    folder = output_dir / "oracle-icons"
    folder.mkdir(parents=True, exist_ok=True)
    for stale in folder.glob("icon-*.svg"):
        if stale.name not in assets:
            stale.unlink()
    for filename, svg in sorted(assets.items()):
        (folder / filename).write_text("\n".join(line.rstrip() for line in svg.splitlines()) + "\n",
                                       encoding="utf-8", newline="\n")
