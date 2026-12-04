#!/usr/bin/env python3
"""Capture the same Desk route in Chromium and the native Slint shell.

Credentials are consumed only through the process environment. They are never printed,
written to the capture JSON, or included in exception messages.
"""
from __future__ import annotations

import argparse
import errno
import json
import os
import subprocess
import sys
import time
import urllib.parse
import urllib.request
from bisect import bisect_right
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager, nullcontext
from functools import partial
from pathlib import Path

from idle_gateway import observe_erp_requests

ROOT = Path(__file__).resolve().parents[3]
FRONTEND = ROOT / "desktop-frontend"


def free_port() -> int:
	import socket
	with socket.socket() as sock:
		sock.bind(("127.0.0.1", 0))
		return int(sock.getsockname()[1])


def mcp_ready(port: int) -> bool:
	payload = json.dumps({
		"jsonrpc": "2.0", "id": 1, "method": "initialize",
		"params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "oracle", "version": "0"}},
	}).encode()
	request = urllib.request.Request(f"http://127.0.0.1:{port}/mcp", data=payload, headers={"content-type": "application/json"})
	try:
		with urllib.request.urlopen(request, timeout=0.3) as response:
			return 200 <= response.status < 300
	except Exception:
		return False


def executable() -> Path:
	override = os.environ.get("KHITMEE_VERIFY_NATIVE_EXE")
	if override:
		path = Path(override)
		if not path.is_absolute() or not path.is_file():
			raise RuntimeError("KHITMEE_VERIFY_NATIVE_EXE must name an existing absolute executable path")
		return path
	candidates = (
		FRONTEND / "target" / "release" / "khitmee-desktop.exe",
		FRONTEND / "target" / "debug" / "khitmee-desktop.exe",
		FRONTEND / "dist" / "Khitmee-Desktop-win64" / "khitmee-desktop.exe",
	)
	for candidate in candidates:
		if candidate.exists():
			return candidate
	raise RuntimeError("khitmee-desktop.exe is missing; build the native shell first")


def pace_native_login() -> None:
	# The local bench admits 12 logins per minute per IP with a six-request burst.
	# Pace sequential cold profiles before starting the measured process.
	clock = os.environ.get("KHITMEE_VERIFY_NATIVE_LOGIN_CLOCK")
	if not clock:
		return
	scheduled = os.environ.get("KHITMEE_VERIFY_NATIVE_START_AT")
	if scheduled:
		time.sleep(max(0, float(scheduled) - time.monotonic()))
		return
	marker = Path(clock)
	if marker.exists():
		last_start = float(marker.read_text(encoding="ascii"))
		time.sleep(max(0, 5.1 - (time.monotonic() - last_start)))
	marker.write_text(str(time.monotonic()), encoding="ascii")


def native_environment() -> dict[str, str]:
	env = os.environ.copy()
	for secret in ("KHITMEE_VERIFY_SID", "KHITMEE_VERIFY_EDGE_STORAGE"):
		env.pop(secret, None)
	username = env.get("KHITMEE_ERP_USER") or env.get("KHITMEE_ERP_USERNAME") or env.get("ERPNEXT_USERNAME")
	password = (
		env.get("KHITMEE_ERP_PASS") or env.get("KHITMEE_ERP_PASSWORD")
		or env.get("ERPNEXT_PASSWORD") or env.get("ADMIN_PASSWORD")
	)
	if username:
		env["KHITMEE_ERP_USER"] = env["KHITMEE_ERP_USERNAME"] = username
	if password:
		env["KHITMEE_ERP_PASS"] = env["KHITMEE_ERP_PASSWORD"] = password
	return env


def scrub_name(segment: str) -> str:
	text = urllib.parse.unquote(segment).replace("-", " ").strip()
	return " ".join(part.capitalize() for part in text.split())


