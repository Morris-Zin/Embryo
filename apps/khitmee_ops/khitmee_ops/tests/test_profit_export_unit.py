import csv
import importlib
import inspect
import json
import os
import shutil
import sqlite3
import sys
import tempfile
import threading
import types
import unittest
from datetime import date, datetime, timedelta
from pathlib import Path
from unittest.mock import Mock, patch

APP_ROOT = Path(__file__).resolve().parents[2]
if str(APP_ROOT) not in sys.path:
	sys.path.insert(0, str(APP_ROOT))

from khitmee_ops.api import profit_export
from khitmee_ops.khitmee_ops.report.fast_gross_profit import fast_gross_profit, invoice_batches, packed_parent_diagnostic
from khitmee_ops.khitmee_ops.report.fast_gross_profit.ledger_snapshot import ExportLedgerSnapshot
from khitmee_ops.profit_summary import budget, eligibility, export_service


class FakePermissionError(Exception):
	pass


class FakeValidationError(Exception):
	pass


class FakeDoesNotExistError(Exception):
	pass


class FakeDoc(dict):
	def __init__(self, fake, values):
		super().__init__(values)
		self._fake = fake

	def __getattr__(self, name):
		try:
			return self[name]
		except KeyError as error:
			raise AttributeError(name) from error

	def __setattr__(self, name, value):
		if name == "_fake":
			super().__setattr__(name, value)
		else:
			self[name] = value

	def insert(self, ignore_permissions=False):
		self._fake.register_doc(self)
		return self


class FakeAfterCommit:
	def __init__(self):
		self.callbacks = []

	def add(self, callback):
		self.callbacks.append(callback)

	def run(self):
		while self.callbacks:
			self.callbacks.pop(0)()


class FakeDB:
	def __init__(self, state):
		self.state = state
		self.after_commit = FakeAfterCommit()
		self.after_rollback = FakeAfterCommit()
		self.sql_calls = []
		self.update_sql = []
		self.commit_count = 0
		self.external_admission_lock = False
		self.admission_locks = 0
		self.row_count = 0

	def get_value(self, doctype, filters=None, fieldname=None, as_dict=False):
		if doctype == "User":
			return 1 if filters in self.state.active_users else 0
		if doctype == export_service.EXPORT_DOCTYPE and isinstance(filters, str):
			return self.state.docs.get(filters, {}).get(fieldname)
		return None

	def sql(self, query, params=None, as_dict=False):
		self.sql_calls.append((query, params, as_dict))
		if "GET_LOCK(" in query:
			if self.external_admission_lock:
				return [(0,)]
			self.admission_locks += 1
			return [(1,)]
		if "RELEASE_LOCK(" in query:
			self.admission_locks -= 1
			return [(1,)]
		if "SELECT ROW_COUNT()" in query:
			return [(self.row_count,)]
		if query.lstrip().upper().startswith("UPDATE"):
			self.update_sql.append((query, params))
			if "AND `status` = %s" in query and "AND `modified` = %s" in query:
				doc = self.state.docs[params[-3]]
				if doc.get("status") != params[-2] or doc.get("modified") != params[-1]:
					self.row_count = 0
					return []
				doc.update(status="Failed", active_dedupe_key=None, error=params[0], modified=params[1])
				self.row_count = 1
				return []
			if "`error` = %s" in query and "`status` = %s" not in query and "`status` = 'Completed'" not in query:
				doc = self.state.docs[params[-1]]
				if doc.get("status") != "Failed":
					self.row_count = 0
					return []
				doc.update(error=params[0], modified=params[1])
				self.row_count = 1
				return []
			doc = self.state.docs[params[-1]]
			if "AND `status` = 'Running'" in query and doc.get("status") != "Running":
				self.row_count = 0
				return []
			status = "Completed" if "`status` = 'Completed'" in query else params[0]
			doc.update(status=status, modified=self.state.now)
			if "`active_dedupe_key` = NULL" in query:
				doc["active_dedupe_key"] = None
			if "`error` = %s" in query:
				doc["error"] = params[1]
			if status == "Completed":
				doc.update(artifact_published=1, exported_invoice_sha256=params[0], row_count=params[1])
			self.row_count = 1
			return []
		if "FOR UPDATE" in query and "Khitmee Profit Export Log" in query:
			if "WHERE `name`" in query:
				doc = self.state.docs.get(params[0])
				return [doc] if doc else []
			active = [
				doc for doc in self.state.docs.values()
				if doc.get("active_dedupe_key") and doc["status"] in {"Queued", "Running"}
			]
			return sorted(active, key=lambda doc: doc["active_dedupe_key"] != params[0])[:1]
		if "FROM `tabDocShare`" in query:
			return list(self.state.docshares)
		if "FROM `tabSales Invoice`" in query:
			names = self.state.invoice_names
			if "`name` IN (" in query:
				placeholders = query.split("`name` IN (", 1)[1].split(")", 1)[0]
				bound_names = set(params[-placeholders.count("%s"):])
				names = sorted(bound_names.intersection(names))
			return [{"name": name} for name in names]
		return []

	def commit(self):
		self.commit_count += 1
		self.after_rollback.callbacks.clear()
		self.after_commit.run()

	def rollback(self):
		self.rollback_count = getattr(self, "rollback_count", 0) + 1
		self.after_commit.callbacks.clear()
		self.after_rollback.run()


class FakeState:
	def __init__(self):
		self.active_users = {"owner", "other"}
		self.docs = {}
		self.docshares = []
		self.invoice_names = ["SI-1"]
		self.roles = ["Accounts User"]
		self.can_export = True
		self.user_permissions = {}
		self.match_conditions = ""
		self.now = datetime(2026, 2, 1, 12, 0, 0)
		self.expired_docs = []


class FakeFrappe(types.ModuleType):
	def __init__(self, state, export_dir):
		super().__init__("frappe")
		self.__path__ = []
		self.state = state
		self.export_dir = export_dir
		self.conf = {"encryption_key": "test-export-signing-secret"}
		self.session = types.SimpleNamespace(user="owner")
		self.db = FakeDB(state)
		self.docs = state.docs
		self.enqueued = []
		self.generated_names = 0
		self.PermissionError = FakePermissionError
		self.ValidationError = FakeValidationError
		self.DoesNotExistError = FakeDoesNotExistError

	def set_user(self, user):
		self.session.user = user

	def get_roles(self, user=None):
		return list(self.state.roles)

	def get_doc(self, doctype_or_dict, name=None):
		if isinstance(doctype_or_dict, dict):
			return FakeDoc(self, dict(doctype_or_dict))
		doc = self.docs.get(name)
		if doc is None:
			raise FakeDoesNotExistError(name)
		return doc

	def register_doc(self, doc):
		if not doc.get("name"):
			self.generated_names += 1
			doc["name"] = f"EXP-{self.generated_names:05d}"
		doc.setdefault("modified", self.state.now)
		self.docs[doc["name"]] = doc
		return doc

	def get_all(self, doctype, filters=None, fields=None):
		return list(self.state.expired_docs)

	def enqueue(self, method, **kwargs):
		self.enqueued.append((method, kwargs))

	def get_site_path(self, *parts):
		path = os.path.join(self.export_dir, *parts[:-1]) if parts and parts[-1] == export_service.EXPORT_DIRECTORY else self.export_dir
		if parts and parts[-1] == export_service.EXPORT_DIRECTORY:
			path = os.path.join(self.export_dir, export_service.EXPORT_DIRECTORY)
		return path

	def whitelist(self, *args, **kwargs):
		return lambda function: function


def install_fake_frappe(export_dir):
	state = FakeState()
	frappe_module = FakeFrappe(state, export_dir)

	permissions_module = types.ModuleType("frappe.permissions")
	permissions_module.can_export = lambda *args, **kwargs: state.can_export
	permissions_module.get_user_permissions = lambda user=None: dict(state.user_permissions)

	utils_module = types.ModuleType("frappe.utils")
	utils_module.now_datetime = lambda: state.now
	utils_module.add_days = lambda value, days: value + timedelta(days=days)
	utils_module.cint = lambda value: int(value or 0)
	utils_module.nowdate = lambda: state.now.date().isoformat()

	desk_module = types.ModuleType("frappe.desk")
	desk_module.__path__ = []
	reportview_module = types.ModuleType("frappe.desk.reportview")
	reportview_module.build_match_conditions = lambda doctype: state.match_conditions

	commands_module = types.ModuleType("frappe.commands")
	commands_module.pass_context = lambda function: function

	modules = {
		"frappe": frappe_module,
		"frappe.permissions": permissions_module,
		"frappe.utils": utils_module,
		"frappe.desk": desk_module,
		"frappe.desk.reportview": reportview_module,
		"frappe.commands": commands_module,
	}
	for name, module in modules.items():
		sys.modules[name] = module
	frappe_module.permissions = permissions_module
	frappe_module.utils = utils_module
	return frappe_module, state, modules


class ExportServiceTestCase(unittest.TestCase):
	def setUp(self):
		self.tempdir = tempfile.mkdtemp(prefix="khitmee-export-test-")
		self.export_root = os.path.join(self.tempdir, "private")
		os.makedirs(self.export_root, exist_ok=True)
		self.module_snapshot = {name: sys.modules.get(name) for name in list(sys.modules) if name == "frappe" or name.startswith("frappe.")}
		self.fake, self.state, self.installed_modules = install_fake_frappe(self.export_root)
		self.old_service_frappe = export_service.frappe
		self.old_api_frappe = profit_export.frappe
		self.old_budget_frappe = budget.frappe
		self.old_eligibility_frappe = eligibility.frappe
		export_service.frappe = self.fake
		profit_export.frappe = self.fake
		budget.frappe = self.fake
		eligibility.frappe = self.fake

		self.authorize_patcher = patch.object(export_service, "authorize_profit_request", return_value=None)
		self.fingerprint_patcher = patch.object(export_service, "compute_permission_fingerprint", return_value="fp")
		self.restricted_patcher = patch.object(export_service, "has_restricted_match_conditions", return_value=False)
		self.digest_patcher = patch.object(
			export_service,
			"compute_exported_invoice_digest",
			return_value=("digest", ["SI-1"], False),
		)
		self.heartbeat_patcher = patch.object(export_service, "_start_export_heartbeat", return_value=None)
		self.authorize = self.authorize_patcher.start()
		self.fingerprint = self.fingerprint_patcher.start()
		self.restricted = self.restricted_patcher.start()
		self.digest = self.digest_patcher.start()
		self.start_heartbeat = self.heartbeat_patcher.start()
		for patcher in (
			self.authorize_patcher,
			self.fingerprint_patcher,
			self.restricted_patcher,
			self.digest_patcher,
			self.heartbeat_patcher,
		):
			self.addCleanup(patcher.stop)
		self.addCleanup(self.restore_modules)
		self.addCleanup(shutil.rmtree, self.tempdir, True)

	def restore_modules(self):
		export_service.frappe = self.old_service_frappe
		profit_export.frappe = self.old_api_frappe
		budget.frappe = self.old_budget_frappe
		eligibility.frappe = self.old_eligibility_frappe
		for name in list(sys.modules):
			if name == "frappe" or name.startswith("frappe."):
				if name in self.module_snapshot and self.module_snapshot[name] is not None:
					sys.modules[name] = self.module_snapshot[name]
				else:
					sys.modules.pop(name, None)

	def make_log(self, **overrides):
		export_uuid = overrides.pop("export_uuid", "11111111-2222-3333-4444-555555555555")
		values = {
			"name": "EXP-TEST",
			"doctype": export_service.EXPORT_DOCTYPE,
			"requested_by": "owner",
			"filters_json": json.dumps({"company": "Company", "from_date": "2026-01-01", "to_date": "2026-01-31"}),
			"filters_hash": "hash",
			"source": "ui",
			"status": "Completed",
			"active_dedupe_key": None,
			"export_uuid": export_uuid,
			"permission_fingerprint": "fp",
			"artifact_published": 1,
			"exported_invoice_sha256": "digest",
			"row_count": 2,
			"expires_at": self.state.now + timedelta(hours=1),
			"error": None,
		}
		values.update(overrides)
		return self.fake.register_doc(FakeDoc(self.fake, values))

	def artifact_path(self, export_uuid="11111111-2222-3333-4444-555555555555"):
		directory = os.path.join(self.export_root, export_service.EXPORT_DIRECTORY)
		os.makedirs(directory, exist_ok=True)
		return os.path.join(directory, f"{export_uuid}.csv")

	def write_artifact(self, body=b"invoice,amount\nSI-1,10\n"):
		path = self.artifact_path()
		with open(path, "wb") as artifact:
			artifact.write(body)
		return path

	def make_heartbeat_harness(self, doc, failures):
		connections = []
		now = [0]

		class Cursor:
			def __init__(self):
				self.rowcount = 0

			def execute(self, query, params):
				if failures:
					raise failures.pop(0)
				self.rowcount = 0
				if doc["status"] == "Running" and params[1] == doc["name"]:
					doc["modified"] = params[0]
					self.rowcount = 1

			def close(self):
				pass

		class Connection:
			def __init__(self):
				self.commits = 0
				self.closed = False

			def cursor(self):
				return Cursor()

			def commit(self):
				self.commits += 1

			def rollback(self):
				pass

			def close(self):
				self.closed = True

		class Database:
			def __init__(self):
				self._conn = self.get_connection()
				self.close_called = False

			def get_connection(self):
				connection = Connection()
				connections.append(connection)
				return connection

			def close(self):
				self.close_called = True

		database = Database()
		heartbeat = export_service._ExportHeartbeat(
			doc["name"], database, now=lambda: self.state.now, monotonic=lambda: now[0]
		)
		return heartbeat, database, connections, now

	def download(self, name="EXP-TEST"):
		return profit_export.download_export(name)


