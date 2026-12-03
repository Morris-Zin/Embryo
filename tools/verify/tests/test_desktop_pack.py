from __future__ import annotations

import importlib.util
import os
import urllib.error
import sys
import tempfile
import unittest
from dataclasses import replace
from pathlib import Path
from unittest import mock

from hypothesis import Phase

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from verify.kernel.context import LawContext, LawViolation
from verify.kernel.model import Outcome, Tier
from verify.kernel.registry import Registry
from verify.kernel.runner import run_law
from verify.packs.desktop import register
from verify.packs.desktop.laws.data_parity import data_parity, item_currency_parity
from verify.packs.desktop.laws.idle_quiet import idle_quiet
from verify.packs.desktop.laws.nav_differential import nav_differential
from verify.packs.desktop.laws.perf_budget import perf_budget
from verify.packs.desktop.laws.visual_ssim import visual_ssim
from verify.packs.desktop.protocol import (
	CaptureRequest,
	DeskRoute,
	RouteUniverse,
	format_route,
	parse_route,
)
from verify.packs.desktop.visual import VisualCalibration
from verify.packs.desktop.visual_reference_world import REFERENCE_WORLDS, ReferenceCaptureWorld
from verify.packs.desktop.worlds import (
	FakeDesktopPairWorld,
	FakeDataRegressionWorld,
	FakeIdleRegressionWorld,
	FakeNavMismatchWorld,
	FakeNavUnsupportedWorld,
	FakePerfRegressionWorld,
	FakeVisualRegressionWorld,
	LiveDesktopPairWorld,
	ORACLE_DIR,
	_desk_json,
	_oracle_env,
)