def route_environment(route: str) -> dict[str, str]:
	path = urllib.parse.urlsplit(route).path
	segments = [urllib.parse.unquote(part) for part in path.split("/") if part]
	env = {"KHITMEE_INITIAL_SCREEN": "workspace"}
	if len(segments) < 2 or segments[0] != "app":
		return env
	if segments[1] == "home":
		return env
	if segments[1] == "khitmee-stock-transfer":
		return {"KHITMEE_INITIAL_SCREEN": "stock-transfer"}
	if segments[1] == "query-report" and len(segments) >= 3:
		return {"KHITMEE_INITIAL_SCREEN": "report", "KHITMEE_REPORT_NAME": segments[2]}
	if segments[1] == "print" and len(segments) >= 4:
		return {
			"KHITMEE_INITIAL_SCREEN": "print",
			"KHITMEE_FRAPPE_DOCTYPE": scrub_name(segments[2]),
			"KHITMEE_FRAPPE_DOCUMENT": segments[3],
		}
	doctype = scrub_name(segments[1])
	if len(segments) == 2:
		# A single segment can be a workspace, doctype or page. The generalized list
		# renderer is the closest current native shell surface; mismatches are real
		# verifier failures rather than hidden skips.
		return {"KHITMEE_INITIAL_SCREEN": "frappe-list", "KHITMEE_FRAPPE_DOCTYPE": doctype}
	if segments[2] == "view":
		view = segments[3] if len(segments) >= 4 else "report"
		screen = {"tree": "frappe-tree", "kanban": "kanban", "calendar": "calendar", "dashboard": "dashboard"}.get(view, "frappe-list")
		return {"KHITMEE_INITIAL_SCREEN": screen, "KHITMEE_FRAPPE_DOCTYPE": doctype}
	env = {"KHITMEE_INITIAL_SCREEN": "frappe-form", "KHITMEE_FRAPPE_DOCTYPE": doctype}
	if segments[2] != "new":
		env["KHITMEE_FRAPPE_DOCUMENT"] = segments[2]
	return env


def run_capture_native_mcp(port: int, screen: str, out_dir: Path, *, actions=(), invoice_cells=False) -> None:
	command = [
		"node", str(FRONTEND / "tools" / "capture_native_mcp.mjs"),
		"--port", str(port), "--screen", screen, "--out", str(out_dir), "--state", "oracle",
	]
	if actions:
		command.extend(("--actions", json.dumps(actions)))
	if invoice_cells:
		command.extend(("--element-ids", json.dumps(["FrappeListView::row-touch", "FrappeListView::pill-text"])))
	completed = subprocess.run(
		command, cwd=ROOT, capture_output=True, text=True, timeout=8 if actions else 35, check=False,
	)
	(out_dir / "capture-stdout.txt").write_text(completed.stdout, encoding="utf-8")
	(out_dir / "capture-stderr.txt").write_text(completed.stderr, encoding="utf-8")
	if completed.returncode != 0:
		raise RuntimeError("native MCP capture failed; see capture stderr artifact")


def capture_native(route: str, width: int, height: int, theme: str, work: Path, base_url: str, *, fixed_invoice_page: bool = False, form_values: bool = False, report_values: bool = False, item_currency: bool = False) -> dict:
	query = dict(urllib.parse.parse_qsl(urllib.parse.urlsplit(route).query))
	filters = {key: query[key] for key in ("company", "from_date", "to_date")} if query else {}
	gateway = (
		observe_erp_requests(base_url, report_filters=filters, fixed_invoice_page=fixed_invoice_page)
		if filters or fixed_invoice_page else nullcontext((base_url, None))
	)
	with gateway as (native_url, wait_for_data):
		return _capture_native(
			route, width, height, theme, work, native_url, wait_for_data, fixed_invoice_page, report_filters=filters, form_values=form_values, report_values=report_values, item_currency=item_currency,
		)


def list_row_document(element: dict) -> str:
	for prop in element.get("testableProperties", ()):
		if prop["name"] == "test-document-name":
			return prop["value"]
	if element.get("accessibleRole") == "ListItem":
		return element.get("accessibleLabel") or ""
	return ""


def _native_form_values(elements: list[dict], width: int, height: int) -> list[str]:
	controls = {
		"FormFieldControl::field-check", "FormFieldControl::field-multiline",
		"FormFieldControl::field-select", "FormFieldControl::field-input", "FormFieldControl::field-readonly",
	}
	fields = []
	for item in elements:
		if not any(entry.get("id") in controls for entry in item.get("typeNamesAndIds", ())):
			continue
		if not item.get("accessibleLabel") or item.get("computedOpacity", 1) == 0:
			continue
		point, size = item.get("absolutePosition", {}), item.get("size", {})
		x, y = point.get("x", -1), point.get("y", -1)
		if not (0 <= x < width and 0 <= y < height and size.get("width", 0) > 0 and size.get("height", 0) > 0):
			continue
		value = item.get("accessibleValue", "")
		if item.get("accessibleRole") == "Checkbox":
			value = "1" if item.get("accessibleChecked") else "0"
		fields.append([" ".join(item["accessibleLabel"].split()), " ".join(str(value).split())])
	return [json.dumps(field, ensure_ascii=False, separators=(",", ":")) for field in sorted(fields)]