class TestEnqueueAndWorker(ExportServiceTestCase):
	def test_enqueue_binds_session_user_and_schedules_rq_only_after_commit(self):
		result = export_service.enqueue_profit_csv_export({"company": "Company", "from_date": "2026-01-01"})

		self.assertFalse(result["deduplicated"])
		doc = self.fake.get_doc(export_service.EXPORT_DOCTYPE, result["export_log_name"])
		self.assertEqual(doc["requested_by"], "owner")
		self.assertEqual(doc["source"], "ui")
		self.assertEqual(doc["status"], "Queued")
		self.assertEqual(doc["artifact_published"], 0)
		self.assertIsNone(doc["exported_invoice_sha256"])
		self.assertEqual(doc["active_dedupe_key"], f"owner:{doc['filters_hash']}")
		self.assertEqual(self.fake.enqueued, [])
		self.assertEqual(self.fake.db.admission_locks, 1)

		self.fake.db.commit()
		self.assertEqual(self.fake.db.admission_locks, 0)
		self.assertEqual(self.fake.enqueued[0][0], "khitmee_ops.profit_summary.export_service.run_profit_csv_export")
		self.assertEqual(self.fake.enqueued[0][1]["export_log_name"], result["export_log_name"])
		self.assertEqual(self.fake.enqueued[0][1]["job_id"], doc["export_uuid"])

	def test_permission_names_accept_frappe_user_permission_doc_shape(self):
		self.assertEqual(
			export_service._permission_names({"Company": [{"doc": "Company B"}, {"doc": "Company A"}]}, "Company"),
			["Company A", "Company B"],
		)

	def test_rq_activity_uses_deterministic_status_before_scanning_legacy_jobs(self):
		background_jobs = types.ModuleType("frappe.utils.background_jobs")
		background_jobs.get_job_status = lambda job_id: "failed"
		sys.modules["frappe.utils.background_jobs"] = background_jobs

		with patch.object(export_service, "_scan_rq_for_export") as scan:
			self.assertFalse(export_service._rq_job_is_active("export-uuid", "EXP-TEST"))
		scan.assert_not_called()

		background_jobs.get_job_status = lambda job_id: None
		with patch.object(export_service, "_scan_rq_for_export", return_value=True) as scan:
			self.assertTrue(export_service._rq_job_is_active("export-uuid", "EXP-TEST"))
		scan.assert_called_once_with("EXP-TEST")

	def test_rq_scan_matches_the_nested_export_log_argument(self):
		job = types.SimpleNamespace(kwargs={"kwargs": {"export_log_name": "EXP-TEST"}})
		other_job = types.SimpleNamespace(kwargs={"kwargs": {"export_log_name": "EXP-OTHER"}})
		background_jobs = types.ModuleType("frappe.utils.background_jobs")
		background_jobs.get_queue = lambda queue: types.SimpleNamespace(jobs=[other_job])
		background_jobs.get_running_jobs_in_queue = lambda queue: [job]
		sys.modules["frappe.utils.background_jobs"] = background_jobs

		self.assertTrue(export_service._scan_rq_for_export("EXP-TEST"))
		self.assertFalse(export_service._scan_rq_for_export("EXP-MISSING"))

	def test_active_dedupe_key_reuses_queued_or_running_export(self):
		first = export_service.enqueue_profit_csv_export({"company": "Company"})
		self.fake.db.commit()

		second = export_service.enqueue_profit_csv_export({"company": "Company"})

		self.assertTrue(second["deduplicated"])
		self.assertEqual(second["export_log_name"], first["export_log_name"])
		self.fake.db.commit()
		self.assertEqual(len(self.fake.enqueued), 1)

	def test_abandoned_running_export_no_longer_blocks_a_different_export(self):
		first = export_service.enqueue_profit_csv_export({"company": "Company"})
		self.fake.db.commit()
		doc = self.fake.docs[first["export_log_name"]]
		doc.update(
			status="Running",
			modified=self.state.now - timedelta(
				seconds=export_service.EXPORT_HEARTBEAT_STALE_SECONDS + 1
			),
		)
		self.fake.set_user("other")

		second = export_service.enqueue_profit_csv_export({"company": "Company"})

		self.assertFalse(second["deduplicated"])
		self.assertNotEqual(second["export_log_name"], first["export_log_name"])
		self.assertEqual(doc["status"], "Failed")
		self.assertEqual(doc["error"], export_service.ABANDONED_WORKER_REASON)
		self.assertIsNone(doc["active_dedupe_key"])

	def test_identical_request_after_abandonment_creates_a_new_export(self):
		first = export_service.enqueue_profit_csv_export({"company": "Company"})
		self.fake.db.commit()
		doc = self.fake.docs[first["export_log_name"]]
		doc.update(
			status="Running",
			modified=self.state.now - timedelta(
				seconds=export_service.EXPORT_HEARTBEAT_STALE_SECONDS + 1
			),
		)

		second = export_service.enqueue_profit_csv_export({"company": "Company"})

		self.assertFalse(second["deduplicated"])
		self.assertNotEqual(second["export_log_name"], first["export_log_name"])
		self.assertEqual(doc["status"], "Failed")
		self.assertEqual(doc["error"], export_service.ABANDONED_WORKER_REASON)

	def test_live_running_export_still_blocks_and_deduplicates_within_timeout(self):
		first = export_service.enqueue_profit_csv_export({"company": "Company"})
		self.fake.db.commit()
		doc = self.fake.docs[first["export_log_name"]]
		doc.update(
			status="Running",
			modified=self.state.now - timedelta(seconds=export_service.EXPORT_TIMEOUT_SECONDS - 1),
		)

		second = export_service.enqueue_profit_csv_export({"company": "Company"})
		self.assertTrue(second["deduplicated"])
		self.assertEqual(second["export_log_name"], first["export_log_name"])
		self.fake.db.commit()

		self.fake.set_user("other")
		with self.assertRaises(export_service.ProfitExportBusyError):
			export_service.enqueue_profit_csv_export({"company": "Company"})
		self.fake.db.rollback()
		self.assertEqual(doc["status"], "Running")

	def test_live_sync_export_that_heartbeats_is_not_retired_past_timeout(self):
		doc = self.make_log(status="Queued", artifact_published=0, exported_invoice_sha256=None, row_count=0)
		self.start_heartbeat.return_value = types.SimpleNamespace(close=lambda: None, raise_if_failed=lambda: None)
		recovery_results = []

		def write(filters, path, **kwargs):
			Path(path).write_text("Invoice\nSI-1\n", encoding="utf-8")
			self.state.now += timedelta(seconds=export_service.EXPORT_HEARTBEAT_STALE_SECONDS + 1)
			doc["modified"] = self.state.now - timedelta(seconds=export_service.EXPORT_HEARTBEAT_INTERVAL_SECONDS)
			recovery_results.append(export_service._recover_abandoned_export(dict(doc)))
			return 1

		with patch.object(export_service, "write_profit_csv", side_effect=write):
			export_service.run_profit_csv_export(doc["name"])

		self.assertEqual(recovery_results, [False])
		self.start_heartbeat.assert_called_once_with(doc["name"])
		self.assertEqual(doc["status"], "Completed")

	def test_export_heartbeat_updates_only_a_running_export(self):
		stale_modified = self.state.now - timedelta(seconds=export_service.EXPORT_HEARTBEAT_INTERVAL_SECONDS)
		doc = self.make_log(status="Running", artifact_published=0, modified=stale_modified)

		class Cursor:
			def __init__(self):
				self.rowcount = 0

			def execute(self, query, params):
				self.rowcount = 0
				if doc["status"] == "Running" and params[1] == doc["name"]:
					doc["modified"] = params[0]
					self.rowcount = 1

			def close(self):
				pass

		class Connection:
			def __init__(self):
				self.cursor_instance = Cursor()
				self.commits = 0

			def cursor(self):
				return self.cursor_instance

			def commit(self):
				self.commits += 1

			def rollback(self):
				pass

		connection = Connection()
		database = types.SimpleNamespace(_conn=connection, close=lambda: None)
		heartbeat = export_service._ExportHeartbeat(doc["name"], database, now=lambda: self.state.now)

		self.assertEqual(heartbeat.beat(), 1)
		self.assertEqual(doc["modified"], self.state.now)
		self.assertEqual(connection.commits, 1)

		doc["status"] = "Failed"
		self.assertEqual(heartbeat.beat(), 0)
		self.assertEqual(doc["modified"], self.state.now)
		self.assertFalse(heartbeat._run_iteration())
		self.assertTrue(heartbeat.terminal)
		self.assertIsNone(heartbeat.failure)
		heartbeat.close()

	def test_transient_heartbeat_error_reconnects_and_renews(self):
		doc = self.make_log(status="Running", artifact_published=0)
		heartbeat, database, connections, _ = self.make_heartbeat_harness(doc, [TimeoutError("lock timeout")])

		self.assertTrue(heartbeat._run_iteration())

		self.assertEqual(len(connections), 2)
		self.assertTrue(connections[0].closed)
		self.assertIsNotNone(heartbeat.failure_started_at)
		self.assertIsNone(heartbeat.failure)

		self.assertTrue(heartbeat._run_iteration())

		self.assertEqual(doc["modified"], self.state.now)
		self.assertIsNone(heartbeat.failure_started_at)
		self.assertIsNone(heartbeat.last_error)
		self.assertIsNone(heartbeat.failure)
		heartbeat.close()
		self.assertTrue(database.close_called)

	def test_persistent_heartbeat_failure_becomes_worker_failure(self):
		doc = self.make_log(status="Running", artifact_published=0)
		failures = [TimeoutError("lock timeout"), TimeoutError("connection dropped")]
		heartbeat, _, _, now = self.make_heartbeat_harness(doc, failures)

		self.assertTrue(heartbeat._run_iteration())
		self.assertIsNone(heartbeat.failure)
		now[0] = export_service.EXPORT_HEARTBEAT_FAILURE_SECONDS + 1

		self.assertFalse(heartbeat._run_iteration())

		self.assertIsInstance(heartbeat.failure, export_service.ProfitExportHeartbeatError)
		with self.assertRaisesRegex(export_service.ProfitExportHeartbeatError, export_service.EXPORT_HEARTBEAT_FAILURE_REASON):
			heartbeat.raise_if_failed()
		heartbeat.close()

	def test_worker_self_fails_when_heartbeat_failure_is_persistent(self):
		doc = self.make_log(status="Queued", artifact_published=0)

		heartbeat, _, _, heartbeat_now = self.make_heartbeat_harness(doc, [])
		heartbeat_now[0] = export_service.EXPORT_HEARTBEAT_FAILURE_SECONDS + 1
		self.start_heartbeat.return_value = heartbeat

		def write(filters, path, **kwargs):
			Path(path).write_text("Invoice\nSI-1\n", encoding="utf-8")
			return 1

		with patch.object(export_service, "write_profit_csv", side_effect=write), self.assertRaisesRegex(
			export_service.ProfitExportHeartbeatError, export_service.EXPORT_HEARTBEAT_FAILURE_REASON
		):
			export_service.run_profit_csv_export(doc["name"])

		self.assertEqual(doc["status"], "Failed")
		self.assertEqual(doc["error"], export_service.EXPORT_HEARTBEAT_FAILURE_REASON)
		self.assertFalse(os.path.exists(self.artifact_path()))

	def test_blocked_heartbeat_update_is_judged_on_worker_clock(self):
		doc = self.make_log(status="Running", artifact_published=0)
		entered = threading.Event()
		release = threading.Event()
		now = [0]

		class Cursor:
			rowcount = 0

			def execute(self, query, params):
				entered.set()
				release.wait()
				doc["modified"] = params[0]
				self.rowcount = 1

			def close(self):
				pass

		class Connection:
			def cursor(self):
				return Cursor()

			def commit(self):
				pass

			def rollback(self):
				pass

		database = types.SimpleNamespace(_conn=Connection(), close=lambda: None)
		heartbeat = export_service._ExportHeartbeat(doc["name"], database, now=lambda: self.state.now, monotonic=lambda: now[0])
		heartbeat.start()
		try:
			self.assertTrue(entered.wait(2))
			now[0] = export_service.EXPORT_HEARTBEAT_FAILURE_SECONDS + 1
			with self.assertRaisesRegex(
				export_service.ProfitExportHeartbeatError, export_service.EXPORT_HEARTBEAT_FAILURE_REASON
			):
				heartbeat.raise_if_failed()
		finally:
			release.set()
			heartbeat.close()

	def test_missing_rq_job_recovers_an_old_queued_export(self):
		first = export_service.enqueue_profit_csv_export({"company": "Company"})
		self.fake.db.commit()
		doc = self.fake.docs[first["export_log_name"]]
		doc["modified"] = self.state.now - timedelta(seconds=export_service.EXPORT_RECOVERY_GRACE_SECONDS + 1)
		self.fake.set_user("other")

		with patch.object(export_service, "_rq_job_is_active", return_value=False):
			second = export_service.enqueue_profit_csv_export({"company": "Company"})

		self.assertFalse(second["deduplicated"])
		self.assertNotEqual(second["export_log_name"], first["export_log_name"])
		self.assertEqual(doc["status"], "Failed")
		self.assertEqual(doc["error"], export_service.ABANDONED_QUEUE_REASON)

	def test_live_rq_job_still_blocks_after_enqueue_grace(self):
		first = export_service.enqueue_profit_csv_export({"company": "Company"})
		self.fake.db.commit()
		doc = self.fake.docs[first["export_log_name"]]
		doc["modified"] = self.state.now - timedelta(seconds=export_service.EXPORT_RECOVERY_GRACE_SECONDS + 1)
		self.fake.set_user("other")

		with patch.object(export_service, "_rq_job_is_active", return_value=True), self.assertRaises(
			export_service.ProfitExportBusyError
		):
			export_service.enqueue_profit_csv_export({"company": "Company"})
		self.fake.db.rollback()
		self.assertEqual(doc["status"], "Queued")

	def test_recovery_conditional_update_loses_to_a_completed_worker(self):
		stale_modified = self.state.now - timedelta(
			seconds=export_service.EXPORT_HEARTBEAT_STALE_SECONDS + 1
		)
		doc = self.make_log(
			status="Running",
			artifact_published=0,
			active_dedupe_key="owner:hash",
			modified=stale_modified,
		)
		seen = dict(doc)
		doc.update(status="Completed", active_dedupe_key=None, modified=self.state.now)

		self.assertTrue(export_service._recover_abandoned_export(seen))

		self.assertEqual(self.fake.db.row_count, 0)
		self.assertEqual(doc["status"], "Completed")
		update_sql, params = self.fake.db.update_sql[-1]
		self.assertIn("AND `status` = %s", update_sql)
		self.assertIn("AND `modified` = %s", update_sql)
		self.assertEqual(params[-2:], ("Running", stale_modified))

	def test_late_completion_cannot_overwrite_a_recovered_failure(self):
		doc = self.make_log(
			status="Failed",
			artifact_published=0,
			active_dedupe_key=None,
			error=export_service.ABANDONED_WORKER_REASON,
		)
		artifact_path = self.write_artifact()

		with patch.object(export_service, "_log_export_diagnostic") as log:
			completed = export_service._commit_completed_export(doc["name"], "digest", 2)

		self.assertFalse(completed)
		log.assert_called_once()
		self.assertIn(export_service.FENCED_COMPLETION_DIAGNOSTIC, log.call_args.args[0])
		self.assertEqual(doc["status"], "Failed")
		self.assertEqual(doc["artifact_published"], 0)
		self.assertIn(export_service.ABANDONED_WORKER_REASON, doc["error"])
		self.assertIn(export_service.FENCED_COMPLETION_DIAGNOSTIC, doc["error"])
		self.assertFalse(os.path.exists(artifact_path))
		completion_update, _ = self.fake.db.update_sql[0]
		self.assertIn("AND `status` = 'Running'", completion_update)

	def test_one_slot_bounds_queued_and_running_exports_across_requesters(self):
		first = export_service.enqueue_profit_csv_export({"company": "Company"})
		self.fake.db.commit()
		doc = self.fake.docs[first["export_log_name"]]

		for status in ("Queued", "Running"):
			with self.subTest(status=status):
				doc["status"] = status
				self.fake.set_user("other")
				with self.assertRaises(export_service.ProfitExportBusyError) as denied:
					export_service.enqueue_profit_csv_export({"company": "Company"})
				self.assertEqual(denied.exception.http_status_code, 429)
				self.assertEqual(len(self.fake.docs), 1)
				self.fake.db.rollback()
				self.assertEqual(self.fake.db.admission_locks, 0)

		doc.update(status="Completed", active_dedupe_key=None)
		second = export_service.enqueue_profit_csv_export({"company": "Company"})
		self.assertNotEqual(second["export_log_name"], first["export_log_name"])
		self.assertEqual(self.fake.docs[second["export_log_name"]]["requested_by"], "other")

	def test_concurrent_admission_fails_without_queueing_or_waiting(self):
		self.fake.db.external_admission_lock = True
		with self.assertRaises(export_service.ProfitExportBusyError):
			export_service.enqueue_profit_csv_export({"company": "Company"})
		self.assertEqual(self.fake.docs, {})
		self.assertEqual(self.fake.enqueued, [])

	def test_dispatch_failure_releases_slot_for_retry(self):
		first = export_service.enqueue_profit_csv_export({"company": "Company"})
		with patch.object(self.fake, "enqueue", side_effect=OSError("RQ unavailable")), self.assertRaises(OSError):
			self.fake.db.commit()
		doc = self.fake.docs[first["export_log_name"]]
		self.assertEqual(doc["status"], "Failed")
		self.assertIsNone(doc["active_dedupe_key"])
		self.assertEqual(self.fake.db.admission_locks, 0)

		second = export_service.enqueue_profit_csv_export({"company": "Company"})
		self.assertNotEqual(second["export_log_name"], first["export_log_name"])

	def test_cli_inline_claim_does_not_dispatch_a_second_copy(self):
		result = export_service.enqueue_profit_csv_export_for_user({"company": "Company"}, "owner")
		with patch.object(export_service, "write_profit_csv", side_effect=OSError("stop before publish")), self.assertRaises(OSError):
			export_service.run_profit_csv_export(result["export_log_name"])
		self.assertEqual(self.fake.enqueued, [])
		self.assertEqual(self.fake.docs[result["export_log_name"]]["status"], "Failed")

	def test_status_is_small_and_bound_to_requester_and_scope(self):
		self.make_log()
		result = export_service.get_profit_csv_export_status("EXP-TEST")
		self.assertEqual(result, {
			"export_log_name": "EXP-TEST", "status": "Completed", "deduplicated": False,
			"expires_at": "2026-02-01 13:00:00", "artifact_published": 1,
		})
		self.fake.set_user("other")
		with self.assertRaises(FakePermissionError):
			export_service.get_profit_csv_export_status("EXP-TEST")
		self.fake.set_user("owner")
		self.fingerprint.return_value = "changed"
		with self.assertRaises(FakePermissionError):
			export_service.get_profit_csv_export_status("EXP-TEST")

	def test_invoice_csv_writer_preserves_phase_one_then_phase_zero_then_total_order(self):
		columns = [
			{"fieldname": "sales_invoice", "label": "Invoice"},
			{"fieldname": "selling_amount", "label": "Selling"},
		]
		rows = [
			{"sales_invoice": "SI-MAIN-2", "selling_amount": 100, "indent": 1},
			{"sales_invoice": "SI-MAIN-1", "selling_amount": 2.5, "indent": 1},
			{"sales_invoice": "SI-UNABSORBED-RETURN", "selling_amount": -7.5, "indent": 1},
		]
		path = os.path.join(self.tempdir, "profit.csv")
		with patch.object(invoice_batches, "iter_invoice_detail_batches", return_value=[(columns, rows[:2]), (columns, rows[2:])]), patch.object(
			fast_gross_profit, "invoice_total_row",
			side_effect=lambda filters, selling, buying: {"sales_invoice": "Total", "selling_amount": selling},
		):
			row_count = export_service.write_profit_csv({"group_by": "Invoice", "currency": "MMK"}, path)

		with open(path, newline="", encoding="utf-8") as csv_file:
			written = list(csv.reader(csv_file))
		self.assertEqual(row_count, 4)
		self.assertEqual([row[0] for row in written], ["Invoice", "SI-MAIN-2", "SI-MAIN-1", "SI-UNABSORBED-RETURN", "Total"])
		self.assertEqual(written[-1], ["Total", "95.0"])

	def test_queued_invoice_direct_projection_preserves_bytes_and_falls_back(self):
		class Row(dict):
			__getattr__ = dict.get
			__setattr__ = dict.__setitem__

		names = {
			"invoice_or_item": "sales_invoice", "base_amount": "selling_amount", "base_rate": "avg._selling_rate",
			"buying_rate": "valuation_rate", "gross_profit_percent": "gross_profit_%",
		}
		groups = [
			"invoice_or_item", "customer", "customer_group", "customer_name", "posting_date", "item_code",
			"item_name", "item_group", "brand", "description", "warehouse", "qty", "base_rate",
			"buying_rate", "base_amount", "buying_amount", "gross_profit", "gross_profit_percent", "project",
		]
		stock = types.SimpleNamespace(
			get_column_names=lambda: {name: names.get(name, name) for name in groups},
			get_columns=lambda *_: [
				{"label": field, "fieldname": field}
				for field in (
					"sales_invoice", "posting_date", "description", "brand", "customer", "customer_name",
					"avg._selling_rate", "valuation_rate", "selling_amount", "buying_amount", "currency",
				)
			],
		)
		keys = [(1, "SI-1", 0), (0, "RET-1", 0)]
		final_totals = []
		original_iter = invoice_batches.iter_invoice_detail_batches
		original_total = fast_gross_profit.invoice_total_row

		def total(filters, selling, buying):
			final_totals.append((selling, buying))
			return original_total(filters, selling, buying)

		def run(flag, *, restricted=False, alias=False, snapshot=True, ready=True, empty=False, heartbeat_cutoff=None):
			kinds, heartbeat_calls, options = [], [], []
			self.fake.conf["khitmee_export_direct_csv_projection"] = flag
			log_name = f"EXP-{len(self.state.docs)}"
			doc = self.make_log(
				name=log_name, status="Queued", artifact_published=0,
				export_uuid=f"11111111-2222-3333-4444-{len(self.state.docs):012d}",
			)
			ledger = Mock(ready=ready) if snapshot else None
			heartbeat = Mock()
			def check_heartbeat():
				heartbeat_calls.append(True)
				if len(heartbeat_calls) == heartbeat_cutoff:
					raise RuntimeError("one-shot heartbeat failure")
			heartbeat.raise_if_failed.side_effect = check_heartbeat
			self.start_heartbeat.return_value = heartbeat

			def build(generator, _filters, *, invoice_phase=None, **_options):
				adjustment = True if restricted else None
				def item(sale, indent=1):
					return Row(
						indent=indent, invoice_or_item="=formula", posting_date=date(2026, 1, 2),
						brand="=-7", description='comma,"quote"\nline',
						base_amount=sale, buying_amount=-3.0, base_rate=sale, buying_rate=1.25,
						restricted_adjustment=adjustment,
					)
				if empty:
					generator.si_list = []
				elif invoice_phase == 1:
					row = item(1e16)
					generator.si_list = [row, row] if alias else [row]
				else:
					generator.si_list = [item(-1e16), item(1), item(12, indent=2)]
				generator._get_linked_return_match_conditions = lambda: "restricted" if restricted else ""

			def track(*args, **kwargs):
				options.append(kwargs)
				for batch_columns, data in original_iter(*args, **kwargs):
					kinds.append(type(data))
					yield batch_columns, data

			with (
				patch.object(self.fake, "_dict", Row, create=True),
				patch.object(self.fake, "get_cached_value", side_effect=lambda d, *_: {
					"Company": "THB", "Buying Settings": "Supplier Name", "Selling Settings": "Customer Name",
				}[d], create=True),
				patch.object(self.fake.db, "get_default", return_value=3, create=True),
				patch.object(fast_gross_profit, "frappe", self.fake),
				patch.object(fast_gross_profit, "standard_gross_profit", stock),
				patch.object(fast_gross_profit, "validate_date_range"),
				patch.object(fast_gross_profit.FastGrossProfitGenerator, "__init__", build),
				patch.object(fast_gross_profit, "invoice_total_row", side_effect=total),
				patch.object(invoice_batches, "_invoice_keys", return_value=[] if empty else keys),
				patch.object(invoice_batches, "iter_invoice_detail_batches", side_effect=track),
				patch.object(export_service, "_export_ledger_snapshot", return_value=ledger),
				patch.object(export_service, "print", create=True),
			):
				if heartbeat_cutoff is None:
					export_service.run_profit_csv_export(log_name)
				else:
					with self.assertRaisesRegex(RuntimeError, "one-shot heartbeat failure"):
						export_service.run_profit_csv_export(log_name)

			self.assertIs(invoice_batches.EXPORT_DIRECT_CSV.get(), False)
			heartbeat.close.assert_called_once()
			if ledger is not None:
				ledger.close.assert_called_once()
			tmp, final = map(Path, export_service.get_export_paths(doc["export_uuid"]))
			self.assertFalse(tmp.exists())
			if heartbeat_cutoff is None:
				self.assertEqual(doc["status"], "Completed")
				return final.read_bytes(), kinds, options, len(heartbeat_calls), final_totals[-1]
			self.assertEqual(doc["status"], "Failed")
			self.assertFalse(final.exists())
			return None, kinds, options, len(heartbeat_calls), None

		ordinary = run(False)
		active = run(True)
		direct = fast_gross_profit._InvoiceCsvRows
		self.assertEqual(active[0], ordinary[0])
		self.assertEqual(active[1], [direct, direct])
		self.assertIs(active[2][0]["_direct_csv"], True)
		self.assertEqual(active[3:], ordinary[3:])
		self.assertEqual(active[4], (1.0, -9.0))
		self.assertIn(b"'=formula", active[0])
		self.assertIn(b"2026-01-02", active[0])
		for flag, options, expected_types, request_direct in (
			("true", {}, [list, list], False),
			(True, {"snapshot": False}, [list, list], False),
			(True, {"ready": False}, [list, list], True),
			(True, {"alias": True}, [list, direct], True),
			(True, {"restricted": True}, [list, list], True),
			(True, {"empty": True}, [], True),
		):
			with self.subTest(flag=flag, options=options):
				control = run(False, **options)
				result = run(flag, **options)
				self.assertEqual(result[0], control[0])
				self.assertEqual(result[1], expected_types)
				self.assertIs(result[2][0].get("_direct_csv", False), request_direct)
		self.assertEqual(run(False, heartbeat_cutoff=4)[3], run(True, heartbeat_cutoff=4)[3])

	def test_invoice_csv_writer_uses_query_report_fieldname_fallback(self):
		columns = [
			{"fieldname": "sales_invoice", "label": "Sales Invoice"},
			{"label": "Brand", "fieldtype": "Link", "options": "Brand", "width": 100},
			{"label": "Net Unit-Price", "fieldtype": "Currency"},
			{},
		]
		rows = [{"sales_invoice": "ACC-SINV-2026-317799", "brand": "Phsar Select", "net_unit_price": 7, "3": "x"}]
		path = os.path.join(self.tempdir, "profit-brand.csv")
		with patch.object(invoice_batches, "iter_invoice_detail_batches", return_value=[(columns, rows)]), patch.object(
			fast_gross_profit, "invoice_total_row", return_value={"sales_invoice": "Total"},
		):
			row_count = export_service.write_profit_csv({"group_by": "Invoice", "currency": "MMK"}, path)

		with open(path, newline="", encoding="utf-8") as csv_file:
			written = list(csv.reader(csv_file))
		self.assertEqual(row_count, 2)
		self.assertEqual(
			written,
			[["Sales Invoice", "Brand", "Net Unit-Price", ""], ["ACC-SINV-2026-317799", "Phsar Select", "7", "x"], ["Total", "", "", ""]],
		)

	def test_invoice_csv_fetches_and_flushes_bounded_batches(self):
		batch_size = invoice_batches.EXPORT_INVOICE_BATCH_SIZE
		invoice_count = 3 * batch_size + 1
		columns = [{"fieldname": "sales_invoice"}]
		path = Path(self.tempdir) / "bounded.csv"
		keys_read = 0
		batch_sizes = []

		def keys(*args, **kwargs):
			nonlocal keys_read
			for index in range(invoice_count):
				keys_read += 1
				yield 1, f"SI-{index:04d}", 0

		def fetch(filters, *, invoice_ids, invoice_phase, invoice_row_limit):
			self.assertEqual(invoice_phase, 1)
			self.assertLessEqual(len(invoice_ids), batch_size)
			self.assertLessEqual(keys_read - sum(batch_sizes), batch_size + 1)
			if batch_sizes:
				self.assertGreater(path.stat().st_size, 0)
			self.assertEqual(
				invoice_row_limit,
				invoice_batches.MAX_SINGLE_FAMILY_ROWS if len(invoice_ids) == 1 else invoice_batches.INVOICE_BATCH_ROWS,
			)
			batch_sizes.append(len(invoice_ids))
			return columns, [{"sales_invoice": name} for name in invoice_ids] + [{"sales_invoice": "Total"}]

		with patch.object(invoice_batches, "_invoice_keys", side_effect=keys), patch.object(
			fast_gross_profit, "run_detail_gross_profit", side_effect=fetch
		), patch.object(fast_gross_profit, "validate_date_range"), patch.object(
			fast_gross_profit, "invoice_total_row", return_value={"sales_invoice": "Total"}
		):
			rows = export_service.write_profit_csv({"group_by": "Invoice", "currency": "MMK"}, path)

		self.assertEqual(batch_sizes, [batch_size, batch_size, batch_size, 1])
		self.assertEqual(rows, invoice_count + 1)
		with path.open(newline="", encoding="utf-8") as output:
			self.assertEqual(list(csv.reader(output)), [
				["sales_invoice"], *([f"SI-{index:04d}"] for index in range(invoice_count)), ["Total"],
			])

	def test_wider_export_batches_match_legacy_csv_bytes_across_days_and_phases(self):
		columns = [{"fieldname": field} for field in (
			"sales_invoice", "parent_invoice", "warehouse", "selling_amount", "buying_amount", "gross_profit",
		)]
		filters = {"group_by": "Invoice", "currency": "MMK", "from_date": "2026-01-01", "to_date": "2026-01-02"}
		invoices = [
			(1, f"SI-{day}-{index:04}", (("PACK", "W1", 90.015, 50), ("COMPONENT", "W2", 0, 0),
				("RETURN-ADJUSTED", "W2", 11.295, 3.125)))
			for day in ("02", "01") for index in range(260)
		]
		invoices.append((0, "RET-01", (("ITEM", "W1", -11.295, -3.125),)))
		fixture = {name: (phase, lines) for phase, name, lines in invoices}
		groups = []
		key_batch_sizes = []

		def fetch_wider_batch(filters, *, invoice_ids, invoice_phase, invoice_row_limit):
			rows = []
			for name in invoice_ids:
				phase, lines = fixture[name]
				self.assertEqual(phase, invoice_phase)
				rows.append({"sales_invoice": name, "indent": 0})
				for item, warehouse, selling, buying in lines:
					rows.append({
						"sales_invoice": item, "parent_invoice": name, "indent": 1,
						"warehouse": warehouse, "selling_amount": selling, "buying_amount": buying,
						"gross_profit": selling - buying,
					})
			if len(rows) > invoice_row_limit:
				raise fast_gross_profit.InvoiceBatchTooLarge()
			groups.append(tuple(invoice_ids))
			return columns, [*rows, {"sales_invoice": "Total"}]

		def wider_batch_keys(*args, **kwargs):
			key_batch_sizes.append(kwargs["batch_size"])
			yield from ((phase, name, 0) for phase, name, _ in invoices)

		legacy_path = Path(self.tempdir) / "legacy.csv"
		wider_path = Path(self.tempdir) / "wider.csv"
		with patch.object(invoice_batches, "_invoice_keys", side_effect=wider_batch_keys), patch.object(
			fast_gross_profit, "run_detail_gross_profit", side_effect=fetch_wider_batch
		), patch.object(fast_gross_profit, "validate_date_range"), patch.object(
			fast_gross_profit, "invoice_total_row",
			side_effect=lambda filters, selling, buying: {
				"sales_invoice": "Total", "selling_amount": selling,
				"buying_amount": buying, "gross_profit": selling - buying,
			},
		):
			with patch.object(invoice_batches, "EXPORT_INVOICE_BATCH_SIZE", 128):
				legacy_rows = export_service.write_profit_csv(filters, legacy_path)
			self.assertEqual(len(groups), 6)
			groups.clear()
			self.assertEqual(export_service.write_profit_csv(filters, wider_path), legacy_rows)
		self.assertEqual(key_batch_sizes, [128, invoice_batches.EXPORT_INVOICE_BATCH_SIZE])
		self.assertEqual([len(group) for group in groups], [256, 256, 8, 1])
		self.assertTrue(any("SI-02" in group[0] and "SI-01" in group[-1] for group in groups))
		self.assertEqual(wider_path.read_bytes(), legacy_path.read_bytes())

	def test_export_timing_counts_buffered_sql_and_stream_fetch_once(self):
		def buffered_query(self):
			return self._return_as_iterator()

		def stream_query_rows(self):
			yield 1

		db = types.SimpleNamespace()
		db.sql = types.MethodType(buffered_query, db)
		db._return_as_iterator = types.MethodType(stream_query_rows, db)
		timing = export_service._InvoiceExportTiming(db)
		with timing.measure("1", "build", sql=True):
			self.assertEqual(list(db.sql()), [1])
		timing.phase = "1"
		timing.record_batch(3, 8)
		with timing.measure("1", "write"):
			pass
		with timing.measure("final", "publish"):
			pass
		self.assertEqual(timing.phases["1"]["sql_calls"], 1)
		self.assertEqual(timing.phases["1"]["batches"], 1)
		self.assertEqual(timing.phases["1"]["rows"], 8)
		self.assertGreater(timing.phases["1"]["sql_seconds"], 0)
		self.assertGreater(timing.phases["final"]["publish_seconds"], 0)

	def test_invoice_sort_uses_ascending_invoice_tie_break(self):
		rows = [
			{"parent": "ACC-SINV-2026-317777", "posting_date": "2026-11-25", "posting_time": "10:00:00"},
			{"parent": "ACC-SINV-2026-317776", "posting_date": "2026-11-25", "posting_time": "10:00:00"},
		]

		ordered = fast_gross_profit.sort_invoice_rows_descending(rows)

		self.assertEqual(
			[row["parent"] for row in ordered],
			["ACC-SINV-2026-317776", "ACC-SINV-2026-317777"],
		)

	def test_export_service_exposes_whitelisted_enqueue_json_and_download_delegation(self):
		result = export_service.enqueue_profit_csv_export(json.dumps({"company": "Company", "from_date": "2026-01-01"}))
		self.assertFalse(result["deduplicated"])
		self.assertEqual(result["status"], "Queued")

		self.make_log()
		self.write_artifact(b"Sales Invoice,Brand\nSI-1,Phsar Select\n")
		response = export_service.download_profit_csv_export("EXP-TEST")
		self.assertEqual(response.status_code, 200)
		self.assertEqual(response.get_data(), b"Sales Invoice,Brand\nSI-1,Phsar Select\n")

		self.fake.set_user("other")
		forbidden = export_service.download_profit_csv_export("EXP-TEST")
		self.assertEqual(forbidden.status_code, 403)

		whitelisted = []

		def record_whitelist(*args, **kwargs):
			def decorator(function):
				whitelisted.append(function.__name__)
				return function

			return decorator

		self.fake.whitelist = record_whitelist
		importlib.reload(export_service)
		try:
			self.assertIn("enqueue_profit_csv_export", whitelisted)
			self.assertIn("download_profit_csv_export", whitelisted)
			self.assertIn("get_profit_csv_export_status", whitelisted)
		finally:
			export_service.frappe = self.fake

	def test_worker_finishes_snapshot_and_fences_renames_before_completion(self):
		doc = self.make_log(status="Queued", artifact_published=0, exported_invoice_sha256=None)
		self.fake.conf["khitmee_export_packed_parent_factored_diagnostic"] = True
		self.restricted.return_value = True
		self.fake.set_user("worker-runner")
		columns = [{"fieldname": "sales_invoice", "label": "Invoice"}]
		rows = [{"sales_invoice": "SI-1", "indent": 0}]
		self.digest.return_value = ("digest", ["SI-1", "SI-ELSEWHERE"], False)
		doc["filters_hash"] = export_service.compute_filters_hash(json.loads(doc["filters_json"]))
		temporary_path, final_path = export_service.get_export_paths(doc["export_uuid"])
		scope_tmp, scope_path = export_service._export_scope_paths(doc["export_uuid"])

		def batch(*args, **kwargs):
			self.assertEqual(self.fake.session.user, "owner")
			self.assertEqual(self.fake.db.commit_count, 1)
			self.assertIn("START TRANSACTION WITH CONSISTENT SNAPSHOT, READ ONLY", [call[0] for call in self.fake.db.sql_calls])
			self.assertFalse(os.path.exists(final_path))
			kwargs["export_scope"].include(["SI-1"])
			yield columns, rows

		original_replace = os.replace

		def replace(source, destination):
			self.assertEqual(self.fake.db.commit_count, 2)
			query, params, _ = self.fake.db.sql_calls[-1]
			self.assertIn("FOR UPDATE", query)
			self.assertEqual(params, (doc["name"],))
			original_replace(source, destination)

		with patch.object(invoice_batches, "iter_invoice_detail_batches", side_effect=batch) as runner, patch.object(
			fast_gross_profit, "invoice_total_row", return_value={"sales_invoice": "Total"}
		), patch.object(self.fake, "get_cached_value", return_value="MMK", create=True), patch.object(
			export_service.os, "replace", side_effect=replace
		), patch.object(
			packed_parent_diagnostic, "PackedParentDiagnostic"
		) as start_packed:
			export_service.run_profit_csv_export(doc["name"])

		start_packed.assert_not_called()
		self.assertEqual(self.fake.session.user, "worker-runner")
		runner.assert_called_once()
		self.assertEqual(runner.call_args.kwargs["invoice_ids"], ["SI-1", "SI-ELSEWHERE"])
		self.assertTrue(os.path.exists(final_path))
		self.assertFalse(os.path.exists(temporary_path))
		self.assertFalse(os.path.exists(scope_tmp))
		manifest = json.loads(Path(scope_path).read_bytes())
		self.assertEqual(manifest["scope"]["invoice_names"], ["SI-1"])
		self.assertEqual(manifest["scope"]["requested_by"], "owner")
		self.assertEqual(self.fake.db.commit_count, 3)
		completion_update, completion_params = self.fake.db.update_sql[-1]
		self.assertIn("`artifact_published` = 1", completion_update)
		self.assertIn("`exported_invoice_sha256` = %s", completion_update)
		self.assertIn("`active_dedupe_key` = NULL", completion_update)
		self.assertIn("`status` = 'Completed'", completion_update)
		self.assertEqual(completion_params[0], "digest")
		self.assertEqual(completion_params[1], 2)
		plain_sql = [call[0] for call in self.fake.db.sql_calls]
		self.assertIn("SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ", plain_sql)
		self.assertIn("START TRANSACTION WITH CONSISTENT SNAPSHOT, READ ONLY", plain_sql)
		self.fake.set_user("other")
		self.assertEqual(export_service.download_profit_csv_export(doc["name"]).status_code, 403)

	def test_worker_manifest_requires_visibility_of_absorbed_return_without_its_own_header(self):
		class Row(dict):
			__getattr__ = dict.get

		doc = self.make_log(status="Queued", artifact_published=0, exported_invoice_sha256=None)
		filters = {**json.loads(doc["filters_json"]), "sales_invoice": "SI-1", "currency": "MMK"}
		doc["filters_json"] = json.dumps(filters)
		doc["filters_hash"] = export_service.compute_filters_hash(filters)
		self.state.match_conditions = "`tabSales Invoice`.`customer` = 'allowed'"
		self.state.invoice_names = ["SI-1", "RET-1"]
		self.restricted.return_value = True

		def build(generator, filters, *, invoice_ids, invoice_phase, invoice_row_limit, export_scope):
			self.assertEqual(invoice_ids, ("SI-1",))
			self.assertEqual(export_scope.match_conditions, self.state.match_conditions)
			generator.si_list = [Row(parent="SI-1")]
			generator._export_scope = export_scope
			generator._visible_linked_return_names = lambda *_: {"RET-1"}
			generator._iter_stock_linked_returns = lambda: (Row(
				name="RET-1", return_against="SI-1", sales_invoice_item="LINE-1", item_code="ITEM", base_amount=-25,
			) for _ in range(1))
			generator._invoice_row_limit = invoice_row_limit
			generator.get_returned_invoice_items()

		def render(generator, report_filters):
			sale = 100 + generator.returned_invoices["SI-1"]["LINE-1"][0].base_amount
			columns = [{"fieldname": "sales_invoice"}, {"fieldname": "selling_amount"}]
			return columns, [
				{"sales_invoice": "SI-1", "indent": 0, "selling_amount": sale},
				{"sales_invoice": "ITEM", "indent": 1, "selling_amount": sale},
				{"sales_invoice": "Total", "selling_amount": sale},
			]

		with patch.object(self.fake, "_dict", Row, create=True), patch.object(fast_gross_profit, "frappe", self.fake), patch.object(
			fast_gross_profit, "standard_gross_profit", object()
		), patch.object(fast_gross_profit.FastGrossProfitGenerator, "__init__", build), patch.object(
			fast_gross_profit, "_render_detail_result", side_effect=render
		), patch.object(fast_gross_profit, "validate_date_range"), patch.object(
			invoice_batches, "_invoice_keys", return_value=[(1, "SI-1", 0)]
		), patch.object(fast_gross_profit, "invoice_total_row", return_value={"sales_invoice": "Total", "selling_amount": 75}):
			export_service.run_profit_csv_export(doc["name"])

		with Path(self.artifact_path()).open(newline="", encoding="utf-8") as artifact:
			self.assertEqual(list(csv.reader(artifact)), [
				["sales_invoice", "selling_amount"], ["SI-1", "75"], ["ITEM", "75"], ["Total", "75"],
			])
		_, scope_path = export_service._export_scope_paths(doc["export_uuid"])
		self.assertEqual(json.loads(Path(scope_path).read_bytes())["scope"]["invoice_names"], ["RET-1", "SI-1"])
		self.state.invoice_names.append("SI-NEW")
		self.assertTrue(export_service.exported_invoice_scope_is_current(doc, filters, "owner"))
		self.state.invoice_names.remove("RET-1")
		self.assertEqual(export_service.compute_permission_fingerprint(filters, "owner"), doc["permission_fingerprint"])
		self.assertFalse(export_service.exported_invoice_scope_is_current(doc, filters, "owner"))

	def test_worker_rechecks_requester_scope_before_writing(self):
		doc = self.make_log(status="Queued", artifact_published=0)
		self.fake.conf["khitmee_export_packed_parent_factored_diagnostic"] = True
		self.fingerprint.return_value = "revoked"
		self.fake.set_user("worker-runner")
		with (
			patch.object(export_service, "write_profit_csv") as write,
			patch.object(packed_parent_diagnostic, "PackedParentDiagnostic") as start_packed,
			self.assertRaises(FakePermissionError),
		):
			export_service.run_profit_csv_export(doc["name"])
		write.assert_not_called()
		start_packed.assert_not_called()
		self.assertEqual(doc["status"], "Failed")
		self.assertEqual(self.fake.session.user, "worker-runner")
		self.authorize.assert_called_once_with(json.loads(doc["filters_json"]), "owner", require_export=True)

	def test_direct_csv_writer_stays_canonical_with_diagnostic_flag_on(self):
		self.fake.conf["khitmee_export_packed_parent_factored_diagnostic"] = True
		with (
			patch.object(export_service, "_write_invoice_csv", return_value=3) as write,
			patch.object(packed_parent_diagnostic, "PackedParentDiagnostic") as start_packed,
		):
			self.assertEqual(export_service.write_profit_csv({"group_by": "Invoice"}, "test.csv"), 3)
		write.assert_called_once()
		start_packed.assert_not_called()

	def test_diagnostic_refusal_keeps_authorized_snapshot_and_publication(self):
		doc = self.make_log(status="Queued", artifact_published=0)
		self.fake.conf["khitmee_export_packed_parent_factored_diagnostic"] = True
		self.fake.local = types.SimpleNamespace(db=self.fake.db)
		original_diagnostic = packed_parent_diagnostic.PackedParentDiagnostic
		snapshot = types.SimpleNamespace(close=Mock(), hits=0, native_keys=0, detail_certificate_status="test",
			certified_detail_chunks=0, counted_detail_chunks=0, unmatched_ledger_chunks=0)

		def start(database):
			self.authorize.assert_called_once_with(json.loads(doc["filters_json"]), "owner", require_export=True)
			self.fingerprint.assert_called_once()
			self.assertIn("START TRANSACTION WITH CONSISTENT SNAPSHOT, READ ONLY",
				[call[0] for call in self.fake.db.sql_calls])
			self.assertEqual(self.fake.db.commit_count, 1)
			return original_diagnostic(database)

		def write(filters, path, **kwargs):
			probe = fast_gross_profit._EXPORT_PRELOADS.get()["packed_parent_diagnostic"]
			self.assertFalse(probe.admit_chunk(self.fake.db, (("alias", "x"),)))
			receipt = probe.receipt(doc["name"])
			self.assertFalse(receipt["scope_admitted"])
			self.assertEqual(receipt["historical_chunk_count"], 1)
			self.assertEqual(receipt["fallback_reason"], "unsupported_adapter")
			Path(path).write_bytes(b"Invoice\nSI-1\n")
			return 1

		def print_to_closed_log(*values, **_kwargs):
			if values[0].startswith("PACKED_PARENT_FACTORED_DIAGNOSTIC "):
				raise BrokenPipeError

		with (
			patch.object(export_service, "_export_ledger_snapshot", return_value=snapshot),
			patch.object(export_service, "write_profit_csv", side_effect=write),
			patch.object(packed_parent_diagnostic, "PackedParentDiagnostic", side_effect=start) as start_packed,
			patch("builtins.print", side_effect=print_to_closed_log),
		):
			export_service.run_profit_csv_export(doc["name"])
		start_packed.assert_called_once_with(self.fake.db)
		snapshot.close.assert_called_once()
		self.assertEqual(doc["status"], "Completed")
		self.assertEqual(Path(self.artifact_path()).read_bytes(), b"Invoice\nSI-1\n")
		self.assertIsNone(fast_gross_profit._EXPORT_PRELOADS.get())

	def test_posting_between_batches_keeps_the_worker_snapshot_rows_and_values(self):
		doc = self.make_log(status="Queued", artifact_published=0)
		doc["filters_json"] = json.dumps({**json.loads(doc["filters_json"]), "currency": "MMK"})
		ledger_path = Path(self.tempdir) / "snapshot.db"
		reader = sqlite3.connect(ledger_path)
		poster = sqlite3.connect(ledger_path)
		self.addCleanup(reader.close)
		self.addCleanup(poster.close)
		poster.executescript("""
			PRAGMA journal_mode=WAL;
			CREATE TABLE ledger (invoice TEXT PRIMARY KEY, amount INTEGER);
			INSERT INTO ledger VALUES ('SI-A', 7), ('SI-C', 11);
		""")
		columns = [{"fieldname": name} for name in ("sales_invoice", "selling_amount")]
		original_sql = self.fake.db.sql

		def sql(query, *args, **kwargs):
			if query == "START TRANSACTION WITH CONSISTENT SNAPSHOT, READ ONLY":
				reader.execute("BEGIN")
				reader.execute("SELECT COUNT(*) FROM ledger").fetchone()
			return original_sql(query, *args, **kwargs)

		original_commit = self.fake.db.commit

		def commit():
			if reader.in_transaction:
				reader.commit()
			original_commit()

		def keys(*args, **kwargs):
			cursor = ""
			while row := reader.execute(
				"SELECT invoice FROM ledger WHERE invoice > ? ORDER BY invoice LIMIT 1", (cursor,)
			).fetchone():
				cursor = row[0]
				yield 1, cursor, 0

		def fetch(filters, *, invoice_ids, invoice_phase, invoice_row_limit):
			if invoice_ids == ["SI-A"]:
				poster.executescript("UPDATE ledger SET amount = 1100 WHERE invoice = 'SI-C'; INSERT INTO ledger VALUES ('SI-D', 999);")
			name, amount = reader.execute("SELECT * FROM ledger WHERE invoice = ?", invoice_ids).fetchone()
			return columns, [{"sales_invoice": name, "selling_amount": amount, "indent": 1}, {"sales_invoice": "Total"}]

		with patch.object(self.fake.db, "sql", side_effect=sql), patch.object(
			self.fake.db, "commit", side_effect=commit
		), patch.object(
			invoice_batches, "_invoice_keys", side_effect=keys
		), patch.object(invoice_batches, "EXPORT_INVOICE_BATCH_SIZE", 1), patch.object(
			fast_gross_profit, "run_detail_gross_profit", side_effect=fetch
		), patch.object(fast_gross_profit, "validate_date_range"), patch.object(
			fast_gross_profit, "invoice_total_row",
			side_effect=lambda filters, selling, buying: {"sales_invoice": "Total", "selling_amount": selling},
		):
			export_service.run_profit_csv_export(doc["name"])

		with Path(self.artifact_path()).open(newline="", encoding="utf-8") as output:
			self.assertEqual(list(csv.reader(output)), [
				["sales_invoice", "selling_amount"], ["SI-A", "7"], ["SI-C", "11"], ["Total", "18"],
			])
		self.assertEqual(poster.execute("SELECT SUM(amount) FROM ledger").fetchone(), (2106,))
		self.assertFalse(reader.in_transaction)

	def test_failed_completion_removes_unpublished_csv(self):
		doc = self.make_log(status="Queued", artifact_published=0)
		self.restricted.return_value = True

		def write(filters, path, **kwargs):
			Path(path).write_text("Invoice\nSI-1\n", encoding="utf-8")
			return 1

		with patch.object(export_service, "write_profit_csv", side_effect=write), patch.object(
			export_service, "_commit_completed_export", side_effect=OSError("cannot publish")
		), self.assertRaisesRegex(OSError, "cannot publish"):
			export_service.run_profit_csv_export(doc["name"])

		export_uuid = doc["export_uuid"]
		paths = (*export_service.get_export_paths(export_uuid), *export_service._export_scope_paths(export_uuid))
		self.assertFalse(any(os.path.exists(path) for path in paths))
		self.assertEqual(doc["status"], "Failed")
		self.assertEqual(doc["artifact_published"], 0)

	def test_recovered_export_is_fenced_before_renaming_files(self):
		doc = self.make_log(status="Queued", artifact_published=0)

		def write(filters, path, **kwargs):
			Path(path).write_bytes(b"Invoice\nSI-1\n")
			doc.update(status="Failed", error=export_service.ABANDONED_WORKER_REASON)
			return 1

		with patch.object(export_service, "write_profit_csv", side_effect=write), patch.object(
			export_service.os, "replace"
		) as replace:
			export_service.run_profit_csv_export(doc["name"])

		replace.assert_not_called()
		self.assertEqual(doc["status"], "Failed")
		self.assertEqual(doc["artifact_published"], 0)
		self.assertIn(export_service.FENCED_COMPLETION_DIAGNOSTIC, doc["error"])
		self.assertFalse(any(os.path.exists(path) for path in export_service.get_export_paths(doc["export_uuid"])))

	def test_heartbeat_failure_while_waiting_for_publication_lock_stops_renames(self):
		doc = self.make_log(status="Queued", artifact_published=0)
		self.restricted.return_value = True
		heartbeat = self.start_heartbeat.return_value = Mock()
		failure = export_service.ProfitExportHeartbeatError(export_service.EXPORT_HEARTBEAT_FAILURE_REASON)

		def write(filters, path, **kwargs):
			Path(path).write_bytes(b"Invoice\nSI-1\n")
			kwargs["export_scope"].include(["SI-1"])
			return 1

		original_sql = self.fake.db.sql

		def sql(query, *args, **kwargs):
			result = original_sql(query, *args, **kwargs)
			if "FOR UPDATE" in query and self.fake.db.commit_count == 2:
				self.assertEqual(doc["status"], "Running")
				heartbeat.raise_if_failed.side_effect = failure
			return result

		with patch.object(export_service, "write_profit_csv", side_effect=write), patch.object(
			self.fake.db, "sql", side_effect=sql
		), patch.object(export_service.os, "replace") as replace, self.assertRaises(
			export_service.ProfitExportHeartbeatError
		):
			export_service.run_profit_csv_export(doc["name"])

		replace.assert_not_called()
		self.assertEqual(heartbeat.raise_if_failed.call_count, 2)
		heartbeat.close.assert_called_once_with()
		self.assertEqual(doc["status"], "Failed")
		self.assertEqual(doc["artifact_published"], 0)
		export_uuid = doc["export_uuid"]
		paths = (*export_service.get_export_paths(export_uuid), *export_service._export_scope_paths(export_uuid))
		self.assertFalse(any(os.path.exists(path) for path in paths))

	def test_lost_completion_commit_reply_preserves_completed_artifact(self):
		doc = self.make_log(status="Queued", artifact_published=0)
		self.restricted.return_value = True
		content = b"Invoice\nSI-1\n"

		def write(filters, path, **kwargs):
			Path(path).write_bytes(content)
			kwargs["export_scope"].include(["SI-1"])
			return 1

		original_commit = self.fake.db.commit

		def commit():
			original_commit()
			if doc["status"] == "Completed":
				raise OSError("lost commit acknowledgement")

		with patch.object(export_service, "write_profit_csv", side_effect=write), patch.object(
			self.fake.db, "commit", side_effect=commit
		), self.assertRaisesRegex(OSError, "lost commit acknowledgement"):
			export_service.run_profit_csv_export(doc["name"])

		self.assertEqual(doc["status"], "Completed")
		self.assertEqual(doc["artifact_published"], 1)
		temporary_path, final_path = export_service.get_export_paths(doc["export_uuid"])
		scope_tmp, scope_path = export_service._export_scope_paths(doc["export_uuid"])
		self.assertFalse(os.path.exists(temporary_path))
		self.assertFalse(os.path.exists(scope_tmp))
		self.assertEqual(Path(final_path).read_bytes(), content)
		self.assertTrue(Path(scope_path).is_file())

	def test_lost_commit_reply_and_disconnected_rollback_preserve_renamed_files(self):
		doc = self.make_log(status="Queued", artifact_published=0)
		self.restricted.return_value = True
		content = b"Invoice\nSI-1\n"

		def write(filters, path, **kwargs):
			Path(path).write_bytes(content)
			kwargs["export_scope"].include(["SI-1"])
			return 1

		original_commit = self.fake.db.commit

		def commit():
			original_commit()
			if doc["status"] == "Completed":
				raise OSError("lost commit acknowledgement")

		with patch.object(export_service, "write_profit_csv", side_effect=write), patch.object(
			self.fake.db, "commit", side_effect=commit
		), patch.object(self.fake.db, "rollback", side_effect=OSError("connection lost")) as rollback, patch.object(
			export_service, "_mark_export_failed"
		) as mark_failed, self.assertRaises(OSError):
			export_service.run_profit_csv_export(doc["name"])

		rollback.assert_called_once_with()
		mark_failed.assert_not_called()
		self.assertEqual(doc["status"], "Completed")
		self.assertEqual(doc["artifact_published"], 1)
		_, final_path = export_service.get_export_paths(doc["export_uuid"])
		_, scope_path = export_service._export_scope_paths(doc["export_uuid"])
		self.assertEqual(Path(final_path).read_bytes(), content)
		self.assertTrue(Path(scope_path).is_file())

	def test_invoice_pages_slice_ordered_rows_across_family_and_return_phase_boundaries(self):
		filters = {"group_by": "Invoice"}
		columns = [{"fieldname": "sales_invoice"}]
		families = {
			"A": [{"sales_invoice": "A"}, {"sales_invoice": "A.1"}, {"sales_invoice": "A.2"}],
			"B": [{"sales_invoice": "B"}, {"sales_invoice": "B.1"}],
			"R": [{"sales_invoice": "R"}, {"sales_invoice": "R.1"}],
		}
		keys = [(1, "A", 3), (1, "B", 2), (0, "R", 2)]
		calls = []

		def render(report_filters, *, invoice_ids, invoice_phase, invoice_row_limit):
			calls.append((invoice_phase, tuple(invoice_ids)))
			return columns, [row for name in invoice_ids for row in families[name]] + [{"sales_invoice": "Total"}]

		def names(page):
			return [
				row["sales_invoice"]
				for _, data in invoice_batches.iter_invoice_detail_batches(filters, page=page)
				for row in data
			]

		with patch.object(invoice_batches, "INVOICE_PAGE_SIZE", 4), patch.object(
			invoice_batches, "_invoice_keys", return_value=keys
		), patch.object(fast_gross_profit, "validate_date_range"), patch.object(
			fast_gross_profit, "run_detail_gross_profit", side_effect=render
		), patch.object(fast_gross_profit, "invoice_total_row", return_value={"sales_invoice": "Total"}):
			self.assertEqual(names(1), ["A", "A.1", "A.2", "B"])
			self.assertEqual(calls, [(1, ("A", "B"))])
			self.assertEqual(names(2), ["B.1", "R", "R.1", "Total"])
			self.assertEqual(names(3), [])

	def test_invoice_stream_splits_over_budget_batches_before_emitting_rows(self):
		def render(filters, *, invoice_ids, invoice_phase, invoice_row_limit):
			if len(invoice_ids) > 1:
				raise fast_gross_profit.InvoiceBatchTooLarge()
			return [], [{"sales_invoice": invoice_ids[0]}, {"sales_invoice": "Total"}]

		with patch.object(fast_gross_profit, "run_detail_gross_profit", side_effect=render) as runner:
			batches = list(invoice_batches._render_invoice_batch({"group_by": "Invoice"}, 1, ["A", "B"]))

		self.assertEqual(batches, [([], [{"sales_invoice": "A"}]), ([], [{"sales_invoice": "B"}])])
		self.assertEqual(
			[call.kwargs["invoice_row_limit"] for call in runner.call_args_list],
			[invoice_batches.INVOICE_BATCH_ROWS, invoice_batches.MAX_SINGLE_FAMILY_ROWS, invoice_batches.MAX_SINGLE_FAMILY_ROWS],
		)

	def test_invoice_export_timing_separates_retried_and_written_batches(self):
		def render_split_timing_batch(filters, *, invoice_ids, invoice_phase, invoice_row_limit):
			if len(invoice_ids) > 1:
				raise fast_gross_profit.InvoiceBatchTooLarge()
			return [], [{"sales_invoice": invoice_ids[0]}, {"sales_invoice": "Total"}]

		db = types.SimpleNamespace()
		db.sql = types.MethodType(lambda self: None, db)
		db._return_as_iterator = types.MethodType(lambda self: None, db)
		timing = export_service._InvoiceExportTiming(db)
		token = invoice_batches.EXPORT_TIMING.set(timing)
		try:
			with patch.object(fast_gross_profit, "run_detail_gross_profit", side_effect=render_split_timing_batch):
				list(invoice_batches._render_invoice_batch({"group_by": "Invoice"}, 0, ["R1", "R2"]))
		finally:
			invoice_batches.EXPORT_TIMING.reset(token)

		stats = timing.phases["0"]
		self.assertEqual((stats["batch_splits"], stats["invoices_retried_after_split"]), (1, 2))
		self.assertEqual((stats["batches"], stats["invoices"], stats["rows"]), (2, 2, 2))

	def test_cleanup_deletes_artifacts_but_preserves_publish_flag_and_digest(self):
		path = self.write_artifact()
		doc = self.make_log(
			status="Completed", artifact_published=1, exported_invoice_sha256="digest", expires_at=self.state.now
		)
		self.state.expired_docs = [doc]
		scope_tmp, scope_path = export_service._export_scope_paths(doc["export_uuid"])
		Path(scope_tmp).touch()
		Path(scope_path).touch()

		count = export_service.cleanup_expired_exports()

		self.assertEqual(count, 1)
		self.assertFalse(os.path.exists(path))
		self.assertFalse(os.path.exists(scope_tmp))
		self.assertFalse(os.path.exists(scope_path))
		self.assertTrue(self.fake.db.update_sql)
		update_sql, params = self.fake.db.update_sql[-1]
		self.assertIn("`status` = %s", update_sql)
		self.assertIn("`active_dedupe_key` = NULL", update_sql)
		self.assertNotIn("`artifact_published`", update_sql)
		self.assertNotIn("`exported_invoice_sha256`", update_sql)
		self.assertEqual(params[0], "Expired")


