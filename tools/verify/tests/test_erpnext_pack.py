from __future__ import annotations

import os
import sys
import unittest
from importlib.machinery import ModuleSpec
from pathlib import Path
from types import ModuleType
from unittest.mock import patch

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from verify.kernel.canaries import corpus_from_pack
from verify.kernel.model import KernelError, Tier
from verify.kernel.registry import Registry
from verify.packs.erpnext import laws, register
from verify.packs.erpnext.world_gap import (
	GapModelWorld,
	IgnoresValuationDirtyWorld,
	InvoicePaginationWorld,
	OffsetSkipsTiesPaginationWorld,
)
from verify.packs.erpnext.world_model import (
	FloatValuationWorld,
	StockLeakOnReturnWorld,
	SummaryCountsSetBWorld,
	UnbalancedGLWorld,
)

PACK = "verify.packs.erpnext"
BENCH_SITE = "KHITMEE_VERIFY_BENCH_SITE"


class ErpNextPackTests(unittest.TestCase):
	def test_register_without_frappe_and_construct_each_model_world(self):
		registry = Registry()
		with patch.dict(os.environ, {BENCH_SITE: "verify.test"}), patch.dict(sys.modules, {"frappe": None}):
			registry.load_pack(PACK)
		worlds = {
			"erpnext.model": GapModelWorld,
			"erpnext.model.ignores_valuation_dirty": IgnoresValuationDirtyWorld,
			"erpnext.model.invoice_pagination": InvoicePaginationWorld,
			"erpnext.model.offset_pagination_skips_ties": OffsetSkipsTiesPaginationWorld,
			"erpnext.model.unbalanced_gl": UnbalancedGLWorld,
			"erpnext.model.stock_leak_on_return": StockLeakOnReturnWorld,
			"erpnext.model.summary_counts_set_b": SummaryCountsSetBWorld,
			"erpnext.model.float_valuation": FloatValuationWorld,
		}
		for name, world_type in worlds.items():
			with self.subTest(world=name):
				self.assertIs(type(registry.world(name)()), world_type)
		with self.assertRaisesRegex(KernelError, "missing world: erpnext.bench"):
			registry.world("erpnext.bench")

	def test_bench_requires_site_even_when_frappe_is_available(self):
		registry = Registry()
		with patch.dict(os.environ), patch(f"{PACK}.find_spec", return_value=ModuleSpec("frappe", None)) as finder:
			os.environ.pop(BENCH_SITE, None)
			register(registry)
		finder.assert_not_called()
		with self.assertRaisesRegex(KernelError, "missing world: erpnext.bench"):
			registry.world("erpnext.bench")

	def test_configured_bench_registers_its_factory(self):
		registry = Registry()
		bench = ModuleType(f"{PACK}.world_bench")
		bench.BenchWorld = object
		with (
			patch.dict(os.environ, {BENCH_SITE: "verify.test"}),
			patch.dict(sys.modules, {bench.__name__: bench}),
			patch(f"{PACK}.find_spec", return_value=ModuleSpec("frappe", None)) as finder,
		):
			register(registry)
		finder.assert_called_once_with("frappe")
		self.assertIs(registry.world("erpnext.bench"), bench.BenchWorld)

	def test_canaries_name_registered_worlds_and_expected_laws(self):
		registry = Registry()
		with patch.dict(os.environ, {BENCH_SITE: ""}):
			register(registry)
		entries = corpus_from_pack(PACK).canaries()
		canary_files = list((Path(__file__).resolve().parents[1] / "packs" / "erpnext" / "canaries").glob("*.json"))
		self.assertEqual(len(entries), len(canary_files))
		mapping = {entry.world: entry.law_ids for entry in entries}
		core = {
			"erpnext.model.unbalanced_gl": ("erpnext.double_entry",),
			"erpnext.model.stock_leak_on_return": ("erpnext.stock_conservation", "erpnext.stock_gl_match"),
			"erpnext.model.summary_counts_set_b": (
				"erpnext.clean_set_a_additivity",
				"erpnext.complete_query_differential",
			),
			"erpnext.model.float_valuation": ("erpnext.stock_gl_match",),
		}
		self.assertLessEqual(core.items(), mapping.items())
		registered = set(registry.freeze(Tier.NIGHTLY)) | set(registry.freeze(Tier.EDIT))
		for entry in entries:
			self.assertTrue(set(entry.law_ids) <= registered, entry.case_id)
		for entry in entries:
			self.assertTrue(callable(registry.world(entry.world)))

	def test_law_discovery_tolerates_no_modules(self):
		registry = Registry()
		with patch.object(laws, "__path__", []):
			laws.register(registry)
		self.assertEqual(registry.laws(), ())