def _native_item_currency_values(elements: list[dict], width: int, height: int) -> list[str]:
	cells: dict[str, str] = {}
	for element in elements:
		label = element.get("accessibleLabel")
		if label not in {"Rate row 1", "Amount row 1"} or element.get("accessibleRole") != "Text":
			continue
		point, size = element.get("absolutePosition", {}), element.get("size", {})
		x, y = point.get("x", -1), point.get("y", -1)
		if element.get("computedOpacity", 1) == 0 or not (
			0 <= x < width and 0 <= y < height and size.get("width", 0) > 0 and size.get("height", 0) > 0
		):
			continue
		if label in cells:
			raise RuntimeError(f"native oracle exposed more than one visible {label}")
		cells[label] = str(element.get("accessibleValue", ""))
	return [cells[label] for label in ("Rate row 1", "Amount row 1") if label in cells]


def _native_invoice_page_values(elements: list[dict]) -> list[str]:
	"""Read ordered table cells, including repeats, without sampling shell labels."""
	def position(item):
		point = item.get("absolutePosition", {})
		return point.get("y", 0), point.get("x", 0)

	rows = sorted(
		(item for item in elements if list_row_document(item)),
		key=position,
	)
	tops = [position(item)[0] for item in rows]
	cells = [[] for _ in rows]
	for item in elements:
		if not any(entry.get("id") == "FrappeListView::pill-text" for entry in item.get("typeNamesAndIds", ())):
			continue
		y, x = position(item)
		index = bisect_right(tops, y) - 1
		if index >= 0 and y < tops[index] + rows[index].get("size", {}).get("height", 0):
			cells[index].append((x, item.get("accessibleLabel", "")))
	if not 0 < len(rows) <= 20 or any(not row for row in cells):
		raise RuntimeError("native oracle did not expose the rendered Sales Invoice cells")
	return [
		json.dumps([list_row_document(row), *(value for _, value in sorted(row_cells))], ensure_ascii=False, separators=(",", ":"))
		for row, row_cells in zip(rows, cells, strict=True)
	]


def _extend_invoice_page(collected: list[str], visible: list[str]) -> list[str]:
	"""Require overlapping rendered rows before appending a scrolled viewport."""
	for overlap in range(min(len(collected), len(visible)), 0, -1):
		if collected[-overlap:] == visible[:overlap]:
			return collected + visible[overlap:]
	raise RuntimeError("scrolled Sales Invoice rows did not overlap the preceding viewport")


