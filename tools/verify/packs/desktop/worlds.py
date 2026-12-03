"""Desktop/web capture worlds for the verification kernel.

The live drivers are intentionally thin wrappers around the committed oracle glue in
``desktop-frontend/tools/oracle``. The deterministic fake pair world implements the same
protocol without network, browser, native process or wall-clock dependence so unit tests
and canaries exercise the laws themselves rather than the host machine.
"""

from __future__ import annotations

import atexit
import copy
import hashlib
import http.client
import json
import os
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from functools import cache
from http.cookiejar import CookieJar
from pathlib import Path
from threading import Lock
from typing import Any

from verify.packs.desktop.image import write_rgb_png
from verify.packs.desktop.strategies import SIZES, THEMES
from verify.packs.desktop.parity_matrix import (
	MatrixEvidence,
	fake_crawler_coverage_payload,
	fake_matrix_evidence,
	run_matrix_subprocess,
	tree_input_digest,
)
from verify.packs.desktop.visual import VisualCalibration
from verify.packs.desktop.protocol import (
	CapturePair,
	CaptureRequest,
	CapturedScreen,
	NavObservation,
	breadcrumb_for,
	format_route,
	title_for,
)

REPO_ROOT = Path(__file__).resolve().parents[4]
ORACLE_DIR = REPO_ROOT / "desktop-frontend" / "tools" / "oracle"


def _png_pixels_for(text: str, width: int = 96, height: int = 54, *, regression: bool = False) -> bytes:
	seed = hashlib.sha256(text.encode("utf-8")).digest()
	pixels = bytearray(width * height * 3)
	for y in range(height):
		for x in range(width):
			base = (x * 3 + y * 5 + seed[(x + y) % len(seed)]) % 31
			# A stable block structure makes layout regressions visible to SSIM while
			# remaining cheap enough for fast offline tests.
			if regression and 12 <= x < width - 12 and 10 <= y < height - 10:
				base += 96
			index = (y * width + x) * 3
			pixels[index] = (170 + base) % 256
			pixels[index + 1] = (190 + base) % 256
			pixels[index + 2] = (205 + base) % 256
	return bytes(pixels)


def _visible_values(route_text: str, title: str, breadcrumb: tuple[str, ...]) -> tuple[str, ...]:
	if len(breadcrumb) >= 2:
		return (breadcrumb[-2], breadcrumb[-1], f"{title}:total:10", f"{route_text}:visible")
	return (title, f"{title}:total:10", f"{route_text}:visible")


def _fake_user_settings_probe(seed: int, defect: str) -> dict[str, Any]:
	columns = {"name": "ID", "customer": "Customer", "grand_total": "Grand Total"}
	stored = {"sort_by": "modified", "sort_order": "desc", "filters": [], "fields": ["name"], "page_length": 20}
	initial = {**stored, "fields": ["ID"]}
	directions = {}
	for direction, order, status, added_column, size in (
		("native_to_web", "asc", seed % 2, "customer", 100),
		("web_to_native", "desc", 1 - seed % 2, "grand_total", 500),
	):
		expected = {
			"sort_by": "posting_date", "sort_order": order,
			"filters": [["Sales Invoice", "docstatus", "=", status]],
			"fields": ["name", added_column], "page_length": size,
		}
		headings = [columns[field] for field in expected["fields"]]
		writer = {**expected, "fields": headings}
		reader = copy.deepcopy(writer)
		saved = copy.deepcopy(expected)
		if defect == "settings_lost" and direction == "web_to_native":
			reader["sort_order"] = "asc"
		if defect == "settings_columns_not_written" and direction == "native_to_web":
			saved["fields"] = stored["fields"]
		if defect == "settings_page_length_not_written" and direction == "web_to_native":
			saved["page_length"] = stored["page_length"]
		directions[direction] = {
			"before_saved": stored,
			"expected_write": expected,
			"expected_headings": headings,
			"saved": saved,
			"writer_observed": copy.deepcopy(writer),
			"reader_observed": reader,
		}
		stored = copy.deepcopy(saved)
	return {
		"schema": 3,
		"doctype": "Sales Invoice",
		"route": "/app/sales-invoice",
		"initial": {"native_observed": initial, "web_observed": copy.deepcopy(initial)},
		"directions": directions,
		"restore": {"restored_exactly": True},
	}


