"""Build equivalent Desk scenes using a shared pixel geometry and palette."""

from __future__ import annotations

import base64
import html
import json
import re
from dataclasses import dataclass, replace
from pathlib import Path

UI = Path(__file__).resolve().parents[2] / "crates/khitmee-desktop/ui"
FONT = UI / "fonts/Inter-400.ttf"
MUTATIONS = ("shift-4px", "wrong-colour", "missing-element", "truncated-text", "swapped-columns")
SAMPLES = ("Northwind Trading", "Khit Mee Distribution", "Mingalar Wholesale")


@dataclass(frozen=True)
class Box:
	x: int
	y: int
	width: int
	height: int
	fill: str
	text: str = ""
	font_size: int = 14


def palette(theme: str) -> tuple[str, str]:
	tokens = (UI / "generated/desk_tokens.slint").read_text(encoding="utf-8")
	background = re.search(rf"{theme}-background: (#[\da-f]{{6}});", tokens)[1]
	ink = re.search(rf"{theme}-muted: (#[\da-f]{{6}});", tokens)[1]
	return background, ink


def scene(route: str, width: int, theme: str, sample: str, mutation: str = "") -> list[Box]:
	_, ink = palette(theme)
	fill = "#f3f3f3" if theme == "light" else "#303030"
	titles = {
		"home": ("Home", ("Shortcuts", "Reports"), 2, 84),
		"list": ("Sales Invoice", ("Customer", "Status", "Posting Date"), 10, 32),
		"form": ("Sales Invoice", ("Customer", "Billing Address"), 4, 56),
		"report": ("General Ledger", ("Account", "Debit", "Credit"), 12, 28),
		"tree": ("Account", ("Account Name", "Account Type"), 8, 30),
	}
	title, headers, rows, pitch = titles[route]
	panel_width = width - 80
	column_width = (panel_width - 12 * (len(headers) - 1)) // len(headers)
	boxes = [
		Box(40, 24, panel_width, 40, fill, title, 18),
		Box(40, 76, 104, 28, ink),
	]
	if mutation == "shift-4px":
		boxes[1] = replace(boxes[1], x=44)
	if mutation == "wrong-colour":
		# Similar luminance. A grayscale-only comparison can miss the token.
		boxes[1] = replace(boxes[1], fill="#805621" if theme == "light" else "#c19160")
	if mutation == "missing-element":
		boxes.pop()
	if mutation == "swapped-columns":
		headers = (headers[1], headers[0], *headers[2:])
	for column, heading in enumerate(headers):
		x = 40 + column * (column_width + 12)
		boxes.append(Box(x, 120, column_width, 28, fill, heading))
		for row in range(rows):
			values = (f"{sample} {row + 1:03}", f"Open receivables {row + 1:03}", f"{row + 1:02}.00")
			if mutation == "swapped-columns":
				values = (values[1], values[0], values[2])
			text = values[column]
			if mutation == "truncated-text" and column == row == 0:
				text = text[:6] + "…"
			indent = 16 * (row % 3) if route == "tree" and column == 0 else 0
			boxes.append(Box(x + indent, 156 + row * pitch, column_width - indent, pitch - 4, fill, text))
	return boxes


def slint_document(boxes: list[Box], width: int, height: int, theme: str) -> str:
	background, ink = palette(theme)
	controls = (UI / "generated/desk_controls.slint").as_posix()
	lines = [
		f'import {{ DeskPaint }} from "{controls}";',
		f'import "{FONT.as_posix()}";',
		'export component Reference inherits Window {',
		f'width: {width}px; height: {height}px; background: {background};',
		'default-font-family: "Inter"; default-font-weight: 400;',
	]
	for box in boxes:
		lines.append(
			f'DeskPaint {{ x: {box.x}px; y: {box.y}px; width: {box.width}px; height: {box.height}px; '
			f'appearance: {{ fill: {box.fill} }};'
			f'Text {{ x: 8px; y: 0px; width: parent.width - 16px; height: parent.height; '
			f'vertical-alignment: center; color: {ink}; font-size: {box.font_size}px; '
			f'text: {json.dumps(box.text, ensure_ascii=False)}; }} }}'
		)
	return "\n".join([*lines, "}"])


def edge_document(boxes: list[Box], theme: str) -> str:
	background, ink = palette(theme)
	font_data = base64.b64encode(FONT.read_bytes()).decode("ascii")
	lines = [
		'<!doctype html><html lang="en"><meta charset="utf-8"><title>Desk reference</title>',
		f'<style>@font-face {{font-family: Inter; src: url(data:font/ttf;base64,{font_data});}}',
		f'body {{margin: 0; background: {background}; color: {ink}; font-family: Inter;}}',
		'.box {position: absolute; box-sizing: border-box; display: flex; align-items: center;',
		'padding-inline: 8px; overflow: hidden; white-space: nowrap;}',
		'.label {line-height: 1; text-box: trim-both cap alphabetic;}',
		'</style><body>',
	]
	for box in boxes:
		lines.append(
			f'<div class="box" style="left:{box.x}px;top:{box.y}px;width:{box.width}px;'
			f'height:{box.height}px;background:{box.fill};font-size:{box.font_size}px">'
			f'<span class="label">{html.escape(box.text)}</span></div>'
		)
	return "\n".join([*lines, "</body></html>"])
