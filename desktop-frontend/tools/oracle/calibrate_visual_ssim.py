#!/usr/bin/env python3
"""Calibrate the desktop visual law from equivalent Slint and Edge scenes."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import subprocess
import tempfile
from concurrent.futures import ThreadPoolExecutor
from itertools import product
from pathlib import Path

from PIL import Image

from visual_metrics import cross_renderer_metrics
from visual_reference import FONT, MUTATIONS, SAMPLES, UI, edge_document, scene, slint_document

ROOT = Path(__file__).resolve().parents[3]
CALIBRATION_PATH = ROOT / "tools/verify/packs/desktop/calibration/visual_ssim.json"
SIZES = ((1366, 768), (1920, 1080))
THEMES = ("light", "dark")
SIGMAS = (0, 1, 1.5, 2)
MIN_EQUIVALENCE_SCORE = 0.98
MARGIN = 0.005


def sha256(path: Path) -> str:
	return hashlib.sha256(path.read_bytes()).hexdigest()


def capture_native(viewer, job):
	source, png, size = job
	subprocess.run(
		[viewer, source, "--backend", "software", "--size", size, "--screenshot", png],
		env=os.environ | {"SLINT_SCALE_FACTOR": "1"},
		check=True, capture_output=True, timeout=30,
	)


def capture(work, viewer, routes):
	work.mkdir(parents=True, exist_ok=True)
	native_jobs = []
	web_jobs = []
	cells = {}
	for (kind, route), (width, height), theme in product(routes.items(), SIZES, THEMES):
		size = f"{width}x{height}"
		prefix = f"{kind}-{size}-{theme}"
		native_paths = []
		web_paths = []
		for index, sample in enumerate(SAMPLES):
			boxes = scene(kind, width, theme, sample)
			source = work / f"{prefix}-{index}.slint"
			source.write_text(slint_document(boxes, width, height, theme), encoding="utf-8")
			png = work / f"{prefix}-{index}-native.png"
			native_jobs.append((source, png, size))
			native_paths.append(png)
		for index, mutation in enumerate(("",) * len(SAMPLES) + MUTATIONS):
			sample = SAMPLES[index] if not mutation else SAMPLES[0]
			html = work / f"{prefix}-{index}.html"
			html.write_text(edge_document(scene(kind, width, theme, sample, mutation), theme), encoding="utf-8")
			png = work / f"{prefix}-{index}-web.png"
			web_paths.append(png)
			web_jobs.append({"html": str(html), "png": str(png), "width": width, "height": height})
		cells[(route, size, theme)] = (native_paths, web_paths)
	manifest = work / "edge-cases.json"
	manifest.write_text(json.dumps(web_jobs), encoding="utf-8")
	with ThreadPoolExecutor(max_workers=2) as pool:
		browser = pool.submit(
			subprocess.check_output, ["node", str(Path(__file__).with_name("capture_visual_reference.mjs")), str(manifest)],
			cwd=ROOT, text=True, timeout=600,
		)
		for job in native_jobs:
			capture_native(viewer, job)
	return cells, browser.result().strip()


def score(left, right, sigma):
	with Image.open(left) as native, Image.open(right) as web:
		if native.size != web.size:
			raise ValueError(f"calibration dimensions differ for {left.name} and {right.name}")
		return round(cross_renderer_metrics(web, native, sigma)["score"], 6)


def measure_cells(cells):
	sweep = {}
	for sigma in SIGMAS:
		equivalent = {
			cell: [score(native, web, sigma) for native, web in zip(natives, webs[:len(SAMPLES)], strict=True)]
			for cell, (natives, webs) in cells.items()
		}
		minimum = min(min(scores) for scores in equivalent.values())
		sweep[str(sigma)] = {"minimumEquivalent": minimum}
		print(f"sigma {sigma:g}: minimum equivalent {minimum:.6f}", flush=True)
		if sigma == 0 or minimum < MIN_EQUIVALENCE_SCORE:
			continue
		mutations = {
			cell: {
				mutation: score(natives[0], web, sigma)
				for mutation, web in zip(MUTATIONS, webs[len(SAMPLES):], strict=True)
			}
			for cell, (natives, webs) in cells.items()
		}
		gap = min(min(equivalent[cell]) - MARGIN - max(values.values()) for cell, values in mutations.items())
		sweep[str(sigma)]["minimumMutationGap"] = round(gap, 6)
		print(f"sigma {sigma:g}: smallest mutation gap below threshold {gap:.6f}", flush=True)
		if gap > 0:
			return sigma, sweep, equivalent, mutations
	raise RuntimeError("no tested blur separated equivalent scenes from every mutation")


def write_canary_crops(work: Path, output: Path) -> None:
	"""Pin a common crop around the list control and first rows."""
	output.mkdir(parents=True, exist_ok=True)
	prefix = "list-1366x768-light"
	box = (16, 64, 240, 224)
	with Image.open(work / f"{prefix}-0-native.png") as native:
		native.crop(box).convert("RGB").save(output / "slint.png")
	for variant, index in [("equivalent", 0), *zip(MUTATIONS, range(len(SAMPLES), len(SAMPLES) + len(MUTATIONS)), strict=True)]:
		with Image.open(work / f"{prefix}-{index}-web.png") as web:
			web.crop(box).convert("RGB").save(output / f"{variant}-edge.png")


def main() -> int:
	parser = argparse.ArgumentParser(description=__doc__)
	parser.add_argument("--viewer", type=Path, required=True, help="absolute path to Slint 1.19.1 viewer")
	parser.add_argument("--out", type=Path, default=CALIBRATION_PATH)
	parser.add_argument("--keep-work", type=Path)
	parser.add_argument("--reference-crops", type=Path, help="write the offline law canary crops here")
	args = parser.parse_args()
	previous = json.loads(CALIBRATION_PATH.read_text(encoding="utf-8"))["method"]
	invoice = previous["latestSalesInvoice"]
	routes = {
		"home": "/app/home",
		"list": "/app/sales-invoice",
		"form": f"/app/sales-invoice/{invoice}",
		"report": "/app/query-report/General%20Ledger",
		"tree": "/app/account/view/tree",
	}
	with tempfile.TemporaryDirectory(prefix="desktop-visual-reference-") as temp:
		work = (args.keep_work or Path(temp)).resolve()
		cells, edge = capture(work, args.viewer.resolve(), routes)
		sigma, sweep, equivalent, mutations = measure_cells(cells)
		if args.reference_crops:
			write_canary_crops(work, args.reference_crops)
		entries = {}
		for (route, size, theme), (natives, webs) in cells.items():
			scores = equivalent[(route, size, theme)]
			floor = min(scores)
			entries.setdefault(route, {}).setdefault(size, {})[theme] = {
				"equivalentScores": scores,
				"mutatedScores": mutations[(route, size, theme)],
				"noiseFloor": floor,
				"threshold": round(floor - MARGIN, 6),
				"captureSha256": [
					[sha256(native), sha256(web)]
					for native, web in zip(natives, webs[:len(SAMPLES)], strict=True)
				],
			}
	output = {
		"schemaVersion": 2,
		"blurSigma": sigma,
		"margin": MARGIN,
		"method": {
			"reference": "Slint software vs Microsoft Edge with shared DeskPaint geometry, generated theme tokens and the same static Inter font",
			"slint": "1.19.1",
			"edge": edge,
			"fontSha256": sha256(FONT),
			"deskTokensSha256": sha256(UI / "generated/desk_tokens.slint"),
			"sigmaSweep": sweep,
			"latestSalesInvoice": invoice,
			"reportQuery": previous["reportQuery"],
		},
		"routes": entries,
	}
	args.out.write_text(json.dumps(output, indent=2, sort_keys=True) + "\n", encoding="utf-8", newline="\n")
	return 0


if __name__ == "__main__":
	raise SystemExit(main())