def _fake_a11y_probe(defect: str) -> dict[str, Any]:
	web_controls = [
		{
			"tag": "button", "role": "button", "accessibilityName": "Search or jump to", "visible": True,
			"geometry": {"x": 300, "y": 8, "width": 180, "height": 28}, "computedStyle": {},
		},
		{
			"tag": "input", "role": "textbox", "inputType": "text", "accessibilityName": "Customer", "visible": True,
			"geometry": {"x": 16, "y": 90, "width": 140, "height": 28}, "computedStyle": {},
		},
		{
			"tag": "button", "role": "button", "accessibilityName": "100 rows per page", "visible": True,
			"geometry": {"x": 44, "y": 720, "width": 42, "height": 26}, "computedStyle": {},
		},
	]
	native_elements = [
		{
			"accessibleRole": "Button", "accessibleLabel": "Search or jump to", "accessibleEnabled": True,
			"size": {"width": 180, "height": 28}, "absolutePosition": {"x": 300, "y": 8}, "computedOpacity": 1,
		},
		{
			"accessibleRole": "TextInput", "accessibleLabel": "Customer", "accessibleValue": "", "accessibleEnabled": True,
			"size": {"width": 140, "height": 28}, "absolutePosition": {"x": 16, "y": 90}, "computedOpacity": 1,
		},
		{
			"accessibleRole": "Button", "accessibleLabel": "100 rows per page", "accessibleEnabled": True,
			"size": {"width": 42, "height": 26}, "absolutePosition": {"x": 44, "y": 720}, "computedOpacity": 1,
		},
	]
	if defect == "a11y_unlabeled":
		native_elements[0]["accessibleLabel"] = ""
	reachable = ["button|Search or jump to|1", "textinput|Customer|1", "button|100 rows per page|1"]
	if defect == "a11y_unreachable":
		reachable = reachable[:-1]
	return {
		"schema": 1,
		"route": "/app/sales-invoice",
		"web_dom": {"source": "chromium-ax-tree", "controls": web_controls},
		"native_tree": {"elements": native_elements},
		"tab_order": {
			"method": "slint-tab-focus-identities",
			"reachable": reachable,
			"steps": [
				{"index": index, "focus_transition": True, "focused": key}
				for index, key in enumerate(reachable)
			],
		},
	}

class FakeDesktopPairWorld:
	"""Deterministic offline pair world.

	``defect`` is a machine-readable canary mutation. It is intentionally part of the
	world, not of the law: a correct law must detect the mutation without knowing which
	one was injected.
	"""

	def __init__(self, defect: str = "") -> None:
		self.defect = defect
		self._directory = tempfile.mkdtemp(prefix="desktop-pack-fake-")
		self._nav_index = 0
		self._nav_route = "/app"
		self.reset()

	def reset(self) -> None:
		self._nav_index = 0
		self._nav_route = "/app"

	def snapshot(self) -> dict[str, Any]:
		return {"defect": self.defect, "nav_route": self._nav_route, "nav_index": self._nav_index}

	def _capture_side(self, request: CaptureRequest, side: str) -> CapturedScreen:
		route_text = format_route(request.route)
		title = title_for(request.route)
		breadcrumb = breadcrumb_for(request.route)
		regression = side == "native" and self.defect == "visual"
		pixels = _png_pixels_for(
			f"{route_text}|{request.width}x{request.height}|{request.theme}",
			regression=regression,
		)
		key = hashlib.sha256(f"{side}|{route_text}|{request.width}|{request.theme}".encode()).hexdigest()[:12]
		screenshot = Path(self._directory) / f"{side}-{key}.png"
		write_rgb_png(screenshot, 96, 54, pixels)
		if side == "native" and self.defect == "data":
			values = tuple(reversed(_visible_values(route_text, title, breadcrumb)))
		else:
			values = _visible_values(route_text, title, breadcrumb)
		if side == "native" and self.defect == "route":
			title = f"Wrong {title}"
		is_web = side == "web"
		timings = (
			("first_paint_ms", 80.0 if is_web else 18.0),
			("data_visible_ms", 420.0 if is_web else 130.0),
			("route_change_ms", 110.0 if is_web else 22.0),
			("input_latency_p95_ms", 18.0 if is_web else 4.0),
		)
		if side == "native" and self.defect == "perf":
			timings = tuple((name, value * 8.0) for name, value in timings)
		memory = 310 * 1024 * 1024 if is_web else 62 * 1024 * 1024
		if side == "native" and self.defect == "perf":
			memory = 220 * 1024 * 1024
		cpu = 1.4 if is_web else 0.04
		if side == "native" and self.defect == "idle":
			cpu = 2.5
		return CapturedScreen(
			route=route_text,
			width=request.width,
			height=request.height,
			theme=request.theme,
			screenshot_path=str(screenshot),
			title=title,
			breadcrumb=breadcrumb,
			visible_text=(title, *breadcrumb, "ten rows"),
			values=values,
			timings=timings,
			memory_bytes=memory,
			cpu_percent=cpu,
			process_count=7 if is_web else 1,
			content_region=(0, 0, 96, 54),
		)

	def capture_pair(self, request: CaptureRequest) -> CapturePair:
		return CapturePair(web=self._capture_side(request, "web"), native=self._capture_side(request, "native"))

	def e2e_matrix_evidence(self) -> MatrixEvidence:
		return fake_matrix_evidence(self.defect)

	def crawler_coverage_payload(self) -> dict[str, Any]:
		return fake_crawler_coverage_payload(self.defect)

	def visual_threshold(self, route: str, width: int, height: int, theme: str) -> float:
		# Deterministic fake captures are identical unless a defect is injected. The
		# high threshold is test-only calibration supplied by the fixture world; live
		# captures never use it and must use the committed web-vs-web noise floor.
		return 0.995

	def perf_probe(self) -> dict[str, Any]:
		mib = 1024 * 1024
		native = {
			"first_paint_ms": 18, "data_visible_ms": 130, "route_change_ms": 22,
			"network_data_visible_ms": 60, "server_ms": 40, "input_latency_p95_ms": 4,
			"journey_memory_bytes": 62 * mib, "repeat_memory_bytes": 62 * mib, "journey_cpu_seconds": 0.2,
		}
		web = {
			"data_visible_ms": 420, "route_change_ms": 110, "network_data_visible_ms": 150,
			"journey_memory_bytes": 310 * mib, "journey_cpu_seconds": 1.4,
		}
		if self.defect == "perf":
			native["journey_memory_bytes"] = 220 * mib
		return {"native": native, "web": web}

	def navigation_probe(self, actions) -> dict[str, Any]:
		def pair(web, native):
			from dataclasses import asdict

			return {"web": asdict(web), "native": asdict(native)}

		initial = pair(*self.observe_navigation_pair())
		steps = []
		for action in actions:
			if action["op"] not in self.navigation_capabilities():
				return {"initial": initial, "steps": steps, "error": f"unsupported {action['op']}"}
			steps.append(pair(*self.perform_navigation_pair(action)))
		return {"initial": initial, "steps": steps}

	def idle_probe(self, seconds: int = 60) -> dict[str, object]:
		# Offline fixture shaped like the live probe's redacted JSON. The fake native
		# process is quiet unless the idle defect is injected.
		native_cpu = 2.5 if self.defect == "idle" else 0.04
		return {
			"seconds": seconds,
			"native": {"cpu_percent": native_cpu, "repaints": 0, "memory_bytes": 62 * 1024 * 1024, "network_requests": ("notification-poll",)},
			"web": {"cpu_percent": 1.4, "memory_bytes": 310 * 1024 * 1024},
		}

	def user_settings_probe(self, case: dict[str, Any]) -> dict[str, Any]:
		return _fake_user_settings_probe(int(case.get("seed", 0)), self.defect)

	def a11y_probe(self, case: dict[str, Any]) -> dict[str, Any]:
		return _fake_a11y_probe(self.defect)

	def navigation_capabilities(self) -> frozenset[str]:
		if self.defect == "nav_unsupported":
			return frozenset({"key"})
		return frozenset({"sidebar", "row", "breadcrumb", "back", "forward", "key", "link"})

	def observe_navigation_pair(self) -> tuple[NavObservation, NavObservation]:
		observation = NavObservation(route=self._nav_route, title="Home", breadcrumb=("Home",))
		return observation, observation

	def perform_navigation_pair(self, action: dict[str, Any]) -> tuple[NavObservation, NavObservation]:
		if str(action.get("op", "")) not in self.navigation_capabilities():
			raise RuntimeError(f"unsupported navigation action {action.get('op')}")
		target = str(action.get("target", "")) or self._nav_route
		if action.get("op") in {"back", "forward"}:
			target = self._nav_route
		elif action.get("op") == "key":
			target = self._nav_route
		self._nav_route = target
		label = str(action.get("title", "")) or (target.rsplit("/", 1)[-1].replace("-", " ").title() if target != "/app" else "Home")
		if target == "/app":
			crumbs = ("Home",)
			label = "Home"
		elif "/sales-invoice/" in target:
			crumbs = ("Home", "Sales Invoice", target.rsplit("/", 1)[-1])
		else:
			crumbs = ("Home", label)
		web = NavObservation(route=target, title=label, breadcrumb=crumbs)
		native = web
		if self.defect == "nav_mismatch":
			native = NavObservation(route=target, title=f"Wrong {label}", breadcrumb=crumbs)
		return web, native


