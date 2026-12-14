import re
import sys
import types
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

REPO_ROOT = Path(__file__).resolve().parents[1]
UP_SH = REPO_ROOT / "perf-suite" / "scripts" / "up.sh"

EXPECTED_JOBS = {
	"khitmee_ops.api.sale_posting.dispatch_pending_sales": ("Cron", "* * * * *"),
	"erpnext.accounts.doctype.gl_entry.gl_entry.rename_gle_sle_docs": ("Cron", "30 * * * *"),
	"erpnext.stock.doctype.repost_item_valuation.repost_item_valuation.repost_entries": ("Hourly Maintenance", None),
}
QUEUES = ("sale-posting", "default", "short", "long")


def probe_source():
	text = UP_SH.read_text(encoding="utf-8")
	match = re.search(r"<<'PY_WORKER_PROBE'\n(.*?)\nPY_WORKER_PROBE", text, re.DOTALL)
	if match is None:
		raise AssertionError("PY_WORKER_PROBE heredoc not found in up.sh")
	return match.group(1)


def make_frappe(jobs, workers, scheduler_inactive=False):
	frappe = types.ModuleType("frappe")
	frappe.init = lambda *args, **kwargs: None
	frappe.connect = lambda *args, **kwargs: None
	frappe.destroy = lambda *args, **kwargs: None

	def get_value(doctype, filters, fields, as_dict=False):
		row = jobs.get(filters.get("method"))
		if row is None:
			return None
		return SimpleNamespace(**row)

	frappe.db = SimpleNamespace(get_value=get_value)

	utils = types.ModuleType("frappe.utils")
	scheduler = types.ModuleType("frappe.utils.scheduler")
	scheduler.is_scheduler_inactive = lambda verbose=False: scheduler_inactive
	background = types.ModuleType("frappe.utils.background_jobs")
	background.get_queue = lambda qtype: qtype
	background.get_workers = lambda queue: list(workers.get(queue) or [])
	frappe.utils = utils

	return {
		"frappe": frappe,
		"frappe.utils": utils,
		"frappe.utils.scheduler": scheduler,
		"frappe.utils.background_jobs": background,
	}


def correct_jobs():
	return {
		method: {"frequency": freq, "cron_format": cron, "stopped": 0}
		for method, (freq, cron) in EXPECTED_JOBS.items()
	}


def correct_workers():
	return {qtype: [object()] for qtype in QUEUES}


class TestUpWorkerProbe(unittest.TestCase):
	def run_probe(self, jobs, workers, scheduler_inactive=False):
		modules = make_frappe(jobs, workers, scheduler_inactive)
		with (
			mock.patch.dict(sys.modules, modules),
			mock.patch.object(sys, "argv", ["probe", "bench-loadtest.localhost"]),
		):
			try:
				exec(compile(probe_source(), "probe", "exec"), {"__name__": "__main__"})
			except SystemExit as exc:
				return exc.code or 0
		return 0

	def test_probe_body_matches_up_sh_and_happy_path_passes(self):
		self.assertEqual(self.run_probe(correct_jobs(), correct_workers()), 0)

	def test_probe_fails_closed_on_each_defect(self):
		for method in EXPECTED_JOBS:
			with self.subTest(lost_job=method):
				jobs = correct_jobs()
				del jobs[method]
				self.assertNotEqual(self.run_probe(jobs, correct_workers()), 0)

		with self.subTest(defect="wrong cron"):
			jobs = correct_jobs()
			jobs["khitmee_ops.api.sale_posting.dispatch_pending_sales"]["cron_format"] = "5 * * * *"
			self.assertNotEqual(self.run_probe(jobs, correct_workers()), 0)

		with self.subTest(defect="stopped job"):
			jobs = correct_jobs()
			jobs["erpnext.stock.doctype.repost_item_valuation.repost_item_valuation.repost_entries"]["stopped"] = 1
			self.assertNotEqual(self.run_probe(jobs, correct_workers()), 0)

		with self.subTest(defect="lost sale-posting queue"):
			workers = correct_workers()
			workers["sale-posting"] = []
			self.assertNotEqual(self.run_probe(correct_jobs(), workers), 0)

		with self.subTest(defect="lost general queue"):
			workers = correct_workers()
			workers["default"] = []
			self.assertNotEqual(self.run_probe(correct_jobs(), workers), 0)

		with self.subTest(defect="scheduler inactive"):
			self.assertNotEqual(self.run_probe(correct_jobs(), correct_workers(), scheduler_inactive=True), 0)

	def test_invocation_gating_in_up_sh(self):
		text = UP_SH.read_text(encoding="utf-8")
		posting = re.search(
			r'if \[\[ "\$WITH_SALE_POSTING" == "1" \]\]; then\n  verify_posting_workers\nfi',
			text,
		)
		pilot = re.search(
			r'if \[\[ "\$WITH_EDGE_SEARCH" == "1" \]\]; then\n  verify_edge_search_pilot\nfi',
			text,
		)
		self.assertIsNotNone(posting, "verify_posting_workers must be gated on WITH_SALE_POSTING")
		self.assertIsNotNone(pilot, "verify_edge_search_pilot must be gated on WITH_EDGE_SEARCH")
		self.assertIsNone(
			re.search(r'WITH_EDGE_SEARCH" == "1" \]\]; then\n  verify_posting_workers', text),
			"worker probe must not require the edge-search pilot flag",
		)


if __name__ == "__main__":
	unittest.main()
