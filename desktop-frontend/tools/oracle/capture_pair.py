#!/usr/bin/env python3
"""Capture the same Desk route in Chromium and the native Slint shell.

Credentials are consumed only through the process environment. They are never printed,
written to the capture JSON, or included in exception messages.
"""
from __future__ import annotations

import argparse
import importlib.util
import json
import os
import subprocess
import sys
import time
import urllib.parse
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
FRONTEND = ROOT / "desktop-frontend"


def _load_benchmark():
	path = FRONTEND / "tools" / "benchmark_native.py"
	spec = importlib.util.spec_from_file_location("khitmee_benchmark_native", path)
	module = importlib.util.module_from_spec(spec)
	assert spec.loader is not None
	spec.loader.exec_module(module)
	return module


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


def process_cpu_seconds(pid: int) -> float | None:
	if sys.platform != "win32":
		return None
	import ctypes
	process = ctypes.windll.kernel32.OpenProcess(0x0400, False, pid)
	if not process:
		return None
	try:
		creation = ctypes.c_ulonglong()
		exit_time = ctypes.c_ulonglong()
		kernel = ctypes.c_ulonglong()
		user = ctypes.c_ulonglong()
		if not ctypes.windll.kernel32.GetProcessTimes(
			process,
			ctypes.byref(creation),
			ctypes.byref(exit_time),
			ctypes.byref(kernel),
			ctypes.byref(user),
		):
			return None
		return (int(kernel.value) + int(user.value)) / 10_000_000.0
	finally:
		ctypes.windll.kernel32.CloseHandle(process)


def executable() -> Path:
	candidates = (
		Path(r"E:\Khitmee-ERPNext\desktop-frontend\dist\Khitmee-Desktop-win64\khitmee-desktop.exe"),
		FRONTEND / "dist" / "Khitmee-Desktop-win64" / "khitmee-desktop.exe",
		FRONTEND / "target" / "release" / "khitmee-desktop.exe",
		FRONTEND / "target" / "debug" / "khitmee-desktop.exe",
	)
	for candidate in candidates:
		if candidate.exists():
			return candidate
	raise RuntimeError("khitmee-desktop.exe is missing; build the native shell first")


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
	if segments[1] == "query-report" and len(segments) >= 3:
		filters = dict(urllib.parse.parse_qsl(urllib.parse.urlsplit(route).query))
		return {
			"KHITMEE_INITIAL_SCREEN": "report", "KHITMEE_REPORT_NAME": segments[2],
			"KHITMEE_REPORT_FILTERS": json.dumps(filters),
		}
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


def run_capture_native_mcp(port: int, screen: str, out_dir: Path) -> None:
	command = [
		"node", str(FRONTEND / "tools" / "capture_native_mcp.mjs"),
		"--port", str(port), "--screen", screen, "--out", str(out_dir), "--state", "oracle",
	]
	completed = subprocess.run(command, cwd=ROOT, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, timeout=35, check=False)
	(out_dir / "capture-stdout.txt").write_text(completed.stdout, encoding="utf-8")
	(out_dir / "capture-stderr.txt").write_text(completed.stderr, encoding="utf-8")
	if completed.returncode != 0:
		raise RuntimeError("native MCP capture failed; see capture stderr artifact")