class FakeVisualRegressionWorld(FakeDesktopPairWorld):
	def __init__(self) -> None:
		super().__init__("visual")


class FakeDataRegressionWorld(FakeDesktopPairWorld):
	def __init__(self) -> None:
		super().__init__("data")


class FakeRouteRegressionWorld(FakeDesktopPairWorld):
	def __init__(self) -> None:
		super().__init__("route")


class FakePerfRegressionWorld(FakeDesktopPairWorld):
	def __init__(self) -> None:
		super().__init__("perf")


class FakeIdleRegressionWorld(FakeDesktopPairWorld):
	def __init__(self) -> None:
		super().__init__("idle")


class FakeNavMismatchWorld(FakeDesktopPairWorld):
	def __init__(self) -> None:
		super().__init__("nav_mismatch")


class FakeNavUnsupportedWorld(FakeDesktopPairWorld):
	def __init__(self) -> None:
		super().__init__("nav_unsupported")


class FakeE2EMatrixRedCellWorld(FakeDesktopPairWorld):
	def __init__(self) -> None:
		super().__init__("e2e_red_cell")


class FakeCrawlerCoverageGapWorld(FakeDesktopPairWorld):
	def __init__(self) -> None:
		super().__init__("crawler_gap")


class FakeUserSettingsLostWorld(FakeDesktopPairWorld):
	def __init__(self) -> None:
		super().__init__("settings_lost")


class FakeColumnsNotWrittenWorld(FakeDesktopPairWorld):
	def __init__(self) -> None:
		super().__init__("settings_columns_not_written")


