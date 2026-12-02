"""Launch an owned native process and run one authenticated Edge comparison."""

import argparse
import copy
import json
import os
import re
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
from contextlib import contextmanager, nullcontext
from functools import cache
from pathlib import Path

from capture_pair import ROOT, executable, free_port, native_environment, pace_native_login
from idle_gateway import observe_erp_requests


DRIVER_BUDGETS = {"navigation": 110, "perf": 170, "settings": 95, "a11y": 70}


@contextmanager
def timing_lease():
	sys.path.insert(0, str(ROOT))
	from tools.autoloop.desktop_checks import require_perf_lease_purpose
	from tools.autoloop.leases import acquire_lease, release_lease

	resource = "khitmee-perf"
	owner = f"desktop-live-timing:{os.getpid()}"
	require_perf_lease_purpose(resource, "perf")
	lease = acquire_lease(resource, owner, holder_pid=os.getpid(), ttl_s=360)
	try:
		yield
	finally:
		release_lease(resource, owner, token=lease["token"])


def main() -> int:
	parser = argparse.ArgumentParser()
	parser.add_argument("mode", choices=("navigation", "perf", "idle", "settings", "a11y"))
	parser.add_argument("--out", required=True, type=Path)
	parser.add_argument("--base-url", required=True)
	parser.add_argument("--seconds", type=int, default=60)
	parser.add_argument("--action-file", type=Path)
	args = parser.parse_args()
	args.out = args.out.resolve()
	args.out.parent.mkdir(parents=True, exist_ok=True)
	with timing_lease() if args.mode in {"idle", "perf"} else nullcontext():
		return run_probe(args)


