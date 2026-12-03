"""Normalize computed Desk styles into versioned, credential-free specs."""

from __future__ import annotations

import argparse
import json
import math
import re
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
FRONTEND = HERE.parents[1]
THEMES = ("light", "dark")
INVENTORY = json.loads((HERE / "inventory.json").read_text(encoding="utf-8"))
STATES = tuple(INVENTORY["states"])

sys.path.insert(0, str(FRONTEND / "tools"))
from extract_design_tokens import css_color_to_hex, extract


def read_json(path: Path):
    return json.loads(path.read_text(encoding="utf-8"))


def write_json(path: Path, data: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(data, ensure_ascii=False, separators=(",", ":"), sort_keys=True) + "\n",
                    encoding="utf-8", newline="\n")


def number(value) -> float:
    parsed = float(value)
    if not math.isfinite(parsed):
        raise ValueError("non-finite computed style value")
    return round(parsed, 2) or 0


def pixels(value: str) -> float | None:
    if value in ("normal", "auto"):
        return None
    if value == "0":
        return 0
    if not value.endswith("px"):
        raise ValueError(f"expected computed CSS pixels, received {value!r}")
    return number(value[:-2])


def _oklch_token(value: str) -> float:
    value = value.strip()
    if value == "none":
        return 0
    if value.endswith("%"):
        return float(value[:-1]) / 100
    if value.endswith("deg"):
        return float(value[:-3])
    return float(value)


def _srgb_channel(value: float) -> float:
    value = max(0, min(1, value))
    encoded = 12.92 * value if value <= 0.0031308 else 1.055 * (value ** (1 / 2.4)) - 0.055
    return round(max(0, min(255, encoded * 255)))


def oklch_to_hex(lightness: float, chroma: float, hue: float, alpha: float = 1) -> str:
    radians = math.radians(hue)
    a = chroma * math.cos(radians)
    b = chroma * math.sin(radians)
    l_ = lightness + 0.3963377774 * a + 0.2158037573 * b
    m_ = lightness - 0.1055613458 * a - 0.0638541729 * b
    s_ = lightness - 0.0894841775 * a - 1.2914855480 * b
    l, m, s = l_ ** 3, m_ ** 3, s_ ** 3
    red = +4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s
    green = -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s
    blue = -0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s
    channels = [_srgb_channel(red), _srgb_channel(green), _srgb_channel(blue)]
    if alpha < 1:
        channels.append(round(max(0, min(255, alpha * 255))))
    return "#" + "".join(f"{channel:02x}" for channel in channels)


def oklch(value: str) -> str | None:
    match = re.fullmatch(r"oklch\(([^)]+)\)", value)
    if not match:
        return None
    body, slash, alpha_text = match[1].partition("/")
    parts = body.split()
    if len(parts) < 3:
        return None
    alpha = _oklch_token(alpha_text) if slash else 1
    return oklch_to_hex(_oklch_token(parts[0]), _oklch_token(parts[1]), _oklch_token(parts[2]), alpha)


def css_srgb(value: str) -> str | None:
    match = re.fullmatch(r"color\(srgb\s+([^)]+)\)", value)
    if not match:
        return None
    body, slash, alpha_text = match[1].partition("/")
    parts = body.split()
    if len(parts) < 3:
        return None
    channels = []
    for part in parts[:3]:
        channels.append(round((float(part[:-1]) / 100 if part.endswith("%") else float(part)) * 255))
    if slash:
        alpha = float(alpha_text.strip().removesuffix("%")) / (100 if alpha_text.strip().endswith("%") else 1)
        channels.append(round(max(0, min(255, alpha * 255))))
    return "#" + "".join(f"{max(0, min(255, channel)):02x}" for channel in channels)


def color(value: str) -> str:
    if value == "transparent":
        return "#00000000"
    rgba = re.fullmatch(r"rgba\(([^)]+)\)", value)
    if rgba:
        red, green, blue, alpha = (float(part.strip()) for part in rgba[1].split(","))
        channels = (red, green, blue, alpha * 255)
        return "#" + "".join(f"{round(max(0, min(255, part))):02x}" for part in channels)
    if re.fullmatch(r"#[0-9a-fA-F]{8}", value):
        return value.lower()
    normalized = oklch(value) or css_srgb(value) or css_color_to_hex(value)
    if normalized is None:
        raise ValueError(f"unsupported computed CSS color {value!r}")
    return normalized


def geometry(raw: dict | None) -> list | None:
    if raw is None:
        return None
    return [number(raw[key]) for key in ("x", "y", "width", "height") if key in raw]


def radius(value: str, width: float, height: float) -> list:
    parts = value.split()
    return [
        number(float(part[:-1]) * length / 100) if part.endswith("%") else pixels(part)
        for part, length in zip((parts[0], parts[-1]), (width, height), strict=True)
    ]


def normalize_box(raw: dict | None) -> dict | None:
    if raw is None:
        return None
    rect = geometry(raw["geometry"])
    width, height = rect[2:]
    outline_width, outline_style, outline_color, outline_offset = raw["outline"]
    return {
        "rect": rect, "padding": [pixels(value) for value in raw["padding"]],
        "margin": [pixels(value) for value in raw["margin"]],
        "border": [[pixels(size), style, color(paint)] for size, style, paint in
                   zip(raw["borderWidths"], raw["borderStyles"], raw["borderColors"], strict=True)],
        "radius": [radius(value, width, height) for value in raw["radii"]],
        "foreground": color(raw["color"]), "background": color(raw["background"]),
        "font": [name.strip().strip("\"'") for name in raw["fontFamily"].split(",")],
        "fontSize": pixels(raw["fontSize"]), "fontWeight": int(raw["fontWeight"]),
        "lineHeight": pixels(raw["lineHeight"]), "letterSpacing": pixels(raw["letterSpacing"]),
        "align": raw["textAlign"], "opacity": number(raw["opacity"]), "shadow": raw["boxShadow"],
        "outline": [pixels(outline_width), outline_style, color(outline_color), pixels(outline_offset)],
    }