class FakePageLengthNotWrittenWorld(FakeDesktopPairWorld):
	def __init__(self) -> None:
		super().__init__("settings_page_length_not_written")


class FakeA11yUnlabeledWorld(FakeDesktopPairWorld):
	def __init__(self) -> None:
		super().__init__("a11y_unlabeled")


class FakeA11yUnreachableWorld(FakeDesktopPairWorld):
	def __init__(self) -> None:
		super().__init__("a11y_unreachable")


def _env_file_candidates() -> tuple[Path, ...]:
	override = os.environ.get("KHITMEE_VERIFY_ENV_FILE")
	if override:
		return (Path(override),)
	return (
		Path(r"E:\Khitmee-ERPNext\desktop-frontend\dist\Khitmee-Desktop-win64\khitmee.env"),
		REPO_ROOT / "desktop-frontend" / "dist" / "Khitmee-Desktop-win64" / "khitmee.env",
	)


_DEFAULT_DESK_URL = "http://127.0.0.1:18087"
_DESK_AUTH_BUDGET_S = 40
_SESSION_CACHE: dict[tuple[str, str], str] = {}
_LOGIN_SCHEDULE: tempfile.TemporaryDirectory[str] | None = None
_FIXED_PROBE_CACHE: dict[tuple[str, Path, str, int, str], dict[str, Any]] = {}
_PAIR_CAPTURES: dict[tuple[str, Path, CaptureRequest, bool, bool], CapturePair | str] = {}
_E2E_MATRIX_CACHE: dict[tuple[Any, ...], MatrixEvidence] = {}
_SHARED_EDGE: tuple[subprocess.Popen, dict[str, str]] | None = None
_SHARED_EDGE_ERROR: str | None = None
_ENVIRONMENT_LOCK = Lock()
_NEXT_NATIVE_START = 0.0


def _desk_url(env: dict[str, str]) -> str:
	return (env.get("KHITMEE_VERIFY_DESK_URL") or env.get("KHITMEE_ERP_URL") or _DEFAULT_DESK_URL).rstrip("/")


class _DeskTransportError(RuntimeError):
	pass


def _auth_retry(wait: int, deadline: float) -> None:
	if time.monotonic() + wait >= deadline:
		raise RuntimeError(f"web oracle sign-in exceeded its {_DESK_AUTH_BUDGET_S}s authentication budget")
	time.sleep(wait)


def _desk_json(opener, request, *, retry_transport: bool = False, deadline: float | None = None):
	if deadline is None:
		deadline = time.monotonic() + _DESK_AUTH_BUDGET_S
	for backoff in (1, 3, 8, 15, 0):
		remaining = deadline - time.monotonic()
		if remaining <= 0:
			raise RuntimeError(f"web oracle sign-in exceeded its {_DESK_AUTH_BUDGET_S}s authentication budget")
		try:
			with opener.open(request, timeout=min(20, remaining)) as response:
				return json.load(response)
		except urllib.error.HTTPError as exc:
			exc.close()
			if exc.code != 429 or not backoff:
				raise RuntimeError(f"web oracle authentication returned HTTP {exc.code}") from None
			retry_after = exc.headers.get("Retry-After", "")
			wait = max(backoff, min(int(retry_after), 30)) if retry_after.isdecimal() else backoff
			_auth_retry(wait, deadline)
			continue
		except (OSError, http.client.HTTPException):
			if retry_transport and backoff:
				_auth_retry(backoff, deadline)
				continue
			raise _DeskTransportError("web oracle authentication transport timed out or disconnected") from None
		except ValueError:
			raise RuntimeError("web oracle authentication did not return valid JSON") from None


def _desk_storage(base_url: str, username: str, password: str) -> str:
	"""Mint and verify one session per worker, then export its in-memory browser state."""
	key = (base_url, username)
	if key not in _SESSION_CACHE:
		# A later law may run after bench admission recovers. Reuse only a
		# verified session, so one failed login cannot poison the whole worker.
		_SESSION_CACHE[key] = _login_storage(base_url, username, password)
	return _SESSION_CACHE[key]


def _login_storage(base_url: str, username: str, password: str) -> str:
	deadline = time.monotonic() + _DESK_AUTH_BUDGET_S
	jar = CookieJar()
	opener = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(jar))
	body = urllib.parse.urlencode({"usr": username, "pwd": password}).encode("utf-8")
	request = urllib.request.Request(
		f"{base_url}/api/method/login", data=body,
		headers={"content-type": "application/x-www-form-urlencoded"},
	)
	for backoff in (3, 8, 0):
		try:
			_desk_json(opener, request, deadline=deadline)
			break
		except _DeskTransportError:
			# If the response headers already established the session, verify it ahead
			# of a second login. Otherwise nothing is available for Edge to reuse.
			if any(cookie.name == "sid" and cookie.value not in {"", "Guest"} for cookie in jar):
				break
			if not backoff:
				raise
			_auth_retry(backoff, deadline)
	if not any(cookie.name == "sid" and cookie.value not in {"", "Guest"} for cookie in jar):
		raise RuntimeError("web oracle login did not establish a sid cookie")
	identity = _desk_json(
		opener, f"{base_url}/api/method/frappe.auth.get_logged_user", retry_transport=True, deadline=deadline,
	)
	if not isinstance(identity, dict) or str(identity.get("message", "")).casefold() != username.casefold():
		raise RuntimeError("web oracle did not authenticate the configured user")
	cookies = [
		{
			"name": cookie.name, "value": cookie.value,
			"domain": cookie.domain if cookie.domain_specified else urllib.parse.urlsplit(base_url).hostname,
			"path": cookie.path, "expires": cookie.expires or -1,
			"secure": cookie.secure, "httpOnly": cookie.has_nonstandard_attr("HttpOnly"), "sameSite": "Lax",
		}
		for cookie in jar
	]
	return json.dumps({"cookies": cookies, "origins": []})