class TestDownloadPrecedence(ExportServiceTestCase):
	def test_signed_scope_rechecks_hidden_returns_against_their_snapshot_visibility(self):
		doc = self.make_log()
		filters = json.loads(doc["filters_json"])
		doc["filters_hash"] = export_service.compute_filters_hash(filters)
		_, scope_path = export_service._export_scope_paths(doc["export_uuid"])
		export_service._write_export_scope(scope_path, doc, "digest", ["SI-1"], hidden_invoice_names=["RET-HIDDEN"])
		self.state.invoice_names = ["SI-1", "SI-NEW"]
		self.assertTrue(export_service.exported_invoice_scope_is_current(doc, filters, "owner"))
		self.state.invoice_names.append("RET-HIDDEN")
		self.assertFalse(export_service.exported_invoice_scope_is_current(doc, filters, "owner"))

	def test_snapshot_scope_ignores_new_postings_and_denies_revoked_snapshot_invoice(self):
		doc = self.make_log()
		filters = json.loads(doc["filters_json"])
		doc["filters_hash"] = export_service.compute_filters_hash(filters)
		_, scope_path = export_service._export_scope_paths(doc["export_uuid"])
		batch_size = export_service.EXPORT_SCOPE_CHECK_BATCH_SIZE
		captured = [f"SI-{index:05d}" for index in range(batch_size + 17)]
		export_service._write_export_scope(scope_path, doc, "digest", captured)
		self.state.invoice_names = [*captured, "SI-POSTED-AFTER-SNAPSHOT"]

		self.assertTrue(export_service.exported_invoice_scope_is_current(doc, filters, "owner"))
		queries = [(sql, params) for sql, params, _ in self.fake.db.sql_calls if "FROM `tabSales Invoice`" in sql]
		self.assertEqual([params for _, params in queries], [["Company", *captured[:batch_size]], ["Company", *captured[batch_size:]]])
		self.assertEqual([sql.count("%s") - 1 for sql, _ in queries], [batch_size, 17])

		self.state.invoice_names.remove(captured[-1])
		self.assertFalse(export_service.exported_invoice_scope_is_current(doc, filters, "owner"))
		self.digest.assert_not_called()

	def test_signed_scope_rejects_tampering_and_replay_against_another_export(self):
		doc = self.make_log()
		filters = json.loads(doc["filters_json"])
		doc["filters_hash"] = export_service.compute_filters_hash(filters)
		_, scope_path = export_service._export_scope_paths(doc["export_uuid"])
		export_service._write_export_scope(scope_path, doc, "digest", {"SI-1"})
		with patch.object(export_service, "select_accessible_invoice_names") as lookup:
			self.assertFalse(export_service.exported_invoice_scope_is_current(doc, filters, "other"))
			self.assertFalse(export_service.exported_invoice_scope_is_current({**doc, "name": "OTHER"}, filters, "owner"))
			self.assertFalse(export_service.exported_invoice_scope_is_current(doc, {**filters, "company": "other"}, "owner"))
			manifest = json.loads(Path(scope_path).read_bytes())
			manifest["scope"]["invoice_names"] = []
			Path(scope_path).write_text(json.dumps(manifest), encoding="utf-8")
			self.assertFalse(export_service.exported_invoice_scope_is_current(doc, filters, "owner"))
			Path(scope_path).write_bytes(b"{not json")
			self.assertFalse(export_service.exported_invoice_scope_is_current(doc, filters, "owner"))
			lookup.assert_not_called()
		self.digest.assert_not_called()

	def test_restricted_legacy_export_without_complete_manifest_fails_closed(self):
		doc = self.make_log()
		filters = json.loads(doc["filters_json"])
		doc["filters_hash"] = export_service.compute_filters_hash(filters)
		self.assertFalse(export_service.exported_invoice_scope_is_current(doc, filters, "owner"))
		_, scope_path = export_service._export_scope_paths(doc["export_uuid"])
		export_service._write_export_scope(scope_path, doc, "digest", {"SI-1"})
		manifest = json.loads(Path(scope_path).read_bytes())
		for version in (1, 2):
			manifest["scope"]["version"] = version
			manifest["signature"] = export_service._sign_export_scope(manifest["scope"])
			Path(scope_path).write_text(json.dumps(manifest), encoding="utf-8")
			self.assertFalse(export_service.exported_invoice_scope_is_current(doc, filters, "owner"))
		self.digest.assert_not_called()

	def test_missing_log_returns_404(self):
		response = self.download("MISSING")
		self.assertEqual(response.status_code, 404)

	def test_non_owner_gets_403_before_other_checks(self):
		self.make_log()
		self.write_artifact()
		self.fake.set_user("other")

		response = self.download()
		self.assertEqual(response.status_code, 403)

	def test_revoked_owner_gets_403(self):
		self.make_log()
		self.write_artifact()
		self.authorize.side_effect = FakePermissionError("revoked")

		response = self.download()
		self.assertEqual(response.status_code, 403)

	def test_restricted_queued_export_gets_409(self):
		self.make_log(status="Queued", artifact_published=0)
		self.restricted.return_value = True

		response = self.download()
		self.assertEqual(response.status_code, 409)

	def test_restricted_unpublished_expired_export_gets_410(self):
		self.make_log(
			status="Completed",
			artifact_published=0,
			expires_at=self.state.now - timedelta(seconds=1),
		)
		self.restricted.return_value = True

		response = self.download()
		self.assertEqual(response.status_code, 410)

	def test_restricted_revoked_published_expired_export_gets_403_before_410(self):
		self.make_log(expires_at=self.state.now - timedelta(seconds=1))
		self.restricted.return_value = True
		self.authorize.side_effect = FakePermissionError("revoked")

		response = self.download()
		self.assertEqual(response.status_code, 403)

	def test_final_file_without_completed_commit_still_gets_409(self):
		# Astra guardrail: a crash after atomic rename but before the publish commit
		# must not make the artifact downloadable.
		self.make_log(status="Running", artifact_published=0)
		self.write_artifact()

		response = self.download()
		self.assertEqual(response.status_code, 409)

	def test_completed_export_returns_werkzeug_stream_with_secure_headers(self):
		self.make_log()
		self.write_artifact()

		response = self.download()

		self.assertEqual(response.status_code, 200)
		self.assertEqual(response.headers["Content-Type"], "text/csv; charset=utf-8")
		self.assertEqual(
			response.headers["Content-Disposition"],
			'attachment; filename="fast-gross-profit-2026-01-01-to-2026-01-31.csv"',
		)
		self.assertEqual(response.headers["Cache-Control"], "private, no-store")
		self.assertEqual(response.headers["X-Content-Type-Options"], "nosniff")
		self.assertTrue(response.direct_passthrough)
		self.assertEqual(response.get_data(), b"invoice,amount\nSI-1,10\n")


