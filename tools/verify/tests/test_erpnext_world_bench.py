from __future__ import annotations

import subprocess
import sys
import unittest
from datetime import datetime
from decimal import Decimal
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest.mock import Mock, patch

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from verify.kernel.model import KernelError
from verify.packs.erpnext.protocol import ErpWorld, ProfitFilters, Sale, SaleLine
from verify.packs.erpnext.world_bench import RESET_DOCTYPES, BenchWorld

SITE = "verify-e1.localhost"
POSTING = datetime(2026, 1, 2, 12)


class FakeQueue:
	name = "verify-e1:sale-posting"
	key = f"rq:queue:{name}"

	def __init__(self):
		self.count = 0
		self.started_job_registry = SimpleNamespace(get_job_ids=lambda *, cleanup: self.started)
		for registry in ("deferred", "scheduled", "failed"):
			setattr(self, f"{registry}_job_registry", SimpleNamespace(get_job_ids=lambda *, cleanup: []))
		self.started = []
		self.connection = SimpleNamespace(llen=lambda key: 0)

	@staticmethod
	def all(*, connection):
		return []


class FakeDB:
	def __init__(self):
		self.counts = dict.fromkeys(RESET_DOCTYPES, 0)
		self.commits = 0
		self.rollbacks = 0
		self.posted = False

	def count(self, doctype, filters=None):
		return self.counts.get(doctype, 0)

	def commit(self):
		self.commits += 1

	def rollback(self):
		self.rollbacks += 1

	def get_value(self, doctype, name, field):
		if doctype == "Warehouse":
			return "SHOP-A - TST"
		if (doctype, name, field) == ("Company", "Test Co", "default_currency"):
			return "MMK"
		if (doctype, name, field) == ("Sales Invoice", "SINV-0001", "docstatus"):
			return int(self.posted)
		raise AssertionError((doctype, name, field))

	def get_default(self, key):
		return {"currency_precision": "4", "float_precision": "3"}[key]


class FakeFrappe:
	def __init__(self, template):
		self.conf = {
			"bench_id": "verify-e1",
			"db_name": "verify_e1",
			"db_type": "mariadb",
			"redis_cache": "redis://test-cache",
			"redis_queue": "redis://test-queue",
			"khitmee_verify_bench": {
				"database": "verify_e1",
				"template": str(template),
				"counts": dict.fromkeys(RESET_DOCTYPES, 0),
				"customer": "Walk-in",
				"price_list": "Retail",
				"counter_sales": True,
			},
		}
		self.local = SimpleNamespace(initialised=False)
		self.db = FakeDB()
		self.queue = FakeQueue()
		self.session = SimpleNamespace(user="Administrator")
		self.report_calls = []
		self.status_checks = []
		self.sale_args = {}
		self.methods = {
			"frappe.utils.get_sites": lambda: [SITE],
			"frappe.utils.background_jobs.get_queue": lambda kind: self.queue,
			"frappe.utils.background_jobs.get_queues_timeout": lambda: {"sale-posting": 120},
			"frappe.utils.nowdate": lambda: POSTING.date().isoformat(),
			"khitmee_ops.api.sale_posting.enabled": lambda: True,
			"khitmee_ops.api.vouchers.submit_sale": self.submit_sale,
			"khitmee_ops.api.vouchers.get_sale_status": self.get_status,
			"khitmee_ops.profit_summary.query_profit": self.profit,
			"erpnext.accounts.report.gross_profit.gross_profit.execute": self.oracle,
		}

	def init(self, site, *, sites_path):
		self.local = SimpleNamespace(initialised=True, site=site, sites_path=sites_path)

	def destroy(self):
		self.local = SimpleNamespace(initialised=False)

	def connect(self):
		pass

	def clear_cache(self):
		pass

	def set_user(self, user):
		self.session.user = user

	def get_attr(self, method):
		return self.methods[method]

	_dict = dict

	def submit_sale(self, **kwargs):
		self.sale_args = kwargs
		return {"status": "pending", "request_id": "REQ-1"}

	def get_status(self, *, client_voucher_id):
		self.status_checks.append((client_voucher_id, self.db.commits, self.db.rollbacks))
		if len(self.status_checks) == 1:
			return {"status": "posting"}
		self.db.posted = True
		return {
			"status": "posted",
			"voucher_no": "SINV-0001",
			"receipt": {"posting_date": POSTING.date().isoformat()},
		}

	def profit(self, filters, *, user):
		self.report_calls.append((filters, self.session.user, user))
		return {"mode": "summary", "columns": [{"fieldname": "selling_amount"}], "data": [[12.125]]}

	def oracle(self, filters):
		self.report_calls.append((filters, self.session.user, self.session.user))
		return [{"fieldname": "selling_amount"}], [{"selling_amount": 12.125}]