def _oracle_env(*, include_session: bool = False, auth_error_path: Path | None = None) -> dict[str, str]:
	"""Read automation credentials without ever writing them to reports or stdout."""

	env = os.environ.copy()
	for env_file in _env_file_candidates():
		if not env_file.exists():
			continue
		for line in env_file.read_text(encoding="utf-8").splitlines():
			line = line.strip()
			if not line or line.startswith("#") or "=" not in line:
				continue
			if line.startswith("export "):
				line = line[len("export ") :].strip()
			key, value = line.split("=", 1)
			env.setdefault(key.strip(), value.strip().strip('"').strip("'"))
		break
	if include_session and urllib.parse.urlsplit(_desk_url(env)).hostname in {"127.0.0.1", "localhost"}:
		global _LOGIN_SCHEDULE
		if _LOGIN_SCHEDULE is None:
			_LOGIN_SCHEDULE = tempfile.TemporaryDirectory(prefix="desktop-oracle-login-")
		env["KHITMEE_VERIFY_NATIVE_LOGIN_CLOCK"] = str(Path(_LOGIN_SCHEDULE.name) / "last-native-start")
	if include_session and not env.get("KHITMEE_VERIFY_SID"):
		username = env.get("KHITMEE_ERP_USER") or env.get("KHITMEE_ERP_USERNAME") or env.get("ERPNEXT_USERNAME") or ""
		password = env.get("KHITMEE_ERP_PASS") or env.get("KHITMEE_ERP_PASSWORD") or env.get("ERPNEXT_PASSWORD") or env.get("ADMIN_PASSWORD") or ""
		base_url = _desk_url(env)
		if username and password:
			try:
				env["KHITMEE_VERIFY_EDGE_STORAGE"] = _desk_storage(base_url, username, password)
			except RuntimeError as exc:
				if auth_error_path:
					auth_error_path.write_text(str(exc) + "\n", encoding="utf-8")
				raise
	return env


def _write_timing(path: Path, phase: str, started: float) -> None:
	with path.open("a", encoding="utf-8") as log:
		log.write(json.dumps({"phase": phase, "seconds": round(time.monotonic() - started, 3)}) + "\n")


def _close_edge(process: subprocess.Popen) -> None:
	process.stdin.close()
	try:
		process.wait(timeout=5)
	except subprocess.TimeoutExpired:
		process.kill()
		process.wait()


def _shared_edge(out_dir: Path) -> dict[str, str]:
	global _SHARED_EDGE, _SHARED_EDGE_ERROR
	if _SHARED_EDGE_ERROR is not None:
		raise RuntimeError(_SHARED_EDGE_ERROR)
	if _SHARED_EDGE is not None:
		process, connection = _SHARED_EDGE
		if process.poll() is not None:
			raise RuntimeError("the run's dedicated Edge session exited")
		return connection
	ready = out_dir / "edge-ready.json"
	started = time.monotonic()
	with (out_dir / "edge.stderr.log").open("wb") as log:
		process = subprocess.Popen(
			[sys.executable, str(ORACLE_DIR / "edge_session.py"), str(ready)],
			cwd=REPO_ROOT, stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=log,
		)
	try:
		deadline = started + 15
		while not ready.is_file() and process.poll() is None and time.monotonic() < deadline:
			time.sleep(0.1)
		if not ready.is_file():
			raise RuntimeError("dedicated Edge launch failed or timed out (see edge.stderr.log)")
		payload = json.loads(ready.read_text(encoding="utf-8"))
		connection = {
			"KHITMEE_VERIFY_EDGE_PORT": str(payload["port"]),
			"KHITMEE_VERIFY_EDGE_JOB": payload["job"],
			"KHITMEE_VERIFY_EDGE_LOCK": str(out_dir / "edge-capture.lock"),
		}
	except (RuntimeError, OSError, ValueError, KeyError) as exc:
		_close_edge(process)
		_SHARED_EDGE_ERROR = str(exc)
		raise RuntimeError(_SHARED_EDGE_ERROR) from None
	finally:
		_write_timing(out_dir / "timings.jsonl", "edge-launch", started)
	atexit.register(_close_edge, process)
	_SHARED_EDGE = process, connection
	return connection