class TestExportLedgerDetailRowLimit(unittest.TestCase):
	def setUp(self):
		self.db = types.SimpleNamespace(sql=Mock(), transaction_writes=0)
		self.snapshot = ExportLedgerSnapshot(self.db, "Company", "unused", certify_detail_row_limit=True)
		self.keys = tuple(("sku", "warehouse", "Sales Invoice", "invoice", f"detail-{i}") for i in range(100))

	def test_single_certificate_preserves_the_bound_for_multiple_lookup_chunks(self):
		self.db.sql.side_effect = [[("utf8mb4", "utf8mb4_unicode_ci")], []]
		self.assertTrue(self.snapshot._matches_fit_row_limit(self.keys, 2000))
		another_chunk = tuple((*key[:-1], f"other-{key[-1]}") for key in self.keys)
		self.assertTrue(self.snapshot._matches_fit_row_limit(another_chunk, 2000))
		query, params = self.db.sql.call_args.args
		self.assertEqual(self.db.sql.call_count, 2)
		self.assertIn("GROUP BY voucher_detail_no HAVING COUNT(*) > %s", query)
		self.assertNotIn("company", query)
		self.assertNotIn("is_cancelled", query)
		self.assertEqual(params, (20,))
		self.assertEqual(self.snapshot.detail_certificate_status, "active")
		self.assertEqual((self.snapshot.certified_detail_chunks, self.snapshot.counted_detail_chunks), (2, 0))

	def test_overfull_group_or_insufficient_bound_keeps_original_counts(self):
		self.db.sql.side_effect = [[("utf8mb4", "utf8mb4_unicode_ci")], [], [(2000,)], [(2001,)]]
		self.assertTrue(self.snapshot._matches_fit_row_limit(self.keys, 2000))
		# The low cap includes SQLite misses as well as hits. A valid certificate
		# cannot replace the existing bound when its worst case exceeds this cap.
		self.assertFalse(self.snapshot._matches_fit_row_limit(self.keys, 1999))
		self.db.transaction_writes = 1
		self.assertFalse(self.snapshot._matches_fit_row_limit(self.keys, 2000))
		self.assertEqual((self.snapshot.certified_detail_chunks, self.snapshot.counted_detail_chunks), (1, 2))

		uncertified = ExportLedgerSnapshot(self.db, "Company", "unused", certify_detail_row_limit=True)
		self.db.transaction_writes = 0
		self.db.sql.reset_mock()
		self.db.sql.side_effect = [[("utf8mb4", "utf8mb4_unicode_ci")], [(1,)], [(2001,)], [(100,)]]
		self.assertFalse(uncertified._matches_fit_row_limit(self.keys, 2000))
		self.assertTrue(uncertified._matches_fit_row_limit(self.keys, 2000))
		queries = [call.args[0] for call in self.db.sql.call_args_list]
		self.assertEqual(sum("GROUP BY" in query for query in queries), 1)
		self.assertEqual(sum("AS candidate_rows" in query for query in queries), 2)
		self.assertEqual(uncertified.detail_certificate_status, "overflow")
		self.assertEqual((uncertified.certified_detail_chunks, uncertified.counted_detail_chunks), (0, 2))

	def test_different_detail_collation_keeps_original_counts(self):
		self.db.sql.side_effect = [[("latin1", "latin1_swedish_ci")], [(2001,)], [(2000,)]]
		self.assertFalse(self.snapshot._matches_fit_row_limit(self.keys, 2000))
		self.assertTrue(self.snapshot._matches_fit_row_limit(self.keys, 2000))
		queries = [call.args[0] for call in self.db.sql.call_args_list]
		self.assertFalse(any("GROUP BY" in query for query in queries))
		self.assertEqual(sum("AS candidate_rows" in query for query in queries), 2)
		self.assertEqual(self.snapshot.detail_certificate_status, "unsupported_collation")

	def test_no_sqlite_match_skips_certificate_and_counts_the_native_chunk(self):
		self.snapshot.attempted = True
		generator = types.SimpleNamespace(filters=types.SimpleNamespace(company="Company"), _invoice_row_limit=2000)
		fetch_native = Mock()
		self.snapshot.fetch(generator, self.keys, fetch_native)
		fetch_native.assert_called_once_with(self.keys)
		self.db.sql.assert_not_called()
		self.assertEqual(self.snapshot.detail_certificate_status, "unchecked")
		self.assertEqual(self.snapshot.unmatched_ledger_chunks, 1)
		self.assertEqual(self.snapshot.native_keys, len(self.keys))

	def test_worker_enables_the_candidate_only_on_explicit_opt_in(self):
		filters = {
			"company": "Company", "group_by": "Invoice", "from_date": "2026-01-01", "to_date": "2026-12-31",
		}
		frappe_stub = types.SimpleNamespace(db=self.db, conf={"khitmee_export_ledger_snapshot": True})
		with patch.object(export_service, "frappe", frappe_stub):
			self.assertFalse(export_service._export_ledger_snapshot(filters, "unused", None, None).certify_detail_row_limit)
			frappe_stub.conf["khitmee_export_ledger_detail_certificate"] = True
			self.assertTrue(export_service._export_ledger_snapshot(filters, "unused", None, None).certify_detail_row_limit)
			self.assertIsNone(export_service._export_ledger_snapshot(filters, "unused", ["PI-1"], None))