class DesktopPackSkeletonTests(unittest.TestCase):
	def setUp(self):
		self.universe = RouteUniverse(
			workspaces=("Selling", "Stock"),
			doctypes=("Sales Invoice", "Item"),
			pages=("khitmee-sales",),
			query_reports=("General Ledger",),
		)

	def test_oracle_env_reads_khitmee_user_pass_aliases(self):
		with tempfile.TemporaryDirectory() as directory:
			env_file = Path(directory) / "khitmee.env"
			env_file.write_text(
				"KHITMEE_ERP_URL=http://127.0.0.1:18087\n"
				"KHITMEE_ERP_USER=oracle-user\n"
				"export KHITMEE_ERP_PASS='oracle-secret'\n",
				encoding="utf-8",
			)
			with mock.patch.dict(os.environ, {"KHITMEE_VERIFY_ENV_FILE": str(env_file)}, clear=True):
				env = _oracle_env()
		self.assertEqual(env["KHITMEE_ERP_USER"], "oracle-user")
		self.assertEqual(env["KHITMEE_ERP_PASS"], "oracle-secret")
		self.assertEqual(env["KHITMEE_ERP_URL"], "http://127.0.0.1:18087")

	def test_edge_storage_is_reused_for_all_contexts_in_a_worker(self):
		env = {
			"KHITMEE_VERIFY_ENV_FILE": str(Path(tempfile.gettempdir()) / "unused-oracle-env"),
			"KHITMEE_ERP_URL": "http://localhost:18099",
			"ERPNEXT_USERNAME": "oracle-user",
			"ADMIN_PASSWORD": "test-only-credential",
		}
		module = "verify.packs.desktop.worlds"
		with (
			mock.patch.dict(os.environ, env, clear=True),
			mock.patch(f"{module}._SESSION_CACHE", {}),
			mock.patch(f"{module}._login_storage", return_value='{"cookies": [], "origins": []}') as login,
		):
			self.assertEqual(LiveDesktopPairWorld().web.base_url, env["KHITMEE_ERP_URL"])
			first = _oracle_env(include_session=True)
			self.assertEqual(first, _oracle_env(include_session=True))
			self.assertIn("KHITMEE_VERIFY_EDGE_STORAGE", first)
			login.assert_called_once_with(env["KHITMEE_ERP_URL"], env["ERPNEXT_USERNAME"], env["ADMIN_PASSWORD"])

	def test_authentication_backoff_honors_retry_after(self):
		url = "http://localhost:18099/api/method/login"
		limited = urllib.error.HTTPError(url, 429, "", {"Retry-After": "4"}, None)
		opener = mock.Mock()
		opener.open.side_effect = [limited, mock.mock_open(read_data='{"message":"Logged In"}')()]
		with mock.patch("verify.packs.desktop.worlds.time.sleep") as sleep:
			self.assertEqual(_desk_json(opener, url), {"message": "Logged In"})
		sleep.assert_called_once_with(4)

	def test_failed_login_does_not_poison_the_next_probe(self):
		url = "http://localhost:18099"
		env = {"KHITMEE_VERIFY_DESK_URL": url, "KHITMEE_ERP_USER": "oracle", "KHITMEE_ERP_PASS": "test-only"}
		module = "verify.packs.desktop.worlds"
		with (
			mock.patch.dict(os.environ, env, clear=True),
			mock.patch(f"{module}._env_file_candidates", return_value=()),
			mock.patch(f"{module}._SESSION_CACHE", {}),
			mock.patch(f"{module}._login_storage", side_effect=[RuntimeError("busy"), "verified-session"]) as login,
		):
			with self.assertRaisesRegex(RuntimeError, "busy"):
				_oracle_env(include_session=True)
			self.assertEqual(_oracle_env(include_session=True)["KHITMEE_VERIFY_EDGE_STORAGE"], "verified-session")
			self.assertEqual(_oracle_env(include_session=True)["KHITMEE_VERIFY_EDGE_STORAGE"], "verified-session")
		self.assertEqual(login.call_count, 2)

	def test_identity_read_retries_a_transport_timeout(self):
		url = "http://localhost:18099/api/method/frappe.auth.get_logged_user"
		opener = mock.Mock()
		opener.open.side_effect = [TimeoutError(), mock.mock_open(read_data='{"message":"oracle-user"}')()]
		with mock.patch("verify.packs.desktop.worlds.time.sleep") as sleep:
			self.assertEqual(_desk_json(opener, url, retry_transport=True), {"message": "oracle-user"})
		sleep.assert_called_once_with(1)

	def test_authentication_backoff_stops_at_the_shared_deadline(self):
		url = "http://localhost:18099/api/method/login"
		opener = mock.Mock()
		opener.open.side_effect = urllib.error.HTTPError(url, 429, "", {"Retry-After": "30"}, None)
		with (
			mock.patch("verify.packs.desktop.worlds.time.monotonic", return_value=110),
			mock.patch("verify.packs.desktop.worlds.time.sleep") as sleep,
			self.assertRaisesRegex(RuntimeError, "40s authentication budget"),
		):
			_desk_json(opener, url, deadline=120)
		sleep.assert_not_called()
		opener.open.assert_called_once_with(url, timeout=10)

	def test_register_worlds_and_visual_law(self):
		registry = Registry()
		register(registry)
		self.assertIsInstance(registry.world("desktop.fake")(), FakeDesktopPairWorld)
		self.assertIsInstance(registry.world("desktop.live")(), LiveDesktopPairWorld)
		for name in (
			"desktop.fake.visual_regression",
			"desktop.fake.data_regression",
			"desktop.fake.route_regression",
			"desktop.fake.perf_regression",
			"desktop.fake.idle_regression",
			"desktop.fake.nav_unsupported",
		):
			with self.subTest(world=name):
				self.assertTrue(callable(registry.world(name)))
		spec = registry.get("desktop.visual_ssim")
		self.assertTrue(spec.needs_bench)
		self.assertTrue(spec.live)
		self.assertEqual(spec.world, "desktop.live")

	def test_route_reference_parser_round_trip_examples(self):
		routes = (
			DeskRoute("home"),
			DeskRoute("home", workspace="Selling"),
			DeskRoute("list", doctype="Sales Invoice"),
			DeskRoute("form", doctype="Sales Invoice", name="ACC-SINV-2026-0001"),
			DeskRoute("new", doctype="Item"),
			DeskRoute("view", doctype="Sales Invoice", view="report"),
			DeskRoute("report", report="General Ledger"),
			DeskRoute("print", doctype="Sales Invoice", name="ACC-SINV-2026-0001"),
			DeskRoute("page", page="khitmee-sales"),
		)
		for route in routes:
			with self.subTest(route=route):
				self.assertEqual(parse_route(format_route(route), self.universe), route)

	def test_fake_pair_capture_is_deterministic_and_uses_capture_protocol(self):
		world = FakeDesktopPairWorld()
		request = CaptureRequest(DeskRoute("list", doctype="Sales Invoice"), 1366, 768, "light")
		first = world.capture_pair(request)
		second = world.capture_pair(request)
		self.assertEqual(first.web.title, second.web.title)
		self.assertEqual(first.native.title, second.native.title)
		self.assertEqual(first.web.route, "/app/sales-invoice")
		self.assertTrue(Path(first.web.screenshot_path).exists())
		self.assertTrue(Path(first.native.screenshot_path).exists())
		self.assertIsNotNone(first.web.memory_bytes)
		self.assertIsNotNone(first.native.cpu_percent)