class BenchWorldTests(unittest.TestCase):
	def setUp(self):
		temp = TemporaryDirectory()
		self.addCleanup(temp.cleanup)
		self.template = Path(temp.name) / "template.sql"
		self.template.touch()
		self.frappe = FakeFrappe(self.template)
		self.world = BenchWorld(SITE, frappe=self.frappe)
		self.world._bench_root = self.template.parent
		(self.template.parent / "sites").mkdir()
		self.restore = self.enterContext(patch.object(self.world, "_restore_template"))

	def test_frappe_uses_sites_directory_and_restores_caller_directory(self):
		caller = Path.cwd()
		directories = []
		with patch.object(self.frappe, "connect", side_effect=lambda: directories.append(Path.cwd())):
			self.world.reset()
		self.assertEqual(directories, [self.template.parent / "sites"] * 2)
		self.assertEqual(Path.cwd(), caller)

	def test_reset_fingerprint_mismatch_raises(self):
		self.restore.side_effect = lambda path: self.frappe.db.counts.update({"GL Entry": 1})
		with self.assertRaisesRegex(KernelError, "reset fingerprint mismatch"):
			self.world.reset()
		self.restore.assert_called_once_with(self.template)
		with self.assertRaisesRegex(KernelError, "needs a verified reset"):
			self.world.gl_entries()

	def test_nonempty_queue_after_reset_raises(self):
		self.restore.side_effect = lambda path: setattr(self.frappe.queue, "started", ["still-posting"])
		with self.assertRaisesRegex(KernelError, "Queues are not empty after reset"):
			self.world.reset()
		self.restore.assert_called_once()

	def test_active_job_blocks_restore(self):
		self.frappe.queue.count = 1
		with self.assertRaisesRegex(KernelError, "Queues are not empty before reset"):
			self.world.reset()
		self.restore.assert_not_called()

	def test_apply_waits_for_committed_background_sale(self):
		self.world.reset()
		line = SaleLine("ITEM-A", Decimal("1.5"), Decimal("10"))
		self.assertIsInstance(self.world, ErpWorld)
		result = self.world.apply(Sale("sale-1", "SHOP-A", POSTING, (line,) * 100))
		self.assertEqual(result, "SINV-0001")
		self.assertEqual(self.frappe.status_checks, [("sale-1", 1, 2), ("sale-1", 1, 3)])
		self.assertEqual(self.frappe.sale_args["displayed_terms"]["total"], "1500.0")

	def test_native_sale_uses_template_company_currency(self):
		self.world.reset()
		line = SaleLine("ITEM-A", Decimal(1), Decimal(10))
		sale = Sale("sale-1", "SHOP-A", POSTING, (line,))
		with patch.object(self.world, "_submit", return_value="SINV-0001") as submit:
			self.world._post_sale(self.frappe, sale)
		_, doctype, values = submit.call_args.args
		self.assertEqual(doctype, "Sales Invoice")
		self.assertEqual(values["currency"], "MMK")
		self.assertEqual(values["price_list_currency"], "MMK")
		self.assertEqual(values["conversion_rate"], 1)
		self.assertEqual(values["plc_conversion_rate"], 1)

	def test_serial_repost_drains_only_its_local_file_link_cleanup(self):
		self.world.reset()
		method = "frappe.model.delete_doc.delete_dynamic_links"
		cleanup = self.frappe.methods[method] = Mock()
		payload = {"site": SITE, "method": method, "kwargs": {"doctype": "File", "name": "repost-data"}}
		job = SimpleNamespace(
			func_name="frappe.utils.background_jobs.execute_job", kwargs=payload, delete=Mock()
		)
		other_job = SimpleNamespace(
			func_name=job.func_name, kwargs={**payload, "site": "verify-other.localhost"}, delete=Mock()
		)
		self.frappe.queue.jobs = [job, other_job]
		self.world._settle_repost_cleanup(self.frappe)
		cleanup.assert_called_once_with(doctype="File", name="repost-data")
		self.assertEqual(self.frappe.db.commits, 1)
		job.delete.assert_called_once()
		other_job.delete.assert_not_called()

	def test_failed_background_sale_invalidates_the_example(self):
		self.world.reset()
		self.frappe.methods["khitmee_ops.api.vouchers.get_sale_status"] = lambda **kw: {"status": "failed"}
		line = SaleLine("ITEM-A", Decimal(1), Decimal(10))
		with self.assertRaisesRegex(KernelError, "Background posting failed"):
			self.world.apply(Sale("sale-1", "SHOP-A", POSTING, (line,) * 100))
		with self.assertRaisesRegex(KernelError, "needs a verified reset"):
			self.world.snapshot()

	def test_reports_share_filters_user_and_native_precision(self):
		self.world.reset()
		filters = ProfitFilters(
			"Test Co",
			"2026-01-01",
			"2026-01-02",
			"SHOP-A",
			"Warehouse",
			"reporter@example.test",
			(("currency_precision", 4), ("float_precision", 3), ("include_returned_invoices", 1)),
		)
		actual = self.world.profit_query(filters)
		expected = self.world.oracle_profit(filters)
		self.assertEqual(actual, ({"selling_amount": Decimal("12.125")},))
		self.assertEqual(actual, expected)
		self.assertEqual(self.frappe.report_calls[0], self.frappe.report_calls[1])
		params, session, _ = self.frappe.report_calls[0]
		self.assertEqual(session, filters.user)
		self.assertEqual(params["warehouse"], "SHOP-A - TST")
		self.assertEqual(self.frappe.session.user, "Administrator")

	def test_import_does_not_attempt_to_load_frappe_or_erpnext(self):
		probe = """
import sys
class BlockBenchImports:
    def find_spec(self, fullname, path=None, target=None):
        if fullname.split(".")[0] in {"frappe", "erpnext", "khitmee_ops"}:
            raise AssertionError(fullname)
sys.meta_path.insert(0, BlockBenchImports())
sys.path.insert(0, sys.argv[1])
from verify.packs.erpnext.world_bench import BenchWorld
BenchWorld("verify-e1.localhost")
"""
		result = subprocess.run(
			[sys.executable, "-I", "-c", probe, str(TOOLS_DIR)], capture_output=True, text=True
		)
		self.assertEqual(result.returncode, 0, result.stderr)
