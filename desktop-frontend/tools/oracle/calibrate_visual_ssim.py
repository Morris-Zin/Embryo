#!/usr/bin/env python3
"""Capture web-vs-web Desk pairs and write the desktop pack SSIM calibration.

Credentials are read only through the oracle environment and never printed or written
to the calibration artifact. The committed artifact contains measurements and method
metadata, not session material.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import subprocess
import sys
import tempfile
import urllib.parse
import urllib.request
from datetime import date
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
TOOLS = ROOT / "tools"
if str(TOOLS) not in sys.path:
	sys.path.insert(0, str(TOOLS))

from verify.packs.desktop.visual import CALIBRATION_PATH, compare_images
from verify.packs.desktop.worlds import _desk_url, _oracle_env

MARGIN = 0.02
BLUR_SIGMA = 1.5
SIZES = ((1366, 768), (1920, 1080))


def api_json(base_url: str, sid: str, path: str) -> dict:
	request = urllib.request.Request(base_url + path, headers={"Cookie": f"sid={sid}"})
	with urllib.request.urlopen(request, timeout=15) as response:
		payload = json.loads(response.read())
	if not isinstance(payload, dict):
		raise RuntimeError("oracle API returned a non-object response")
	return payload


def first_row(base_url: str, sid: str, doctype: str, fields: list[str], *, order_by: str, filters: list | None = None) -> dict:
	query = urllib.parse.urlencode(
		{"fields": json.dumps(fields), "limit_page_length": "1", "order_by": order_by, "filters": json.dumps(filters or [])}
	)
	payload = api_json(base_url, sid, "/api/resource/" + urllib.parse.quote(doctype) + "?" + query)
	rows = payload.get("data")
	if not isinstance(rows, list) or not rows or not isinstance(rows[0], dict) or not all(rows[0].get(field) for field in fields):
		raise RuntimeError(f"oracle API found no {doctype} row for calibration")
	return rows[0]


def calibration_routes(base_url: str, sid: str) -> tuple[tuple[str, str], ...]:
	latest_invoice = first_row(base_url, sid, "Sales Invoice", ["name"], order_by="creation desc, name desc")["name"]
	invoice_path = f"/app/sales-invoice/{urllib.parse.quote(latest_invoice, safe='')}"
	entry = first_row(
		base_url, sid, "GL Entry", ["company", "posting_date"], order_by="posting_date desc, name desc",
		filters=[["is_cancelled", "=", 0]],
	)
	report_path = "/app/query-report/" + urllib.parse.quote("General Ledger")
	filter_date = date.fromisoformat(entry["posting_date"]).isoformat()
	filters = urllib.parse.urlencode({
		"company": entry["company"], "from_date": filter_date, "to_date": filter_date, "ignore_prepared_report": 1,
	})
	return (
		("/app/home", "/app/home"),
		("/app/sales-invoice", "/app/sales-invoice"),
		(invoice_path, invoice_path),
		(report_path, f"{report_path}?{filters}"),
		("/app/account/view/tree", "/app/account/view/tree"),
	)


def main() -> int:
	parser = argparse.ArgumentParser()
	parser.add_argument("--out", type=Path, default=CALIBRATION_PATH)
	parser.add_argument("--browser", default="msedge")
	parser.add_argument("--themes", default="light,dark")
	parser.add_argument("--keep-work", type=Path)
	args = parser.parse_args()

	env = _oracle_env(include_session=True)
	storage = json.loads(env.get("KHITMEE_VERIFY_EDGE_STORAGE", "{}"))
	sid = env.get("KHITMEE_VERIFY_SID") or next(
		(cookie["value"] for cookie in storage.get("cookies", ()) if cookie["name"] == "sid"), ""
	)
	if not sid:
		raise RuntimeError("calibration requires an authenticated oracle session")
	base_url = _desk_url(env)
	routes = calibration_routes(base_url, sid)
	themes = tuple(theme.strip() for theme in args.themes.split(",") if theme.strip())
	if not themes or any(theme not in {"light", "dark"} for theme in themes):
		raise RuntimeError("--themes must contain only light and/or dark")

	if args.keep_work:
		work = args.keep_work
		work.mkdir(parents=True, exist_ok=True)
		cleanup = None
	else:
		cleanup = tempfile.TemporaryDirectory(prefix="desktop-ssim-calibration-")
		work = Path(cleanup.name)
	try:
		cases = []
		for route_key, capture_url in routes:
			for width, height in SIZES:
				for theme in themes:
					safe = route_key.strip("/").replace("/", "_").replace(" ", "_") or "app"
					cases.append(
						{
							"key": route_key,
							"route": route_key,
							"captureUrl": capture_url,
							"width": width,
							"height": height,
							"theme": theme,
							"outDir": str(work / "captures" / safe / f"{width}x{height}" / theme),
						}
					)
		manifest = work / "batch-manifest.json"
		config = {
			"baseUrl": base_url,
			"browser": args.browser,
			"out": str(manifest),
			"cases": cases,
		}
		config_path = work / "batch-config.json"
		config_path.write_text(json.dumps(config, indent=2) + "\n", encoding="utf-8")
		completed = subprocess.run(
			["node", str(Path(__file__).with_name("capture_web_batch.mjs")), "--config", str(config_path)],
			cwd=ROOT,
			env=env,
			stdin=subprocess.DEVNULL,
			capture_output=True,
			text=True,
			timeout=600,
			check=False,
		)
		if completed.returncode != 0:
			detail = (completed.stderr or completed.stdout).strip().splitlines()
			raise RuntimeError(f"web-vs-web capture batch failed: {detail[-1] if detail else 'no output'}")
		payload = json.loads(manifest.read_text(encoding="utf-8"))
		route_entries: dict[str, dict] = {}
		for result in payload.get("results", []):
			key = str(result["key"])
			size = f"{int(result['width'])}x{int(result['height'])}"
			theme = str(result["theme"])
			left = result["captures"]["a"]["screenshotPath"]
			right = result["captures"]["b"]["screenshotPath"]
			comparison = compare_images(left, right, blur_sigma=BLUR_SIGMA)
			noise_floor = float(comparison.mean_ssim)
			threshold = noise_floor - MARGIN
			if not 0.0 <= threshold <= noise_floor <= 1.0:
				raise RuntimeError(
					f"web-vs-web noise floor for {key} {size} {theme} is too low to calibrate honestly: {noise_floor:.6f}"
				)
			size_entries = route_entries.setdefault(key, {}).setdefault(size, {})
			size_entries[theme] = {
				"measured": True,
				"noiseFloor": round(noise_floor, 6),
				"threshold": round(threshold, 6),
				"captureSsim": [round(noise_floor, 6)],
				"captureSha256": [hashlib.sha256(Path(path).read_bytes()).hexdigest() for path in (left, right)],
			}
		missing = [
			f"{route} {width}x{height} {theme}"
			for route, _capture in routes
			for width, height in SIZES
			for theme in themes
			if theme not in route_entries.get(route, {}).get(f"{width}x{height}", {})
		]
		output = {
			"schemaVersion": 1,
			"blurSigma": BLUR_SIGMA,
			"margin": MARGIN,
			"method": {
				"description": "two authenticated Microsoft Edge captures of each rendered route, viewport and theme, 500 ms apart; mean blurred SSIM (7x7 window, sigma 1.5) is the noise floor; threshold is noise floor minus the fixed margin",
				"browser": args.browser,
				"capturePairsPerCell": 1,
				"reportFilter": "company and posting date of the latest uncancelled GL Entry (one day)",
				"reportQuery": urllib.parse.urlsplit(routes[3][1]).query,
				"latestSalesInvoice": urllib.parse.unquote(routes[2][0].rsplit("/", 1)[-1]),
			},
			"routes": {key: route_entries[key] for key in sorted(route_entries)},
		}
		if missing:
			unavailable = payload.get("unavailable", {})
			output["unavailableRoutes"] = unavailable
			for route in unavailable:
				print(f"uncalibrated {route}: {unavailable[route]}", file=sys.stderr)
		args.out.parent.mkdir(parents=True, exist_ok=True)
		args.out.write_text(json.dumps(output, indent=2, sort_keys=True) + "\n", encoding="utf-8", newline="\n")
		print(f"wrote {args.out} with {len(route_entries)} routes")
		return 1 if missing else 0
	finally:
		if cleanup is not None:
			cleanup.cleanup()


if __name__ == "__main__":
	raise SystemExit(main())