class TestDetailBudgetIntegration(ExportServiceTestCase):
	def test_enforce_budget_preflights_before_generator_construction(self):
		budget_module = types.ModuleType("khitmee_ops.profit_summary.budget")
		budget_module.preflight_detail_input_rows = lambda filters: 35001
		budget_module.evaluate_work_budget = lambda filters, counts: {
			"outcome": "budget_exceeded",
			"reason": "detail_input_rows_exceeds_sync_row_budget",
		}
		with patch.dict(sys.modules, {"khitmee_ops.profit_summary.budget": budget_module}), patch.object(
			fast_gross_profit, "standard_gross_profit", object()
		), patch.object(fast_gross_profit, "validate_date_range", lambda filters: None), patch.object(
			fast_gross_profit, "frappe", self.fake
		), patch.object(fast_gross_profit, "FastGrossProfitGenerator") as generator:
			with self.assertRaises(FakeValidationError) as raised:
				fast_gross_profit.run_detail_gross_profit({"company": "Company"}, enforce_budget=True)
		generator.assert_not_called()
		self.assertIn("detail_input_rows_exceeds_sync_row_budget", str(raised.exception))


class TestNativeExportClosureAndCli(ExportServiceTestCase):
	def test_execute_adapters_return_two_tuple_or_script_report_three_tuple(self):
		import khitmee_ops.profit_summary as profit_summary_package

		self.fake._dict = fast_gross_profit._ReportDict
		self.fake.get_cached_value = lambda *args, **kwargs: "USD"
		result = {"mode": "pending", "columns": ["c"], "data": ["unexpected"], "message": "<b>pending</b>"}
		old_query_profit = getattr(profit_summary_package, "query_profit", None)
		profit_summary_package.query_profit = lambda filters: result
		try:
			with patch.object(fast_gross_profit, "standard_gross_profit", object()), patch.object(
				fast_gross_profit, "frappe", self.fake
			), patch.object(fast_gross_profit, "validate_date_range", lambda filters: None):
				self.assertEqual(
					fast_gross_profit.execute({"company": "Company"}),
					(["c"], [], "<b>pending</b>"),
				)
				result.update({"mode": "detail", "data": ["row"]})
				self.assertEqual(fast_gross_profit.execute({"company": "Company"}), (["c"], ["row"]))
		finally:
			if old_query_profit is None:
				try:
					delattr(profit_summary_package, "query_profit")
				except AttributeError:
					pass
			else:
				profit_summary_package.query_profit = old_query_profit

	def test_native_background_export_query_is_rejected(self):
		self.fake.form_dict = {
			"cmd": "frappe.desk.query_report.export_query",
			"export_in_background": "1",
		}
		with patch.object(fast_gross_profit, "standard_gross_profit", object()), patch.object(
			fast_gross_profit, "frappe", self.fake
		):
			with self.assertRaises(FakePermissionError) as raised:
				fast_gross_profit.execute({"company": "Company"})
		self.assertIn("Background email export is disabled", str(raised.exception))

	def test_cli_registers_export_and_lazy_parity_commands(self):
		class FakeCommand:
			def __init__(self, name, callback):
				self.name = name
				self.callback = callback

		click_module = types.ModuleType("click")
		click_module.command = lambda name: (lambda function: FakeCommand(name, function))
		click_module.option = lambda *args, **kwargs: (lambda function: function)
		click_module.echo = lambda *args, **kwargs: None

		old_commands_module = sys.modules.pop("khitmee_ops.commands", None)
		try:
			with patch.dict(sys.modules, {"click": click_module}):
				commands_module = importlib.import_module("khitmee_ops.commands")

			self.assertEqual(
				[command.name for command in commands_module.commands],
				[
					"khitmee-setup-indexes",
					"khitmee-export-profit",
					"khitmee-check-profit-parity",
					"khitmee-reconcile-profit-summary",
					"khitmee-prepare-profit-summary",
				],
			)
			reconcile_source = inspect.getsource(commands_module.khitmee_reconcile_profit_summary.callback)
			self.assertIn("from khitmee_ops.profit_summary.reconcile import reconcile_with_coverage", reconcile_source)
			export_source = inspect.getsource(commands_module.khitmee_export_profit.callback)
			parity_source = inspect.getsource(commands_module.khitmee_check_profit_parity.callback)
			self.assertIn("enqueue_profit_csv_export_for_user", export_source)
			self.assertIn('source="cli"', export_source)
			self.assertIn("from khitmee_ops.profit_summary.parity_check import run_profit_parity_check", parity_source)
			self.assertIn('sys.exit(result["exit_code"])', parity_source)
		finally:
			sys.modules.pop("khitmee_ops.commands", None)
			if old_commands_module is not None:
				sys.modules["khitmee_ops.commands"] = old_commands_module


if __name__ == "__main__":
	unittest.main()