class DesktopNativeTelemetryTests(unittest.TestCase):
	def setUp(self):
		loader = importlib.util.spec_from_file_location("desktop_live_probe", ORACLE_DIR / "live_probe.py")
		self.probe = importlib.util.module_from_spec(loader)
		with mock.patch.object(sys, "path", [str(ORACLE_DIR), *sys.path]):
			loader.loader.exec_module(self.probe)

	def test_repaint_evidence_requires_a_live_monotonic_frame_count(self):
		probe = self.probe
		self.assertEqual(probe.frame_evidence(8, 8)["repaints"], 0)
		self.assertEqual(probe.frame_evidence(8, 10)["repaints"], 2)
		self.assertIsNone(probe.frame_evidence(8, 7)["repaints"])
		self.assertIsNone(probe.frame_evidence(0, 0)["repaints"])

	def test_idle_poll_exempts_only_the_notification_count(self):
		gateway = sys.modules["idle_gateway"]
		path = gateway.REPORT_COUNT
		request = b'{"doctype":"Notification Log","filters":{"read":0,"for_user":"test@example.invalid"}}'
		self.assertEqual(gateway.idle_request_kind("POST", path, request), "notification-poll")
		self.assertEqual(gateway.idle_request_kind("POST", path, request.replace(b"Notification Log", b"Sales Invoice")), path)
		self.assertEqual(gateway.idle_request_kind("POST", path, b'{"doctype":"Notification Log","filters":[]}'), path)

	def test_virtualized_invoice_viewports_require_stable_overlap(self):
		extend = sys.modules["capture_pair"]._extend_invoice_page
		self.assertEqual(extend(["one", "two", "three"], ["two", "three", "four"]), ["one", "two", "three", "four"])
		self.assertEqual(extend(["one", "two", "three"], ["two", "three"]), ["one", "two", "three"])
		with self.assertRaisesRegex(RuntimeError, "did not overlap"):
			extend(["one", "two"], ["three", "four"])

	def test_settings_fixture_is_restored_if_native_launch_fails(self):
		with tempfile.TemporaryDirectory() as directory:
			args = mock.Mock(mode="settings", base_url="http://127.0.0.1:18087", out=Path(directory) / "probe.json")
			original = {"List": {"page_length": 20}, "last_view": "List", "updated_on": "now"}
			with (
				mock.patch.object(self.probe, "user_settings_get", return_value=original),
				mock.patch.object(self.probe, "prepare_user_settings_probe"),
				mock.patch.object(self.probe, "run", side_effect=OSError("native process could not start")),
				mock.patch.object(self.probe, "restore_user_settings_probe", return_value={"restored_exactly": True}) as restore,
				self.assertRaisesRegex(OSError, "native process could not start"),
			):
				self.probe.run_probe(args)
			restore.assert_called_once_with(args.base_url, original)

	def test_settings_save_uses_the_authenticated_desk_csrf_token(self):
		with (
			mock.patch.object(self.probe, "_desk_cookie_header", return_value="sid=test-session"),
			mock.patch.object(
				self.probe, "_settings_response",
				side_effect=[b'<script>frappe.csrf_token = "test-csrf"</script>', {"message": {}}],
			) as request,
		):
			self.probe.user_settings_save("http://127.0.0.1:18087", "Sales Invoice", {})
		boot, save = (call.args[0] for call in request.call_args_list)
		self.assertEqual(boot.get_method(), "GET")
		self.assertEqual(boot.get_header("Cookie"), "sid=test-session")
		self.assertEqual(save.get_method(), "POST")
		self.assertEqual(save.get_header("X-frappe-csrf-token"), "test-csrf")