def capture_native(route: str, width: int, height: int, theme: str, work: Path) -> dict:
	exe = executable()
	port = free_port()
	screen_env = route_environment(route)
	screen = screen_env["KHITMEE_INITIAL_SCREEN"]
	env = os.environ.copy()
	env.update(screen_env)
	env.update({
		"SLINT_MCP_PORT": str(port),
		"SLINT_EMIT_DEBUG_INFO": "1",
		"KHITMEE_ERP_URL": os.environ.get("KHITMEE_VERIFY_DESK_URL", "http://127.0.0.1:18086"),
		"APPDATA": str(work / "native-profile"),
		"KHITMEE_NATIVE_DATA_DIR": str(work / "native-data"),
	})
	config = Path(env["APPDATA"]) / "KhitmeeDesktop" / "server_config.json"
	config.parent.mkdir(parents=True, exist_ok=True)
	config.write_text(json.dumps({
		"server_url": env["KHITMEE_ERP_URL"], "last_username": "", "remember_server": False,
		"dark_mode": theme == "dark",
	}), encoding="utf-8")
	if os.environ.get("ERPNEXT_USERNAME"):
		env["KHITMEE_ERP_USERNAME"] = os.environ["ERPNEXT_USERNAME"]
	password = os.environ.get("ERPNEXT_PASSWORD") or os.environ.get("ADMIN_PASSWORD")
	if password:
		env["KHITMEE_ERP_PASSWORD"] = password
	native_dir = work / "native"
	native_dir.mkdir(parents=True, exist_ok=True)
	started = time.perf_counter()
	process = subprocess.Popen([str(exe)], cwd=FRONTEND, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
	cpu_started = process_cpu_seconds(process.pid)
	try:
		deadline = started + 18
		startup_ms = None
		while time.perf_counter() < deadline:
			if process.poll() is not None:
				raise RuntimeError("native process exited before exposing the Slint MCP server")
			if mcp_ready(port):
				startup_ms = (time.perf_counter() - started) * 1000
				break
			time.sleep(0.025)
		if startup_ms is None:
			raise RuntimeError("native process did not expose the Slint MCP server within 18 seconds")
		subprocess.run(
			[sys.executable, str(FRONTEND / "tools/perf/process_evidence.py"), "--resize", str(process.pid), str(width), str(height)],
			check=True, timeout=8, capture_output=True,
		)
		ready = subprocess.run(
			["node", str(Path(__file__).with_name("wait_native_capture.mjs")), str(port), route, str(width), str(height)],
			capture_output=True, timeout=22, check=False,
		)
		if ready.returncode:
			raise RuntimeError("native oracle did not expose the requested Desk data and viewport via MCP")
		run_capture_native_mcp(port, screen, native_dir)
		elapsed_ms = (time.perf_counter() - started) * 1000
		cpu_ended = process_cpu_seconds(process.pid)
		cpu_percent = None
		if cpu_started is not None and cpu_ended is not None:
			cpu_percent = max(0.0, (cpu_ended - cpu_started) / max(0.001, elapsed_ms / 1000.0) * 100.0)
		benchmark = _load_benchmark()
		memory = benchmark.process_memory_bytes(process.pid, getattr(process, "_handle", None))
		labels = []
		tree_path = native_dir / "element-tree.json"
		if tree_path.exists():
			try:
				tree = json.loads(tree_path.read_text(encoding="utf-8"))
				for element in tree.get("elements", []):
					value = str(element.get("accessibleValue") or element.get("accessibleLabel") or "").strip()
					if value:
						labels.append(value)
			except json.JSONDecodeError:
				pass
		screenshot = native_dir / "native.png"
		if not screenshot.exists():
			raise RuntimeError("native MCP capture did not write native.png")
		unique = tuple(dict.fromkeys(labels))[:120]
		return {
		"route": urllib.parse.urlsplit(route).path,
			"width": width,
			"height": height,
			"theme": theme,
			"screenshot_path": str(screenshot),
			"title": unique[0] if unique else "",
			"breadcrumb": [],
			"visible_text": unique,
			"values": unique,
			"timings": {"first_paint_ms": startup_ms, "data_visible_ms": elapsed_ms},
			"memory_bytes": memory,
			"cpu_percent": cpu_percent,
			"process_count": 1,
			"content_region": [0, 0, width, height],
		}
	finally:
		if process.poll() is None:
			process.kill()
		try:
			process.wait(timeout=5)
		except subprocess.TimeoutExpired:
			pass


def capture_web(base_url: str, route: str, width: int, height: int, theme: str, work: Path, browser: str) -> dict:
	out = work / "web.json"
	command = [
		"node", str(Path(__file__).with_name("web_capture.mjs")),
		"--base-url", base_url, "--route", route,
		"--width", str(width), "--height", str(height), "--theme", theme, "--out", str(out),
		"--browser", browser,
	]
	completed = subprocess.run(command, cwd=ROOT, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, timeout=45, check=False)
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
		default=os.environ.get("KHITMEE_VERIFY_DESK_URL") or os.environ.get("KHITMEE_ERP_URL") or "http://127.0.0.1:18086",
	)
	parser.add_argument("--browser", default=os.environ.get("KHITMEE_VERIFY_WEB_BROWSER", "msedge"))
	args = parser.parse_args()
	out = Path(args.out)
	work = out.parent / (out.stem + "-work")
	work.mkdir(parents=True, exist_ok=True)
	try:
		route = args.route
		if route == "/app/query-report/General%20Ledger":
			calibration = ROOT / "tools/verify/packs/desktop/calibration/visual_ssim.json"
			query = json.loads(calibration.read_text(encoding="utf-8")).get("method", {}).get("reportQuery")
			if not query:
				raise RuntimeError("General Ledger is missing the calibrated one-day filters")
			route += "?" + query
		web = capture_web(args.base_url, route, args.width, args.height, args.theme, work, args.browser)
		native = capture_native(route, args.width, args.height, args.theme, work)
	except Exception as exc:
		print(f"capture failed: {exc}", file=sys.stderr)
		return 1
	payload = {"schemaVersion": 1, "web": web, "native": native}
	out.parent.mkdir(parents=True, exist_ok=True)
	out.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")
	return 0


if __name__ == "__main__":
	raise SystemExit(main())