def _capture_native_invoice_page(port, screen, native_dir, elements, width, height):
	values = _native_invoice_page_values(elements)
	scroll = {"type": "scroll", "x": width // 2, "y": height // 2, "deltaY": -(height * 4 // 10)}
	for index in range(3):
		if len(values) >= 20:
			break
		output = native_dir / f"scroll-{index}"
		output.mkdir(exist_ok=True)
		run_capture_native_mcp(port, screen, output, actions=[scroll], invoice_cells=True)
		tree = json.loads((output / "element-tree.json").read_text(encoding="utf-8"))
		next_values = _extend_invoice_page(values, _native_invoice_page_values(tree["elements"]))
		if next_values == values:
			break
		values = next_values
	if len(values) > 20 or len({json.loads(row)[0] for row in values}) != len(values):
		raise RuntimeError("native Sales Invoice page exposed extra or repeated invoice rows")
	return values


def _capture_native(route, width, height, theme, work, native_url, wait_for_data, fixed_invoice_page, *, report_filters, form_values, report_values, item_currency):
	work = work.resolve()
	exe = executable()
	port = free_port()
	screen_env = route_environment(route)
	screen = screen_env["KHITMEE_INITIAL_SCREEN"]
	env = native_environment()
	command = [str(exe)]
	if urllib.parse.urlsplit(route).path.endswith("/new"):
		env.pop("KHITMEE_INITIAL_SCREEN", None)
		command.append(route)
	else:
		env.update(screen_env)
	if report_filters:
		env["KHITMEE_REPORT_FILTERS"] = json.dumps(report_filters)
	env.update({
		"KHITMEE_ALLOW_MULTIPLE_INSTANCES": "1",
		"SLINT_MCP_PORT": str(port),
		"SLINT_EMIT_DEBUG_INFO": "1",
		"KHITMEE_ERP_URL": native_url,
		"APPDATA": str(work / "native-profile"),
		"KHITMEE_STATE_DIR": str(work / "native-state"),
		"KHITMEE_NATIVE_DATA_DIR": str(work / "native-data"),
	})
	config = Path(env["APPDATA"]) / "KhitmeeDesktop" / "server_config.json"
	config.parent.mkdir(parents=True, exist_ok=True)
	config.write_text(json.dumps({
		"server_url": env["KHITMEE_ERP_URL"], "last_username": "", "remember_server": False,
		"dark_mode": theme == "dark",
	}), encoding="utf-8")
	native_dir = work / "native"
	native_dir.mkdir(parents=True, exist_ok=True)
	pace_native_login()
	started = time.perf_counter()
	process = subprocess.Popen(command, cwd=FRONTEND, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
	timings = {"native_process_spawn_ms": (time.perf_counter() - started) * 1000}
	try:
		deadline = started + 18
		while time.perf_counter() < deadline:
			if process.poll() is not None:
				raise RuntimeError("native process exited before exposing the Slint MCP server")
			if mcp_ready(port):
				break
			time.sleep(0.025)
		else:
			raise RuntimeError("native process did not expose the Slint MCP server within 18 seconds")
		timings["native_mcp_ready_ms"] = (time.perf_counter() - started) * 1000
		subprocess.run(
			[sys.executable, str(FRONTEND / "tools/perf/process_evidence.py"), "--resize", str(process.pid), str(width), str(height)],
			check=True, timeout=8, capture_output=True,
		)
		ready = subprocess.run(
			["node", str(Path(__file__).with_name("wait_native_capture.mjs")), str(port), route, str(width), str(height)],
			capture_output=True, timeout=85 if wait_for_data else 37, check=False,
		)
		if ready.returncode:
			(native_dir / "readiness-stderr.txt").write_bytes(ready.stderr)
			detail = ready.stderr.decode("utf-8", errors="replace").splitlines()
			reason = next((line.strip() for line in detail if line.startswith("Error: ")), "MCP readiness failed")
			raise RuntimeError(f"native oracle did not reach the requested route and viewport: {reason}")
		if wait_for_data and not wait_for_data(1):
			raise RuntimeError("native data request did not complete with the configured fixture inputs")
		timings["native_route_ready_ms"] = (time.perf_counter() - started) * 1000
		run_capture_native_mcp(port, screen, native_dir, invoice_cells=fixed_invoice_page)
		labels = []
		elements = []
		tree_path = native_dir / "element-tree.json"
		if tree_path.exists():
			try:
				tree = json.loads(tree_path.read_text(encoding="utf-8"))
				elements = tree.get("elements", [])
				for element in elements:
					value = str(element.get("accessibleValue") or element.get("accessibleLabel") or "").strip()
					if value:
						labels.append(value)
			except json.JSONDecodeError:
				pass
		screenshot = native_dir / "native.png"
		if not screenshot.exists():
			raise RuntimeError("native MCP capture did not write native.png")
		unique = tuple(dict.fromkeys(labels))[:120]
		values = unique
		if fixed_invoice_page:
			values = _capture_native_invoice_page(port, screen, native_dir, elements, width, height)
		elif item_currency:
			values = _native_item_currency_values(elements, width, height)
		elif form_values:
			values = _native_form_values(elements, width, height)
		elif report_values:
			capture = subprocess.run(
				["node", str(Path(__file__).with_name("report_capture_values.mjs")), str(port)],
				capture_output=True, timeout=45, check=False,
			)
			if capture.returncode:
				(native_dir / "report-values-stderr.txt").write_bytes(capture.stderr)
				raise RuntimeError("native oracle could not read the rendered report cells")
			values = json.loads(capture.stdout)
		return {
			"route": urllib.parse.urlsplit(route).path,
			"width": width,
			"height": height,
			"theme": theme,
			"screenshot_path": str(screenshot),
			"title": unique[0] if unique else "",
			"breadcrumb": [],
			"visible_text": unique,
			"values": values,
			"timings": timings,
			"content_region": [0, 0, width, height],
		}
	finally:
		if process.poll() is None:
			process.kill()
		try:
			process.wait(timeout=5)
		except subprocess.TimeoutExpired:
			pass
		(native_dir / "timings.json").write_text(json.dumps(timings, indent=2) + "\n", encoding="utf-8")


@contextmanager
def edge_capture_slot():
	lock_path = os.environ.get("KHITMEE_VERIFY_EDGE_LOCK")
	if not lock_path:
		yield
		return
	import msvcrt

	# Parallel Slint captures can share Edge, but concurrent CDP clients
	# compete for browser startup and the bench's single general request slot.
	deadline = time.monotonic() + 60
	with Path(lock_path).open("a+b") as lock:
		lock.seek(0)
		while True:
			try:
				msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
				break
			except OSError as exc:
				if exc.errno != errno.EACCES:
					raise
				if time.monotonic() >= deadline:
					raise RuntimeError("shared Edge capture slot was busy for 60 seconds") from None
				time.sleep(0.1)
		try:
			yield
		finally:
			lock.seek(0)
			msvcrt.locking(lock.fileno(), msvcrt.LK_UNLCK, 1)


def capture_web(base_url: str, route: str, width: int, height: int, theme: str, work: Path, browser: str, *, fixed_invoice_page: bool = False, form_values: bool = False, report_values: bool = False, item_currency: bool = False) -> dict:
	out = work / "web.json"
	command = [
		"node", str(Path(__file__).with_name("web_capture.mjs")),
		"--base-url", base_url, "--route", route,
		"--width", str(width), "--height", str(height), "--theme", theme, "--out", str(out),
		"--browser", browser,
	]
	if fixed_invoice_page:
		command.append("--fixed-invoice-page")
	if item_currency:
		command.append("--item-currency")
	elif form_values:
		command.append("--form-values")
	if report_values:
		command.append("--report-values")
	timeout = 85 if route.startswith("/app/query-report/") else 55
	with edge_capture_slot():
		completed = subprocess.run(command, cwd=ROOT, capture_output=True, text=True, timeout=timeout, check=False)
	if completed.returncode != 0:
		(work / "web-capture-stderr.txt").write_text(completed.stderr, encoding="utf-8")
		raise RuntimeError("web oracle capture failed; see web-capture-stderr artifact")
	return json.loads(out.read_text(encoding="utf-8"))


def main() -> int:
	parser = argparse.ArgumentParser()
	parser.add_argument("--route", required=True)
	parser.add_argument("--width", type=int, required=True)
	parser.add_argument("--height", type=int, required=True)
	parser.add_argument("--theme", required=True)
	parser.add_argument("--out", required=True)
	parser.add_argument(
		"--base-url",
		default=os.environ.get("KHITMEE_VERIFY_DESK_URL") or os.environ.get("KHITMEE_ERP_URL") or "http://127.0.0.1:18087",
	)
	parser.add_argument("--browser", default=os.environ.get("KHITMEE_VERIFY_WEB_BROWSER", "msedge"))
	parser.add_argument("--data-parity", action="store_true")
	parser.add_argument("--item-currency", action="store_true")
	args = parser.parse_args()
	out = Path(args.out)
	work = (out.parent / (out.stem + "-work")).resolve()
	work.mkdir(parents=True, exist_ok=True)
	try:
		route = args.route
		if route == "/app/query-report/General%20Ledger":
			calibration = ROOT / "tools/verify/packs/desktop/calibration/visual_ssim.json"
			query = json.loads(calibration.read_text(encoding="utf-8")).get("method", {}).get("reportQuery")
			if not query:
				raise RuntimeError("General Ledger is missing the calibrated one-day filters")
			route += "?" + query
		fixed_page = args.data_parity and route == "/app/sales-invoice"
		form_values = args.data_parity and route_environment(route)["KHITMEE_INITIAL_SCREEN"] == "frappe-form"
		report_values = args.data_parity and route.startswith("/app/query-report/")
		capture_edge = partial(
			capture_web, args.base_url, route, args.width, args.height, args.theme, work, args.browser,
			fixed_invoice_page=fixed_page, form_values=form_values, report_values=report_values, item_currency=args.item_currency,
		)
		capture_slint = partial(
			capture_native, route, args.width, args.height, args.theme, work, args.base_url,
			fixed_invoice_page=fixed_page, form_values=form_values, report_values=report_values, item_currency=args.item_currency,
		)
		if route.startswith("/app/query-report/"):
			# Running the same expensive report concurrently can exhaust the
			# oracle worker pool and leave SQL running after client timeouts.
			web, native = capture_edge(), capture_slint()
		else:
			with ThreadPoolExecutor(max_workers=2) as pool:
				web_future = pool.submit(capture_edge)
				native_future = pool.submit(capture_slint)
				web, native = web_future.result(), native_future.result()
	except Exception as exc:
		print(f"capture failed: {exc}", file=sys.stderr)
		return 1
	payload = {"schemaVersion": 1, "web": web, "native": native}
	out.parent.mkdir(parents=True, exist_ok=True)
	out.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")
	return 0


if __name__ == "__main__":
	raise SystemExit(main())