class WebDeskWorld:
	"""Live Edge/Chromium Desk driver. Construction is cheap; capture fails closed."""

	def __init__(self, base_url: str | None = None, out_dir: str | None = None) -> None:
		self.base_url = base_url or _desk_url(_oracle_env())
		self.out_dir = Path(out_dir) if out_dir else Path(tempfile.mkdtemp(prefix="desktop-web-oracle-"))

	def reset(self) -> None:
		pass

	def snapshot(self) -> dict[str, Any]:
		return {"base_url": self.base_url, "out_dir": str(self.out_dir)}

	def capture(self, request: CaptureRequest) -> CapturedScreen:
		raise RuntimeError("web capture must be performed through LiveDesktopPairWorld.capture_pair")


class DesktopWorld:
	"""Live native desktop driver. Construction is cheap; capture fails closed."""

	def __init__(self, executable: str | None = None, out_dir: str | None = None) -> None:
		frontend = REPO_ROOT / "desktop-frontend"
		package = frontend / "dist" / "Khitmee-Desktop-win64" / "khitmee-desktop.exe"
		builds = (frontend / "target" / profile / "khitmee-desktop.exe" for profile in ("release", "debug"))
		self.executable = Path(executable) if executable else next((build for build in builds if build.is_file()), package)
		self.out_dir = Path(out_dir) if out_dir else Path(tempfile.mkdtemp(prefix="desktop-native-oracle-"))

	def reset(self) -> None:
		pass

	def snapshot(self) -> dict[str, Any]:
		return {"executable": str(self.executable), "out_dir": str(self.out_dir)}

	def capture(self, request: CaptureRequest) -> CapturedScreen:
		raise RuntimeError("native capture must be performed through LiveDesktopPairWorld.capture_pair")


def _live_evidence_directory() -> Path:
	directory = os.environ.get("KHITMEE_VERIFY_EVIDENCE_DIR")
	if directory:
		root = Path(directory).resolve()
		root.mkdir(parents=True, exist_ok=True)
		return Path(tempfile.mkdtemp(prefix="desktop-live-oracle-", dir=root))
	return Path(tempfile.mkdtemp(prefix="desktop-live-oracle-"))


def _first_existing_env_file() -> Path | None:
	return next((path for path in _env_file_candidates() if path.is_file()), None)


def _path_state(path: Path) -> tuple[Any, ...]:
	try:
		stat = path.stat()
	except OSError:
		return (str(path), "missing")
	return (str(path), stat.st_mtime_ns, stat.st_size)


@cache
def _e2e_matrix_cache_key(base_url: str, executable: Path, credentials: Path) -> tuple[Any, ...]:
	# Pin the staged experiment in this worker. Crawler coverage and E2E parity
	# must use the same matrix, including when Hypothesis confirms a failure.
	frontend = REPO_ROOT / "desktop-frontend"
	input_digest = tree_input_digest(
		frontend / "e2e",
		frontend / "tools",
		frontend / "oracle" / "crawler" / "scenarios",
	)
	return (base_url, input_digest, _path_state(credentials), _path_state(executable))