def run_probe(args) -> int:
	if args.mode == "settings":
		settings = prepare_user_settings_probe(args.base_url)
		try:
			return run(args, args.base_url, [], settings_seeded=settings["seeded"])
		finally:
			restore = restore_user_settings_probe(args.base_url, settings["original"])
			if args.out.exists():
				output = json.loads(args.out.read_text(encoding="utf-8"))
				output["restore"] = restore
				args.out.write_text(json.dumps(output, indent=2) + "\n", encoding="utf-8")
			elif not restore["restored_exactly"]:
				print("settings probe failed to restore the original preferences", file=sys.stderr)
	startup = measure_native_startup(args) if args.mode == "perf" else {}
	if args.mode in {"idle", "perf"}:
		observer = observe_erp_requests(args.base_url, time_documents=args.mode == "perf")
	else:
		observer = nullcontext((args.base_url, None))
	with observer as (native_url, observed):
		frames = []
		status = run(args, native_url, frames)
		if status == 0 and observed:
			output = json.loads(args.out.read_text(encoding="utf-8"))
			if args.mode == "idle":
				start, end = output.pop("native_sample_window")
				output["native"]["network_requests"] = observed(start, end)
				output["native"].update(frame_evidence(frames, start, end))
			else:
				output["native"].update(startup)
				requested = output.pop("native_uncached_documents", [])
				timings = observed()
				matched = [(name, elapsed) for name, elapsed in timings if name in requested]
				if requested and sorted(name for name, _ in matched) == sorted(requested):
					latencies = sorted(elapsed for _, elapsed in matched)
					output["native"]["server_ms"] = latencies[(95 * len(latencies) + 99) // 100 - 1]
				else:
					output["native"].setdefault("network_error", "native uncached routes did not each make one successful document request")
			args.out.write_text(json.dumps(output, indent=2) + "\n", encoding="utf-8")
		return status


def _desk_cookie_header() -> str:
	storage = os.environ.get("KHITMEE_VERIFY_EDGE_STORAGE")
	if storage:
		try:
			cookies = json.loads(storage).get("cookies", [])
		except json.JSONDecodeError:
			cookies = []
		for cookie in cookies:
			if cookie.get("name") == "sid" and cookie.get("value") not in {"", "Guest"}:
				return f"sid={cookie['value']}"
	sid = os.environ.get("KHITMEE_VERIFY_SID")
	if sid:
		return f"sid={sid}"
	raise RuntimeError("web oracle session cookie is missing for user settings probe")


def _settings_response(request, read=json.load):
	deadline = time.monotonic() + 12
	for backoff in (0.25, 0.5, 1, 2, 0):
		try:
			with urllib.request.urlopen(request, timeout=max(0.1, deadline - time.monotonic())) as response:
				return read(response)
		except urllib.error.HTTPError as error:
			error.close()
			if error.code != 429 or not backoff:
				raise
			retry_after = error.headers.get("Retry-After", "")
			wait = max(backoff, int(retry_after)) if retry_after.isdecimal() else backoff
			if time.monotonic() + wait >= deadline:
				raise
			time.sleep(wait)


@cache
def _desk_csrf_token(base_url: str) -> str:
	request = urllib.request.Request(
		f"{base_url}/app", headers={"cookie": _desk_cookie_header(), "accept": "text/html"},
	)
	html = _settings_response(request, lambda response: response.read())
	match = re.search(rb"""(?:frappe|window)\.csrf_token\s*=\s*["']([^"']+)""", html)
	if not match:
		raise RuntimeError("authenticated Desk did not expose a settings CSRF token")
	return match[1].decode("ascii")


def _desk_json_request(base_url: str, method: str, data: dict | None = None):
	import urllib.parse

	url = f"{base_url}/api/method/{method}"
	headers = {"cookie": _desk_cookie_header()}
	body = None
	if data is not None:
		body = urllib.parse.urlencode(data).encode("utf-8")
		headers["content-type"] = "application/x-www-form-urlencoded"
		headers["X-Frappe-CSRF-Token"] = _desk_csrf_token(base_url)
	request = urllib.request.Request(url, data=body, headers=headers)
	payload = _settings_response(request)
	if payload.get("exc"):
		raise RuntimeError("user settings API returned an ERP exception")
	return payload.get("message")


def user_settings_get(base_url: str, doctype: str) -> dict:
	import urllib.parse

	url = f"{base_url}/api/method/frappe.model.utils.user_settings.get?{urllib.parse.urlencode({'doctype': doctype})}"
	request = urllib.request.Request(url, headers={"cookie": _desk_cookie_header()})
	payload = _settings_response(request)
	if payload.get("exc"):
		raise RuntimeError("user settings get returned an ERP exception")
	message = payload.get("message")
	if isinstance(message, str):
		try:
			message = json.loads(message)
		except json.JSONDecodeError:
			message = {}
	return copy.deepcopy(message) if isinstance(message, dict) else {}


def user_settings_save(base_url: str, doctype: str, settings: dict) -> None:
	_desk_json_request(
		base_url,
		"frappe.model.utils.user_settings.save",
		{"doctype": doctype, "user_settings": json.dumps(settings, separators=(",", ":"))},
	)


def prepare_user_settings_probe(base_url: str) -> dict:
	original = user_settings_get(base_url, "Sales Invoice")
	seeded = copy.deepcopy(original)
	list_settings = seeded.get("List") if isinstance(seeded.get("List"), dict) else {}
	list_settings = copy.deepcopy(list_settings)
	list_settings.update({
		"sort_by": "posting_date",
		"sort_order": "asc",
		"filters": [],
		"fields": list_settings.get("fields") or [
			"`tabSales Invoice`.`name`",
			"`tabSales Invoice`.`customer`",
			"`tabSales Invoice`.`posting_date`",
			"`tabSales Invoice`.`grand_total`",
		],
		"page_length": 20,
	})
	seeded["List"] = list_settings
	user_settings_save(base_url, "Sales Invoice", seeded)
	return {"original": original, "seeded": seeded}


def restore_user_settings_probe(base_url: str, original: dict) -> dict:
	try:
		user_settings_save(base_url, "Sales Invoice", copy.deepcopy(original))
		restored = user_settings_get(base_url, "Sales Invoice")
		changed = sorted(key for key in original.keys() & restored.keys() if original[key] != restored[key])
		return {
			"restored_exactly": restored == original,
			"missing_keys": sorted(original.keys() - restored.keys()),
			"extra_keys": sorted(restored.keys() - original.keys()),
			"changed_keys": changed,
		}
	except urllib.error.HTTPError as error:
		return {"restored_exactly": False, "http_status": error.code}
	except Exception as error:
		return {"restored_exactly": False, "error_type": type(error).__name__}


def collect_frames(stream, samples):
	for line in stream:
		match = re.search(rb"average frames per second: (\d+)\b", line)
		if match:
			samples.append((time.perf_counter(), int(match[1])))


def frame_evidence(samples, start, end):
	# Each Slint frame report counts renders over a trailing one-second window.
	# Repaints between uncovered windows cannot be ruled out.
	window = [(stamp, count) for stamp, count in samples if start + 1 <= stamp <= end]
	count = max((value for _, value in window), default=0)
	covering = [(stamp, value) for stamp, value in samples if start <= stamp <= end + 1]
	complete = (
		len(covering) >= 2 and covering[0][0] - 1 <= start and covering[-1][0] >= end
		and all(right[0] - left[0] <= 1 for left, right in zip(covering, covering[1:]))
		and not any(value for _, value in covering)
	)
	return {"repaints": count if count else 0 if complete else None, "frame_samples": len(covering)}


def run_driver(config, timeout, env=None):
	config_path = Path(config["output"]).with_suffix(".config.json")
	config_path.write_text(json.dumps(config), encoding="utf-8")
	try:
		return subprocess.run(
			["node", str(Path(__file__).with_suffix(".mjs")), str(config_path)], cwd=ROOT,
			stdin=subprocess.DEVNULL, timeout=timeout, env=env,
		).returncode
	except subprocess.TimeoutExpired:
		print(f"{config['mode']} driver exceeded {timeout}s", file=sys.stderr)
		return 1


def measure_native_startup(args):
	pace_native_login()
	output = args.out.with_suffix(".startup.json")
	config = {
		"mode": "cold-native", "startupPort": free_port(), "output": str(output),
		"nativeExe": str(executable()), "baseUrl": args.base_url,
	}
	status = run_driver(config, timeout=80, env=native_environment())
	if status:
		return {"startup_error": "native cold startup driver failed"}
	return json.loads(output.read_text(encoding="utf-8"))


def run(args, native_url, frames, *, settings_seeded=None):
	pace_native_login()
	port = free_port()
	trace = args.out.with_suffix(".native-trace.jsonl")
	env = native_environment() | {
		"KHITMEE_ALLOW_MULTIPLE_INSTANCES": "1",
		"SLINT_MCP_PORT": str(port),
		"SLINT_EMIT_DEBUG_INFO": "1",
		"KHITMEE_INITIAL_SCREEN": "9" if args.mode == "idle" else "5",
		"KHITMEE_FRAPPE_DOCTYPE": "Sales Invoice",
		"KHITMEE_ERP_URL": native_url,
		"APPDATA": str(args.out.parent / "native-profile"),
		"KHITMEE_NATIVE_DATA_DIR": str(args.out.parent / "native-data"),
	}
	idle = args.mode == "idle"
	if args.mode == "perf":
		env["KHITMEE_PERF_TRACE"] = str(trace)
	if idle:
		env["SLINT_DEBUG_PERFORMANCE"] = "refresh_lazy,console"
	actions = json.loads(args.action_file.read_text(encoding="utf-8")) if args.action_file else []
	timeout = args.seconds + 70 if idle else DRIVER_BUDGETS[args.mode]
	with subprocess.Popen(
		[str(executable())], cwd=ROOT / "desktop-frontend", env=env,
		stdin=subprocess.DEVNULL,
		stdout=subprocess.PIPE if idle else subprocess.DEVNULL,
		stderr=subprocess.STDOUT if idle else subprocess.DEVNULL,
	) as process:
		collector = threading.Thread(target=collect_frames, args=(process.stdout, frames), daemon=True) if idle else None
		if collector:
			collector.start()
		try:
			config = {
				"mode": args.mode, "port": port, "pid": process.pid, "output": str(args.out),
				"python": sys.executable, "baseUrl": args.base_url, "seconds": args.seconds, "actions": actions,
			}
			if settings_seeded is not None:
				config["settingsSeeded"] = settings_seeded
			shared_port = os.environ.get("KHITMEE_VERIFY_EDGE_PORT")
			if shared_port:
				config.update(edgePort=int(shared_port), edgeJob=os.environ["KHITMEE_VERIFY_EDGE_JOB"])
			if args.mode == "perf":
				config["nativeTrace"] = str(trace)
			if args.mode == "perf" and not shared_port:
				sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "perf"))
				from edge_job import EdgeJob

				edge_port = free_port()
				with tempfile.TemporaryDirectory(prefix="khitmee-edge-perf-", ignore_cleanup_errors=True) as profile:
					with EdgeJob(profile, edge_port) as edge:
						config.update(edgePort=edge_port, edgeJob=edge.name)
						return run_driver(config, timeout=timeout)
			return run_driver(config, timeout=timeout)
		finally:
			if process.poll() is None:
				process.kill()
			if collector:
				collector.join(timeout=3)


if __name__ == "__main__":
	raise SystemExit(main())