def css_length(value: str):
    if value in ("auto", "normal", "none", "min-content", "max-content", "fit-content"):
        return None
    if value.endswith("px") or value == "0":
        return pixels(value)
    if value.endswith("%"):
        return value
    return value


def normalize_layout_box(raw: dict) -> dict:
    result = normalize_box(raw)
    result.update({
        "display": raw["display"], "position": raw["position"],
        "overflow": [raw["overflowX"], raw["overflowY"]],
        "zIndex": raw["zIndex"], "whiteSpace": raw["whiteSpace"],
        "textOverflow": raw["textOverflow"], "textTransform": raw["textTransform"],
        "verticalAlign": raw["verticalAlign"], "objectFit": raw["objectFit"],
        "size": [css_length(raw["width"]), css_length(raw["height"])],
        "minSize": [css_length(raw["minWidth"]), css_length(raw["minHeight"])],
        "maxSize": [css_length(raw["maxWidth"]), css_length(raw["maxHeight"])],
        "flex": {
            "direction": raw["flexDirection"], "wrap": raw["flexWrap"],
            "justify": raw["justifyContent"], "alignItems": raw["alignItems"],
            "alignContent": raw["alignContent"],
            "gap": [css_length(raw["rowGap"]), css_length(raw["columnGap"])],
            "grow": number(raw["flexGrow"]), "shrink": number(raw["flexShrink"]),
            "basis": css_length(raw["flexBasis"]), "alignSelf": raw["alignSelf"],
            "order": int(raw["order"]),
        },
        "grid": {
            "columns": raw["gridTemplateColumns"], "rows": raw["gridTemplateRows"],
            "column": raw["gridColumn"], "row": raw["gridRow"],
        },
    })
    return result


def normalize_structure(raw: dict | None) -> dict | None:
    if raw is None:
        return None
    icon = raw.get("icon") or {}
    return {
        "tag": raw["tag"], "className": raw.get("className", ""),
        "rect": geometry(raw["rect"]), "box": normalize_layout_box(raw["box"]),
        "text": " ".join((raw.get("text") or "").split())[:500],
        "textRect": geometry(raw.get("textRect")),
        "icon": {
            "svg": icon.get("svg"), "src": icon.get("src") or "", "alt": icon.get("alt") or "",
            "usesCurrentColor": bool(icon.get("usesCurrentColor")),
        } if icon.get("svg") or icon.get("src") or icon.get("alt") else None,
        "children": [child for child in (normalize_structure(item) for item in raw.get("children", [])) if child],
    }


def normalize_sample(raw: dict) -> dict:
    return {
        "tag": raw["kind"], "source": raw["provenance"],
        "box": normalize_box(raw["box"]), "input": normalize_box(raw["input"]),
        "label": normalize_box(raw["label"]), "inputOffset": geometry(raw["inputOffset"]),
        "labelOffset": geometry(raw.get("labelOffset")),
        "labelGap": number(raw["labelGap"]) if raw["labelGap"] is not None else None,
        "required": bool(raw["preview"].get("required")),
        "icons": [geometry(icon) for icon in raw["icons"]],
        "surfaces": [color(paint) for paint in raw["surface"] if color(paint) != "#00000000"],
        "structure": normalize_structure(raw.get("structure")),
    }


TOKEN_KEYS = (
    "--bg-color", "--card-bg", "--control-bg", "--control-bg-on-gray", "--fg-color",
    "--heading-color", "--text-color", "--text-muted", "--border-color",
    "--primary", "--primary-color", "--subtle-fg", "--disabled-text-color",
)


def normalize_theme(evidence: Path, theme: str) -> dict:
    observed = read_json(evidence / f"{theme}-samples.json")
    token_file = evidence / f"{theme}-tokens.json"
    extracted = extract([token_file])
    variables = extracted["cssVariables"]
    components = {}
    for name in (*INVENTORY["fields"].values(), *INVENTORY["chrome"]):
        states = observed.get(name, {})
        components[name] = {state: normalize_sample(states[state]) for state in STATES if state in states}
    return {
        "schema": 1, "theme": theme, "browser": "Microsoft Edge (Playwright msedge)",
        "components": components,
        "tokens": {
            "body": read_json(token_file)["tokens"]["body"],
            "css": {key: variables[key][0]["value"] for key in TOKEN_KEYS if key in variables},
        },
    }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--evidence", type=Path, required=True)
    parser.add_argument("--specs", type=Path, default=HERE / "specs")
    args = parser.parse_args()
    for theme in THEMES:
        spec = normalize_theme(args.evidence, theme)
        components = spec.pop("components")
        spec["components"] = {}
        # Keep one sample per line while retaining readable theme and component keys.
        header = json.dumps(spec, ensure_ascii=False, indent=2)[:-4] + "{\n"
        blocks = []
        for key, states in components.items():
            rows = ",\n".join(f"      {json.dumps(state)}: " +
                              json.dumps(sample, ensure_ascii=False, separators=(",", ":"), sort_keys=True)
                              for state, sample in states.items())
            blocks.append(f"    {json.dumps(key)}: " + ("{\n" + rows + "\n    }" if rows else "{}"))
        args.specs.mkdir(parents=True, exist_ok=True)
        (args.specs / f"{theme}.json").write_text(header + ",\n".join(blocks) + "\n  }\n}\n",
                                                 encoding="utf-8", newline="\n")


if __name__ == "__main__":
    main()
