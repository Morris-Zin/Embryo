from __future__ import annotations

import sys
import unittest
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from verify.kernel.registry import Registry
from verify.packs.desktop import register
from verify.packs.desktop.protocol import (
	CaptureRequest,
	DeskRoute,
	RouteUniverse,
	format_route,
	parse_route,
)
from verify.packs.desktop.worlds import FakeDesktopPairWorld, LiveDesktopPairWorld


class DesktopPackSkeletonTests(unittest.TestCase):
	def setUp(self):
		self.universe = RouteUniverse(
			workspaces=("Selling", "Stock"),
			doctypes=("Sales Invoice", "Item"),
			pages=("khitmee-sales",),
			query_reports=("General Ledger",),
		)

	def test_register_worlds(self):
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


if __name__ == "__main__":
	unittest.main()