class DesktopVisualLawTests(unittest.TestCase):
	def test_font_antialiasing_alone_passes_cross_renderer_law(self):
		world = ReferenceCaptureWorld()
		ctx = LawContext(world, lambda strategy: world.visual_reference_request)
		visual_ssim(ctx)
		self.assertTrue(ctx.commit())

	def test_reference_mutations_fail_cross_renderer_law(self):
		for world_type in REFERENCE_WORLDS:
			with self.subTest(mutation=world_type.mutation):
				world = world_type()
				ctx = LawContext(world, lambda strategy: world.visual_reference_request)
				with self.assertRaisesRegex(AssertionError, "cross-renderer score .* < threshold"):
					visual_ssim(ctx)

	def test_visual_law_accepts_deterministic_fake_pair(self):
		world = FakeDesktopPairWorld()
		request = CaptureRequest(DeskRoute("list", doctype="Sales Invoice"), 1366, 768, "light")
		ctx = LawContext(world, lambda strategy: request)
		visual_ssim(ctx)
		self.assertTrue(ctx.commit())

	def test_visual_law_rejects_synthetic_structural_regression(self):
		registry = Registry()
		register(registry)
		spec = registry.get("desktop.visual_ssim")
		result = run_law(
			spec,
			FakeVisualRegressionWorld,
			tier=Tier.PR,
			max_examples=1,
			seed=0,
			phases=(Phase.generate,),
		)
		self.assertEqual(result.outcome, Outcome.FAIL)
		self.assertIsNotNone(result.counterexample)

	def test_committed_calibration_is_strict_and_fails_closed_when_unmeasured(self):
		calibration = VisualCalibration.load()
		with self.assertRaisesRegex(RuntimeError, "no measured cross-renderer SSIM calibration"):
			calibration.threshold("/app", 1366, 768, "light")

	def test_live_visual_matrix_reports_later_cells_after_capture_failure(self):
		world = LiveDesktopPairWorld()
		ctx = LawContext(world, lambda strategy: "calibrated-desk-matrix")
		module = "verify.packs.desktop.laws.visual_ssim"
		with (
			mock.patch(f"{module}.VisualCalibration.load", return_value=mock.Mock(latest_invoice="INVOICE-1")),
			mock.patch(f"{module}._check_capture", side_effect=[RuntimeError("missing native window"), *[None] * 19]) as capture,
			self.assertRaisesRegex(RuntimeError, "/app/home 1366x768 light: missing native window"),
		):
			visual_ssim(ctx)
		self.assertEqual(capture.call_count, 20)
		request = capture.call_args.args[1]
		self.assertEqual((format_route(request.route), request.width, request.height, request.theme),
			("/app/account/view/tree", 1920, 1080, "dark"))