class LiveDesktopPairWorld:
	"""Kernel world that captures the same route in web Desk and the native app."""

	def __init__(self) -> None:
		self.web = WebDeskWorld()
		self.native = DesktopWorld(executable=_oracle_env().get("KHITMEE_VERIFY_NATIVE_EXE"))
		self.out_dir = _live_evidence_directory()

	def reset(self) -> None:
		pass

	def snapshot(self) -> dict[str, Any]:
		return {"web": self.web.snapshot(), "native": self.native.snapshot()}

	def _capture_environment(self, output: Path, *, scheduled_launch: bool) -> dict[str, str]:
		global _NEXT_NATIVE_START
		started = time.monotonic()
		with _ENVIRONMENT_LOCK:
			try:
				env = _oracle_env(include_session=True, auth_error_path=output.with_suffix(".error.txt"))
			finally:
				_write_timing(self.out_dir / "timings.jsonl", "desk-session", started)
			if not (env.get("KHITMEE_VERIFY_EDGE_STORAGE") or env.get("KHITMEE_VERIFY_SID")):
				raise RuntimeError("live desktop verification requires authenticated Desk credentials")
			env.update(_shared_edge(self.out_dir))
			if scheduled_launch and "KHITMEE_VERIFY_NATIVE_LOGIN_CLOCK" in env:
				stamp = max(time.monotonic(), _NEXT_NATIVE_START)
				_NEXT_NATIVE_START = stamp + 5.1
				env["KHITMEE_VERIFY_NATIVE_START_AT"] = str(stamp)
			return env

	def _run_oracle(self, command: list[str], output: Path, phase: str, timeout: int, *, scheduled_launch=False):
		started = time.monotonic()
		try:
			env = self._capture_environment(output, scheduled_launch=scheduled_launch)
			return subprocess.run(
				command, cwd=REPO_ROOT, env=env, stdin=subprocess.DEVNULL, capture_output=True,
				text=True, encoding="utf-8", errors="replace", timeout=timeout, check=False,
			)
		except subprocess.TimeoutExpired:
			raise RuntimeError(f"{phase} exceeded its {timeout}s capture budget") from None
		finally:
			_write_timing(self.out_dir / "timings.jsonl", phase, started)

	def visual_capture_pair(self, request: CaptureRequest) -> CapturePair:
		key = (self.web.base_url, self.native.executable, request, False, False)
		if key not in _PAIR_CAPTURES and (request.width, request.height) in SIZES and request.theme in THEMES:
			# Isolated native processes can overlap their readiness and capture.
			# Keep report queries serial on the shared ERPNext pool.
			variants = [CaptureRequest(request.route, width, height, theme)
				for width, height in SIZES for theme in THEMES]
			with ThreadPoolExecutor(max_workers=1 if request.route.kind == "report" else 2) as pool:
				jobs = [pool.submit(self._cached_capture, variant, data_parity=False) for variant in variants]
				for job in jobs:
					try:
						job.result()
					except RuntimeError:
						pass  # Each failed observation is returned when the law checks that cell.
		return self._cached_capture(request, data_parity=False)

	def data_capture_pair(self, request: CaptureRequest) -> CapturePair:
		return self._cached_capture(request, data_parity=True)

	def item_currency_capture_pair(self, request: CaptureRequest) -> CapturePair:
		return self._cached_capture(request, data_parity=True, item_currency=True)

	def data_invoice(self) -> str:
		invoice = VisualCalibration.load().latest_invoice
		if not invoice:
			raise RuntimeError("no calibrated Sales Invoice document for data parity")
		return invoice

	def _cached_capture(self, request: CaptureRequest, *, data_parity: bool, item_currency: bool = False) -> CapturePair:
		# Hypothesis retries the same case in this worker. Reuse its actual observation,
		# including failures, so a later snapshot cannot change the original verdict.
		key = (self.web.base_url, self.native.executable, request, data_parity, item_currency)
		if key not in _PAIR_CAPTURES:
			try:
				_PAIR_CAPTURES[key] = self.capture_pair(request, data_parity=data_parity, item_currency=item_currency)
			except (RuntimeError, subprocess.TimeoutExpired) as exc:
				_PAIR_CAPTURES[key] = str(exc)
		capture = _PAIR_CAPTURES[key]
		if isinstance(capture, str):
			raise RuntimeError(capture)
		return capture

	def capture_pair(self, request: CaptureRequest, *, data_parity: bool = False, item_currency: bool = False) -> CapturePair:
		script = ORACLE_DIR / "capture_pair.py"
		if not script.exists():
			raise RuntimeError(f"desktop oracle glue is missing: {script}")
		key = hashlib.sha256(
			f"{format_route(request.route)}|{request.width}|{request.height}|{request.theme}|{item_currency}".encode()
		).hexdigest()[:16]
		output = self.out_dir / f"capture-{key}.json"
		command = [
			sys.executable,
			str(script),
			"--base-url",
			self.web.base_url,
			"--route",
			format_route(request.route),
			"--width",
			str(request.width),
			"--height",
			str(request.height),
			"--theme",
			request.theme,
			"--out",
			str(output),
		]
		if data_parity:
			command.append("--data-parity")
		if item_currency:
			command.append("--item-currency")
		phase = "data-parity" if data_parity else "visual-capture"
		timeout = 185 if data_parity else 165 if request.route.kind in {"form", "report"} else 125
		completed = self._run_oracle(command, output, phase, timeout, scheduled_launch=not data_parity)
		if completed.returncode != 0:
			detail = (completed.stderr or completed.stdout).strip().splitlines()
			message = f"desktop oracle capture failed: {detail[-1] if detail else 'no output'}"
			output.with_suffix(".error.txt").write_text(message + "\n", encoding="utf-8")
			raise RuntimeError(message)
		try:
			payload = json.loads(output.read_text(encoding="utf-8"))
			web = _capture_from_json(payload["web"])
			native = _capture_from_json(payload["native"])
		except (OSError, json.JSONDecodeError, KeyError, TypeError) as exc:
			raise RuntimeError(f"desktop oracle capture output is malformed: {exc}") from exc
		return CapturePair(web=web, native=native)

	def _live_probe(self, mode: str, *, seconds: int = 60, actions=()) -> dict[str, Any]:
		output = self.out_dir / f"{mode}-probe.json"
		command = [
			sys.executable, str(ORACLE_DIR / "live_probe.py"), mode,
			"--base-url", self.web.base_url, "--out", str(output), "--seconds", str(seconds),
		]
		if actions:
			action_file = output.with_suffix(".actions.json")
			action_file.write_text(json.dumps(actions), encoding="utf-8")
			command.extend(("--action-file", str(action_file)))
		timeout = {"a11y": 145, "settings": 170, "navigation": 135, "perf": 260, "idle": seconds + 85}[mode]
		try:
			completed = self._run_oracle(command, output, mode, timeout)
		except RuntimeError as exc:
			error = {"error": str(exc)}
			output.write_text(json.dumps(error), encoding="utf-8")
			return error
		if completed.returncode != 0:
			detail = (completed.stderr or completed.stdout).strip().splitlines()
			error = {"error": f"{mode} probe failed: {detail[-1] if detail else 'no output'}"}
			output.write_text(json.dumps(error), encoding="utf-8")
			return error
		payload = json.loads(output.read_text(encoding="utf-8"))
		if mode == "perf" and "error" not in payload:
			native = payload["native"]
			if "first_paint_ms" in native and not (
				0 <= native.get("first_frame_ms", -1) <= native["first_paint_ms"]
				and 0 <= native.get("shell_ready_ms", -1) <= native["first_paint_ms"]
			):
				return {"error": "native startup lacks ordered in-app shell frame evidence"}
			if "data_visible_ms" in native and not (
				0 <= native.get("home_data_applied_ms", -1) <= native["data_visible_ms"]
			):
				return {"error": "native startup lacks ordered in-app Home data frame evidence"}
			if "input_latency_p95_ms" in native and len(native.get("input_samples", [])) != len("inv2026"):
				return {"error": "native input lacks a complete set of in-app glyph frame samples"}
		return payload

	def e2e_matrix_evidence(self) -> MatrixEvidence:
		"""Run the external matrix once per input fingerprint and reuse it for Hypothesis replays."""

		credentials = _first_existing_env_file()
		if credentials is None:
			return MatrixEvidence(
				None,
				None,
				runner_errors=("no khitmee.env credential file is available for the E2E matrix",),
			)
		try:
			key = _e2e_matrix_cache_key(self.web.base_url, self.native.executable, credentials)
		except Exception as exc:
			detail = " ".join(str(exc).splitlines())
			return MatrixEvidence(None, None, runner_errors=(f"cannot fingerprint E2E matrix inputs: {detail}",))
		if key not in _E2E_MATRIX_CACHE:
			started = time.monotonic()
			try:
				_E2E_MATRIX_CACHE[key] = run_matrix_subprocess(
					REPO_ROOT / "desktop-frontend",
					credentials=credentials,
					native_exe=self.native.executable,
					base_url=self.web.base_url,
					artifact_root=self.out_dir,
					env=_oracle_env() | {"KHITMEE_ALLOW_MULTIPLE_INSTANCES": "1"},
				)
			finally:
				_write_timing(self.out_dir / "timings.jsonl", "e2e-matrix", started)
		return _E2E_MATRIX_CACHE[key]

	def crawler_coverage_payload(self) -> dict[str, Any]:
		"""Read the crawler's committed coverage artifact without executing the crawler."""

		path = REPO_ROOT / "desktop-frontend" / "oracle" / "crawler" / "coverage.json"
		try:
			payload = json.loads(path.read_text(encoding="utf-8"))
		except (OSError, UnicodeError, json.JSONDecodeError) as exc:
			detail = " ".join(str(exc).splitlines())
			raise RuntimeError(f"crawler coverage artifact is unavailable or invalid JSON: {detail}") from exc
		if not isinstance(payload, dict):
			raise RuntimeError("crawler coverage artifact top level is not an object")
		return payload

	def navigation_probe(self, actions) -> dict[str, Any]:
		return self._fixed_probe("navigation", 60, actions=actions)

	def perf_probe(self) -> dict[str, Any]:
		return self._fixed_probe("perf", 60)

	def idle_probe(self, seconds: int = 60) -> dict[str, Any]:
		return self._fixed_probe("idle", seconds)

	def user_settings_probe(self, case: dict[str, Any]) -> dict[str, Any]:
		return self._fixed_probe("settings", 60)

	def a11y_probe(self, case: dict[str, Any]) -> dict[str, Any]:
		return self._fixed_probe("a11y", 60)

	def _fixed_probe(self, mode: str, seconds: int, *, actions=()) -> dict[str, Any]:
		# The launcher creates a new worker for each verdict. Hypothesis confirms failures
		# inside that worker, so reuse the same fixed experiment for those replays.
		key = (self.web.base_url, self.native.executable, mode, seconds, json.dumps(actions, sort_keys=True))
		if key not in _FIXED_PROBE_CACHE:
			_FIXED_PROBE_CACHE[key] = self._live_probe(mode, seconds=seconds, actions=actions)
		return _FIXED_PROBE_CACHE[key]


def _capture_from_json(payload: dict[str, Any]) -> CapturedScreen:
	return CapturedScreen(
		route=str(payload["route"]),
		width=int(payload["width"]),
		height=int(payload["height"]),
		theme=str(payload.get("theme", "light")),
		screenshot_path=str(payload["screenshot_path"]),
		title=str(payload.get("title", "")),
		breadcrumb=tuple(str(item) for item in payload.get("breadcrumb", ())),
		visible_text=tuple(str(item) for item in payload.get("visible_text", ())),
		values=tuple(str(item) for item in payload.get("values", ())),
		timings=tuple((str(key), float(value)) for key, value in payload.get("timings", {}).items()),
		memory_bytes=None if payload.get("memory_bytes") is None else int(payload["memory_bytes"]),
		cpu_percent=None if payload.get("cpu_percent") is None else float(payload["cpu_percent"]),
		process_count=int(payload.get("process_count", 0)),
		content_region=None
		if payload.get("content_region") is None
		else tuple(int(value) for value in payload["content_region"]),
	)
