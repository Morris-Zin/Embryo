#!/usr/bin/env python3
"""Merge captured ERPNext computed-style evidence into a deterministic design-token report."""
from __future__ import annotations

import argparse
import json
import re
from collections import Counter
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]


def load_json(path: Path) -> Any:
    return json.loads(path.read_text(encoding="utf-8"))


def merge_frequency(target: Counter[str], rows: Any) -> None:
    for row in rows or []:
        if isinstance(row, dict) and row.get("value"):
            target[str(row["value"])] += int(row.get("count") or 1)


def ranked(counter: Counter[str]) -> list[dict[str, Any]]:
    return [{"value": value, "count": count} for value, count in sorted(counter.items(), key=lambda item: (-item[1], item[0]))]


def css_color_to_hex(value: str) -> str | None:
    text = value.strip().lower()
    if text.startswith("#"):
        raw = text[1:]
        if len(raw) >= 6 and re.fullmatch(r"[0-9a-f]{6}([0-9a-f]{2})?", raw):
            return "#" + raw[:6]
        return None
    match = re.fullmatch(r"rgba?\(([^)]+)\)", text)
    if not match:
        return None
    parts = [part.strip() for part in match.group(1).split(",")]
    if len(parts) < 3:
        return None
    try:
        channels = [max(0, min(255, round(float(parts[index])))) for index in range(3)]
    except ValueError:
        return None
    return "#" + "".join(f"{channel:02x}" for channel in channels)


def extract(files: list[Path]) -> dict[str, Any]:
    counters = {
        "fontFamilies": Counter(),
        "fontSizes": Counter(),
        "fontWeights": Counter(),
        "lineHeights": Counter(),
        "textColors": Counter(),
        "backgroundColors": Counter(),
        "borderColors": Counter(),
        "focusColors": Counter(),
        "padding": Counter(),
        "margins": Counter(),
        "controlHeights": Counter(),
        "borderWidths": Counter(),
        "borderRadii": Counter(),
        "shadows": Counter(),
    }
    css_variables: dict[str, Counter[str]] = {}
    body_styles: Counter[str] = Counter()
    sources = []
    for path in files:
        data = load_json(path)
        tokens = data.get("tokens", {})
        sources.append({"path": str(path), "route": data.get("route"), "state": data.get("state")})
        typography = tokens.get("typography", {})
        colors = tokens.get("colors", {})
        spacing = tokens.get("spacing", {})
        borders = tokens.get("borders", {})
        merge_frequency(counters["fontFamilies"], typography.get("fontFamilies"))
        merge_frequency(counters["fontSizes"], typography.get("fontSizes"))
        merge_frequency(counters["fontWeights"], typography.get("fontWeights"))
        merge_frequency(counters["lineHeights"], typography.get("lineHeights"))
        merge_frequency(counters["textColors"], colors.get("text"))
        merge_frequency(counters["backgroundColors"], colors.get("backgrounds"))
        merge_frequency(counters["borderColors"], colors.get("borders"))
        merge_frequency(counters["focusColors"], colors.get("focus"))
        merge_frequency(counters["padding"], spacing.get("padding"))
        merge_frequency(counters["margins"], spacing.get("margins"))
        merge_frequency(counters["controlHeights"], spacing.get("controlHeights"))
        merge_frequency(counters["borderWidths"], borders.get("widths"))
        merge_frequency(counters["borderRadii"], borders.get("radii"))
        merge_frequency(counters["shadows"], tokens.get("shadows"))
        body = tokens.get("body", {})
        if body.get("fontFamily") and body.get("fontSize"):
            body_styles[f"{body.get('fontFamily')}|{body.get('fontSize')}"] += 1
        for name, value in (tokens.get("cssVariables") or {}).items():
            css_variables.setdefault(name, Counter())[str(value)] += 1

    def primary(name: str) -> str | None:
        rows = ranked(counters[name])
        return rows[0]["value"] if rows else None

    primary_text = primary("textColors")
    primary_background = primary("backgroundColors")
    primary_border = primary("borderColors")
    result = {
        "schemaVersion": 1,
        "generatedAt": datetime.now(timezone.utc).replace(microsecond=0).isoformat().replace("+00:00", "Z"),
        "sourceCount": len(sources),
        "sources": sources,
        "primary": {
            "fontFamily": (primary("fontFamilies") or "").split(",", 1)[0].strip().strip('"\'') or None,
            "fontSize": primary("fontSizes"),
            "fontWeight": primary("fontWeights"),
            "textColor": primary_text,
            "textColorHex": css_color_to_hex(primary_text or ""),
            "backgroundColor": primary_background,
            "backgroundColorHex": css_color_to_hex(primary_background or ""),
            "borderColor": primary_border,
            "borderColorHex": css_color_to_hex(primary_border or ""),
            "controlHeight": primary("controlHeights"),
            "borderRadius": primary("borderRadii"),
        },
        "frequencies": {name: ranked(counter) for name, counter in counters.items()},
        "cssVariables": {name: ranked(counter) for name, counter in sorted(css_variables.items())},
        "bodyStyles": ranked(body_styles),
    }
    result["passed"] = bool(
        result["primary"]["fontFamily"]
        and result["primary"]["fontSize"]
        and result["primary"]["textColor"]
        and sources
    )
    return result


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--web-reference", default=str(ROOT / "evidence" / "web-reference"))
    parser.add_argument("--output", default=str(ROOT / "evidence" / "design-tokens" / "erpnext-oracle-tokens.json"))
    args = parser.parse_args()
    root = Path(args.web_reference)
    files = sorted(root.glob("**/design-tokens.json"))
    result = extract(files)
    output = Path(args.output)
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(result, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(json.dumps({"passed": result["passed"], "sources": len(files), "output": str(output)}))
    return 0 if result["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