class DesktopRouteAndDataLawTests(unittest.TestCase):
	def test_route_roundtrip_law_passes_offline_with_coverage(self):
		registry = Registry()
		register(registry)
		spec = registry.get("desktop.route_roundtrip")
		result = run_law(spec, FakeDesktopPairWorld, tier=Tier.EDIT, max_examples=25, seed=0)
		self.assertEqual(result.outcome, Outcome.PASS, result.detail)
		self.assertFalse(result.missing_classes)

	def test_data_parity_accepts_fake_pair_and_rejects_regression(self):
		world = FakeDesktopPairWorld()
		request = CaptureRequest(DeskRoute("list", doctype="Sales Invoice"), 1366, 768, "light")
		ctx = LawContext(world, lambda strategy: request)
		data_parity(ctx)
		self.assertTrue(ctx.commit())

		registry = Registry()
		register(registry)
		spec = registry.get("desktop.data_parity")
		result = run_law(
			spec,
			FakeDataRegressionWorld,
			tier=Tier.PR,
			max_examples=1,
			seed=0,
			phases=(Phase.generate,),
		)
		self.assertEqual(result.outcome, Outcome.FAIL)

	def test_item_currency_parity_detects_a_wrong_symbol_and_missing_cells(self):
		expected = ("$ 38.09", "$ -38.09")

		def observation(request, native_values):
			pair = FakeDesktopPairWorld().capture_pair(request)
			return replace(
				pair, web=replace(pair.web, values=expected),
				native=replace(pair.native, values=native_values),
			)

		for native_values in (expected, ("₹ 38.09", "₹ -38.09"), expected[:1]):
			with self.subTest(native_values=native_values):
				world = mock.Mock()
				world.item_currency_capture_pair.side_effect = lambda request: observation(request, native_values)
				ctx = LawContext(world, lambda strategy: (1600, 1000))
				if native_values == expected:
					item_currency_parity(ctx)
				else:
					with self.assertRaisesRegex(LawViolation, "Items grid row 1"):
						item_currency_parity(ctx)



class DesktopPerfLawTests(unittest.TestCase):
	def test_idle_rejects_missing_request_telemetry(self):
		class UnobservedIdleWorld(FakeDesktopPairWorld):
			def idle_probe(self, seconds=60):
				probe = super().idle_probe(seconds)
				del probe["native"]["network_requests"]
				return probe

		registry = Registry()
		register(registry)
		result = run_law(registry.get("desktop.idle_quiet"), UnobservedIdleWorld, tier=Tier.PR, max_examples=1)
		self.assertEqual(result.outcome, Outcome.FAIL)

	def test_perf_laws_accept_deterministic_fake_pair(self):
		world = FakeDesktopPairWorld()
		request = CaptureRequest(DeskRoute("list", doctype="Sales Invoice"), 1366, 768, "light")
		ctx = LawContext(world, lambda strategy: request)
		perf_budget(ctx)
		self.assertTrue(ctx.commit())
		ctx = LawContext(world, lambda strategy: 60)
		idle_quiet(ctx)
		self.assertTrue(ctx.commit())

	def test_perf_and_idle_canary_regressions_fail(self):
		registry = Registry()
		register(registry)
		for law_id, world_factory in (
			("desktop.perf_budget", FakePerfRegressionWorld),
			("desktop.idle_quiet", FakeIdleRegressionWorld),
		):
			with self.subTest(law=law_id):
				result = run_law(
					registry.get(law_id),
					world_factory,
					tier=Tier.PR,
					max_examples=1,
					seed=0,
					phases=(Phase.generate,),
				)
				self.assertEqual(result.outcome, Outcome.FAIL)



class DesktopNavigationLawTests(unittest.TestCase):
	def test_nav_law_passes_fake_pair_and_fails_when_automation_is_missing(self):
		registry = Registry()
		register(registry)
		spec = registry.get("desktop.nav_differential")
		passed = run_law(spec, FakeDesktopPairWorld, tier=Tier.PR, max_examples=20, seed=0)
		self.assertEqual(passed.outcome, Outcome.PASS, sorted(passed.missing_classes))
		unsupported = run_law(
			spec,
			FakeNavUnsupportedWorld,
			tier=Tier.PR,
			max_examples=5,
			seed=0,
			phases=(Phase.generate,),
		)
		self.assertEqual(unsupported.outcome, Outcome.FAIL)

	def test_nav_mismatch_canary_fails(self):
		registry = Registry()
		register(registry)
		result = run_law(
			registry.get("desktop.nav_differential"),
			FakeNavMismatchWorld,
			tier=Tier.PR,
			max_examples=1,
			seed=0,
			phases=(Phase.generate,),
		)
		self.assertEqual(result.outcome, Outcome.FAIL)


if __name__ == "__main__":
	unittest.main()
