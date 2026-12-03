import cProfile
import csv
import hashlib
import hmac
import json
import os
import threading
import time
import uuid
from contextlib import contextmanager, nullcontext, suppress
from datetime import datetime, timedelta
from zoneinfo import ZoneInfo
from typing import Literal, TypedDict

from khitmee_ops.profit_summary.eligibility import (
	SALES_INVOICE_SCOPE_BATCH_SIZE,
	company_only_match_conditions,
	sales_invoice_match_conditions,
)
from khitmee_ops.profit_summary.store import batched

try:
	import frappe
except ImportError:  # pragma: no cover - offline unit tests install a frappe stub
	frappe = None


class ExportEnqueueResult(TypedDict):
	export_log_name: str
	status: Literal["Queued", "Running", "Completed", "Failed", "Expired"]
	deduplicated: bool
	expires_at: str
	artifact_published: int


class ProfitExportBusyError(Exception):
	http_status_code = 429


class ProfitExportHeartbeatError(Exception):
	pass


EXPORT_DOCTYPE = "Khitmee Profit Export Log"
EXPORT_TIMEOUT_SECONDS = 3600
EXPORT_RECOVERY_GRACE_SECONDS = 60
EXPORT_HEARTBEAT_INTERVAL_SECONDS = 30
EXPORT_HEARTBEAT_RETRY_SECONDS = 5
EXPORT_HEARTBEAT_CONNECT_TIMEOUT_SECONDS = 10
EXPORT_HEARTBEAT_READ_TIMEOUT_SECONDS = 10
EXPORT_HEARTBEAT_WRITE_TIMEOUT_SECONDS = 10
EXPORT_HEARTBEAT_FAILURE_SECONDS = 3 * EXPORT_HEARTBEAT_INTERVAL_SECONDS
EXPORT_HEARTBEAT_FAILURE_REASON = "export heartbeat lost"
EXPORT_HEARTBEAT_STALE_SECONDS = EXPORT_TIMEOUT_SECONDS + EXPORT_RECOVERY_GRACE_SECONDS
EXPORT_RECOVERY_SCAN_LIMIT = 8
ABANDONED_WORKER_REASON = "abandoned: worker lost"
ABANDONED_QUEUE_REASON = "abandoned: queue job missing"
EXPORT_DIRECTORY = "khitmee_profit_exports"
RESTRICTED_EXPORT_MAX_INVOICES = 5000
EXPORT_SCOPE_CHECK_BATCH_SIZE = SALES_INVOICE_SCOPE_BATCH_SIZE
MAX_EXPORT_SCOPE_BYTES = RESTRICTED_EXPORT_MAX_INVOICES * (140 * 6 + 3) + 4096
MAX_EXPORT_GROUPS = 50000
EXPORT_FLUSH_LINES = 2000


def _require_frappe():
	if frappe is None:
		raise ImportError("khitmee profit export must run inside a bench")
	return frappe


def authorize_profit_request(filters, user, *, require_export=False):
	from khitmee_ops.profit_summary.eligibility import authorize_profit_request as implementation

	return implementation(filters, user, require_export=require_export)


def run_detail_gross_profit(filters, *, invoice_ids=None, enforce_budget=False, **options):
	from khitmee_ops.khitmee_ops.report.fast_gross_profit.fast_gross_profit import (
		run_detail_gross_profit as implementation,
	)

	return implementation(filters, invoice_ids=invoice_ids, enforce_budget=enforce_budget, **options)


def _doc_get(doc, fieldname, default=None):
	if hasattr(doc, "get"):
		return doc.get(fieldname, default)
	return getattr(doc, fieldname, default)


def _now_datetime():
	if frappe is not None:
		try:
			from frappe.utils import now_datetime

			return now_datetime()
		except Exception:
			pass
	return datetime.now()


def _json_value(value):
	if isinstance(value, dict):
		return {str(key): _json_value(value[key]) for key in sorted(value)}
	if isinstance(value, (list, tuple)):
		return [_json_value(item) for item in value]
	if hasattr(value, "isoformat"):
		return value.isoformat()
	return value


def canonical_filters(filters):
	if isinstance(filters, str):
		filters = json.loads(filters)
	filters = dict(filters or {})
	return {
		str(key): _json_value(value)
		for key, value in sorted(filters.items())
		if key != "invoice_page" and value not in (None, "", [], {})
	}


def canonical_filters_json(filters):
	return json.dumps(canonical_filters(filters), sort_keys=True, separators=(",", ":"), default=str)


def compute_filters_hash(filters):
	return hashlib.sha256(canonical_filters_json(filters).encode("utf-8")).hexdigest()


def _frappe_permissions():
	try:
		import frappe.permissions as permissions_module

		return permissions_module
	except Exception:
		return getattr(frappe, "permissions", None)


def build_sales_invoice_match_conditions():
	return sales_invoice_match_conditions(frappe.session.user)


def _permission_names(user_permissions, doctype):
	entries = (user_permissions or {}).get(doctype) or []
	names = []
	for entry in entries:
		if isinstance(entry, str):
			names.append(entry)
		elif hasattr(entry, "get"):
			names.append(entry.get("doc") or entry.get("docname") or entry.get("name") or entry.get("for_value"))
	return sorted(str(name) for name in names if name)


def _active_sales_invoice_docshares(user):
	rows = frappe.db.sql(
		"""
		SELECT `name`, `share_name`, `user`, `everyone`, `read`, `write`, `submit`, `share`
		FROM `tabDocShare`
		WHERE `share_doctype` = 'Sales Invoice'
			AND (`user` = %s OR `everyone` = 1)
		ORDER BY `share_name` ASC, `name` ASC
		""",
		(user,),
		as_dict=True,
	)
	return [dict(row) for row in rows]


def compute_permission_fingerprint(filters, user):
	_require_frappe()
	previous_user = frappe.session.user
	frappe.set_user(user)
	try:
		roles = sorted(str(role) for role in (frappe.get_roles(user) or []))
		permissions_module = _frappe_permissions()
		can_export = bool(
			permissions_module
			and permissions_module.can_export("Sales Invoice", raise_exception=False)
		)
		match_conditions = " ".join((build_sales_invoice_match_conditions() or "").split())
		get_user_permissions = getattr(permissions_module, "get_user_permissions", None)
		user_permissions = get_user_permissions(user) if get_user_permissions else {}
		docshares = _active_sales_invoice_docshares(user)
	finally:
		frappe.set_user(previous_user)

	payload = {
		"roles": roles,
		"can_export": can_export,
		"normalized_match_conditions": match_conditions,
		"companies": _permission_names(user_permissions, "Company"),
		"warehouses": _permission_names(user_permissions, "Warehouse"),
		"active_si_docshares": docshares,
	}
	serialized = json.dumps(payload, sort_keys=True, separators=(",", ":"), default=str)
	return hashlib.sha256(serialized.encode("utf-8")).hexdigest()


def has_restricted_match_conditions(filters, user):
	previous_user = frappe.session.user
	frappe.set_user(user)
	try:
		match_conditions = build_sales_invoice_match_conditions() or ""
	finally:
		frappe.set_user(previous_user)
	return not company_only_match_conditions(match_conditions, (filters or {}).get("company"))


def select_accessible_invoice_names(filters, user, *, limit=RESTRICTED_EXPORT_MAX_INVOICES, invoice_names=None):
	conditions = []
	params = []
	if filters.get("company"):
		conditions.append("`company` = %s")
		params.append(filters.get("company"))
	if invoice_names is None:
		conditions.extend(["`docstatus` = 1", "`is_opening` != 'Yes'"])
		for field, condition in (
			("from_date", "`posting_date` >= %s"), ("to_date", "`posting_date` <= %s"), ("sales_invoice", "`name` = %s")
		):
			if filters.get(field):
				conditions.append(condition)
				params.append(filters[field])

	previous_user = frappe.session.user
	frappe.set_user(user)
	try:
		match_conditions = build_sales_invoice_match_conditions() or ""
	finally:
		frappe.set_user(previous_user)
	if match_conditions:
		conditions.append(f"({match_conditions})")

	# Report eligibility was checked inside the snapshot. Download rechecks visibility for captured names.
	chunks = (None,) if invoice_names is None else batched(sorted(set(invoice_names)), EXPORT_SCOPE_CHECK_BATCH_SIZE)
	names = []
	for chunk in chunks:
		batch_conditions, batch_params = conditions, params
		sql_limit = limit + 1 - len(names)
		if chunk is not None:
			placeholders = ", ".join(["%s"] * len(chunk))
			batch_conditions = [*conditions, f"`name` IN ({placeholders})"]
			batch_params = [*params, *chunk]
			sql_limit = min(sql_limit, len(chunk) + 1)
		rows = frappe.db.sql(
			"""
			SELECT `name`
			FROM `tabSales Invoice`
			WHERE {conditions}
			ORDER BY `name` ASC
			LIMIT {sql_limit}
			""".format(conditions=" AND ".join(batch_conditions), sql_limit=sql_limit),
			batch_params,
			as_dict=True,
		)
		names.extend(str(row.get("name") if hasattr(row, "get") else row[0]) for row in rows)
		if len(names) > limit:
			return names[:limit], True
	return names, False


def invoice_names_sha256(invoice_names):
	ordered_names = sorted(str(name) for name in invoice_names)
	return hashlib.sha256("\n".join(ordered_names).encode("utf-8")).hexdigest()


def compute_exported_invoice_digest(filters, user, *, limit=RESTRICTED_EXPORT_MAX_INVOICES):
	names, truncated = select_accessible_invoice_names(filters, user, limit=limit)
	return invoice_names_sha256(names), names, truncated


def get_export_directory():
	_require_frappe()
	try:
		path = frappe.get_site_path("private", EXPORT_DIRECTORY)
	except Exception:
		site = getattr(getattr(frappe, "local", None), "site", "site")
		path = os.path.join("sites", str(site), "private", EXPORT_DIRECTORY)
	os.makedirs(path, exist_ok=True)
	return path


def get_export_paths(export_uuid):
	safe_uuid = os.path.basename(str(export_uuid))
	directory = get_export_directory()
	final_path = os.path.join(directory, f"{safe_uuid}.csv")
	temporary_path = os.path.join(directory, f"{safe_uuid}.csv.tmp")
	return temporary_path, final_path


def _export_scope_paths(export_uuid):
	_, csv_path = get_export_paths(export_uuid)
	return f"{csv_path}.scope.json.tmp", f"{csv_path}.scope.json"


def _export_scope_binding(doc, report_digest):
	return {
		"version": 3,
		"export_log_name": _doc_get(doc, "name"),
		"export_uuid": _doc_get(doc, "export_uuid"),
		"requested_by": _doc_get(doc, "requested_by"),
		"filters_hash": _doc_get(doc, "filters_hash"),
		"permission_fingerprint": _doc_get(doc, "permission_fingerprint"),
		"exported_invoice_sha256": report_digest,
	}


def _scope_json(value):
	return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode("utf-8")


def _sign_export_scope(payload):
	secret = frappe.conf.get("encryption_key") or frappe.conf.get("db_password")
	if not secret:
		raise frappe.PermissionError("The site has no key for signing profit export scope")
	message = b"khitmee:profit-export-scope:v1\x00" + _scope_json(payload)
	return hmac.new(secret.encode("utf-8"), message, "sha256").hexdigest()


def _write_export_scope(path, doc, report_digest, invoice_names, *, hidden_invoice_names=()):
	names = sorted(invoice_names)
	payload = {
		**_export_scope_binding(doc, report_digest),
		"invoice_names": names,
		"hidden_invoice_names": sorted(hidden_invoice_names),
		"invoice_names_sha256": hashlib.sha256(_scope_json(names)).hexdigest(),
	}
	encoded = _scope_json({"scope": payload, "signature": _sign_export_scope(payload)})
	if len(encoded) > MAX_EXPORT_SCOPE_BYTES:
		raise frappe.ValidationError("Profit export scope manifest exceeds its size limit")
	with open(path, "wb", opener=_open_private_write) as handle:
		handle.write(encoded)


def _open_private_write(path, flags):
	return os.open(path, flags, 0o600)


class _ExportInvoiceScope:
	def __init__(self, match_conditions):
		self.match_conditions = match_conditions
		self.invoice_names = set()
		self.hidden_invoice_names = set()

	def include(self, names):
		self._include(self.invoice_names, names)

	def include_hidden(self, names):
		self._include(self.hidden_invoice_names, names)

	def _include(self, scope, names):
		for name in names:
			scope.add(name)
			if len(self.invoice_names) + len(self.hidden_invoice_names) > RESTRICTED_EXPORT_MAX_INVOICES:
				raise frappe.PermissionError(
					f"Restricted profit exports are limited to {RESTRICTED_EXPORT_MAX_INVOICES} contributing invoices"
				)


def exported_invoice_scope_is_current(doc, filters, user):
	"""Require a signed scope that attests to the invoices and returns read during export."""
	report_digest = _doc_get(doc, "exported_invoice_sha256")
	if user != _doc_get(doc, "requested_by") or not report_digest:
		return False
	_, final_path = _export_scope_paths(_doc_get(doc, "export_uuid"))
	try:
		with open(final_path, "rb") as handle:
			encoded = handle.read(MAX_EXPORT_SCOPE_BYTES + 1)
	except FileNotFoundError:
		return False
	if len(encoded) > MAX_EXPORT_SCOPE_BYTES:
		return False
	try:
		manifest = json.loads(encoded)
		payload = manifest["scope"]
		signature_valid = hmac.compare_digest(manifest["signature"], _sign_export_scope(payload))
	except (KeyError, ValueError, TypeError):
		return False
	if not signature_valid:
		return False
	if any(payload.get(key) != value for key, value in _export_scope_binding(doc, report_digest).items()):
		return False
	if payload["filters_hash"] != compute_filters_hash(filters):
		return False
	names = payload["invoice_names"]
	hidden_names = payload.get("hidden_invoice_names")
	if not isinstance(names, list) or not isinstance(hidden_names, list):
		return False
	if len(names) + len(hidden_names) > RESTRICTED_EXPORT_MAX_INVOICES or set(names).intersection(hidden_names):
		return False
	if hashlib.sha256(_scope_json(names)).hexdigest() != payload["invoice_names_sha256"]:
		return False
	scope_names = [*names, *hidden_names]
	visible, truncated = select_accessible_invoice_names(filters, user, limit=len(scope_names), invoice_names=scope_names)
	return not truncated and set(visible) == set(names)


def _export_result(doc, *, deduplicated):
	expires_at = _doc_get(doc, "expires_at")
	return {
		"export_log_name": _doc_get(doc, "name"),
		"status": _doc_get(doc, "status"),
		"deduplicated": bool(deduplicated),
		"expires_at": expires_at.isoformat(sep=" ") if hasattr(expires_at, "isoformat") else str(expires_at),
		"artifact_published": int(_doc_get(doc, "artifact_published", 0) or 0),
	}


def _lock_export_admission():
	db = frappe.db
	lock_name = "CONCAT(DATABASE(), ':khitmee-profit-export-admission')"
	if db.sql(f"SELECT GET_LOCK({lock_name}, 0)")[0][0] != 1:
		raise ProfitExportBusyError("A profit export is being queued. Retry shortly.")

	def release():
		db.sql(f"SELECT RELEASE_LOCK({lock_name})")

	db.after_commit.add(release)
	db.after_rollback.add(release)


def _datetime_value(value):
	if isinstance(value, datetime):
		return value
	if isinstance(value, str):
		try:
			return datetime.fromisoformat(value)
		except ValueError:
			return None
	return None


def _rq_job_matches_export(job, export_log_name):
	try:
		queue_args = job.kwargs
	except Exception:
		return False
	if not hasattr(queue_args, "get"):
		return False
	site = getattr(getattr(frappe, "local", None), "site", None)
	if site and queue_args.get("site") != site:
		return False
	job_kwargs = queue_args.get("kwargs") or {}
	return hasattr(job_kwargs, "get") and job_kwargs.get("export_log_name") == export_log_name


def _scan_rq_for_export(export_log_name):
	if not export_log_name:
		return None
	try:
		from frappe.utils.background_jobs import get_queue, get_running_jobs_in_queue
	except Exception:
		return None
	try:
		queue = get_queue("long")
		jobs = [*queue.jobs, *get_running_jobs_in_queue(queue)]
	except Exception:
		return None
	return any(_rq_job_matches_export(job, export_log_name) for job in jobs)


def _rq_job_is_active(job_id, export_log_name=None):
	if not job_id:
		return None
	try:
		from frappe.utils.background_jobs import get_job_status
	except Exception:
		return None
	try:
		status = get_job_status(str(job_id))
	except Exception:
		return None
	if status is not None:
		status_value = getattr(status, "value", status)
		return str(status_value).lower() in {"queued", "started", "deferred", "scheduled"}
	return _scan_rq_for_export(export_log_name)


def _heartbeat_now_function():
	try:
		from frappe.utils import get_system_timezone

		zone = ZoneInfo(get_system_timezone())
	except Exception:
		return datetime.now
	return lambda: datetime.now(zone).replace(tzinfo=None)


def _open_export_heartbeat_connection():
	from frappe.database import get_db

	conf = frappe.conf
	db_name = conf.get("db_name")
	database = get_db(
		socket=conf.get("db_socket"),
		host=conf.get("db_host"),
		port=conf.get("db_port"),
		user=conf.get("db_user") or db_name,
		password=conf.get("db_password"),
		cur_db_name=db_name,
	)
	connection_settings = database.get_connection_settings()
	if database.db_type == "mariadb":
		connection_settings.update(
			connect_timeout=EXPORT_HEARTBEAT_CONNECT_TIMEOUT_SECONDS,
			read_timeout=EXPORT_HEARTBEAT_READ_TIMEOUT_SECONDS,
			write_timeout=EXPORT_HEARTBEAT_WRITE_TIMEOUT_SECONDS,
		)
	elif database.db_type == "postgres":
		connection_settings["connect_timeout"] = EXPORT_HEARTBEAT_CONNECT_TIMEOUT_SECONDS
	database.get_connection_settings = lambda: dict(connection_settings)
	database._conn = database.get_connection()
	database._cursor = None
	return database


class _ExportHeartbeat:
	def __init__(
		self,
		export_log_name,
		database,
		*,
		interval=EXPORT_HEARTBEAT_INTERVAL_SECONDS,
		retry_interval=EXPORT_HEARTBEAT_RETRY_SECONDS,
		failure_timeout=EXPORT_HEARTBEAT_FAILURE_SECONDS,
		now=None,
		monotonic=None,
	):
		self.export_log_name = export_log_name
		self.database = database
		self.interval = interval
		self.retry_interval = retry_interval
		self.failure_timeout = failure_timeout
		self.now = now or datetime.now
		self.monotonic = monotonic or time.monotonic
		self.last_error = None
		self.last_successful_beat_at = None
		self.claimed_at = self.monotonic()
		self.failure_started_at = None
		self.failure = None
		self.terminal = False
		self.retry_delay = retry_interval
		self._stop_event = threading.Event()
		self._thread = threading.Thread(
			target=self._run,
			name=f"khitmee-profit-export-heartbeat-{export_log_name}",
			daemon=True,
		)

	def start(self):
		self._thread.start()
		return self

	def beat(self):
		connection = self.database._conn
		if connection is None:
			raise RuntimeError("profit export heartbeat database is not connected")
		cursor = connection.cursor()
		try:
			cursor.execute(
				f"UPDATE `tab{EXPORT_DOCTYPE}` SET `modified` = %s WHERE `name` = %s AND `status` = 'Running'",
				(self.now(), self.export_log_name),
			)
			rowcount = cursor.rowcount
			connection.commit()
			return rowcount
		except Exception:
			connection.rollback()
			raise
		finally:
			cursor.close()

	def _reconnect(self):
		connection = getattr(self.database, "_conn", None)
		if connection is not None:
			try:
				connection.close()
			except Exception:
				pass
		try:
			self.database._conn = None
			self.database._conn = self.database.get_connection()
			self.database._cursor = None
		except Exception as error:
			self.last_error = error

	def _record_failure(self, error):
		now = self.monotonic()
		if self.failure_started_at is None:
			self.failure_started_at = now
		else:
			self.retry_delay = min(self.retry_delay * 2, self.interval)
		self.last_error = error
		self._reconnect()
		failure = self._stale_failure()
		if failure is not None:
			self.failure = failure

	def _run_iteration(self):
		try:
			rowcount = self.beat()
		except Exception as error:
			self._record_failure(error)
			return self.failure is None
		if rowcount != 1:
			self.terminal = True
			return False
		self.last_successful_beat_at = self.monotonic()
		if self.failure is None:
			self.failure_started_at = None
			self.last_error = None
			self.retry_delay = self.retry_interval
		return True

	def _run(self):
		delay = 0
		while not self._stop_event.wait(delay):
			if not self._run_iteration():
				break
			delay = self.retry_delay if self.failure_started_at is not None else self.interval

	def _stale_failure(self):
		last_liveness_at = self.last_successful_beat_at
		if last_liveness_at is None:
			last_liveness_at = self.claimed_at
		if self.monotonic() - last_liveness_at > self.failure_timeout:
			return ProfitExportHeartbeatError(EXPORT_HEARTBEAT_FAILURE_REASON)
		return None

	def raise_if_failed(self):
		failure = self.failure or self._stale_failure()
		if failure is not None:
			self.failure = failure
			raise failure

	def close(self):
		self._stop_event.set()
		if self._thread.ident is not None:
			self._thread.join(timeout=5)
		if not self._thread.is_alive():
			try:
				self.database.close()
			except Exception as error:
				self.last_error = self.last_error or error


def _start_export_heartbeat(export_log_name):
	database = _open_export_heartbeat_connection()
	heartbeat = _ExportHeartbeat(export_log_name, database, now=_heartbeat_now_function())
	try:
		return heartbeat.start()
	except Exception:
		database.close()
		raise


def _abandoned_export_reason(export, now):
	status = _doc_get(export, "status")
	modified = _datetime_value(_doc_get(export, "modified"))
	if modified is None:
		return None
	if status == "Running":
		heartbeat_timeout = timedelta(seconds=EXPORT_HEARTBEAT_STALE_SECONDS)
		if modified + heartbeat_timeout < now:
			return ABANDONED_WORKER_REASON
	elif status == "Queued":
		enqueue_grace = timedelta(seconds=EXPORT_RECOVERY_GRACE_SECONDS)
		if modified + enqueue_grace > now:
			return None
		if _rq_job_is_active(_doc_get(export, "export_uuid"), _doc_get(export, "name")) is False:
			return ABANDONED_QUEUE_REASON
	return None


def _fail_abandoned_export(export, reason):
	frappe.db.sql(
		f"""
		UPDATE `tab{EXPORT_DOCTYPE}`
		SET `status` = 'Failed',
			`active_dedupe_key` = NULL,
			`error` = %s,
			`modified` = %s
		WHERE `name` = %s
			AND `status` = %s
			AND `modified` = %s
		""",
		(
			reason,
			_now_datetime(),
			_doc_get(export, "name"),
			_doc_get(export, "status"),
			_doc_get(export, "modified"),
		),
	)
	rows = frappe.db.sql("SELECT ROW_COUNT()")
	return bool(rows and rows[0][0])


def _recover_abandoned_export(export):
	"""Return True when admission must re-read this export before using it."""
	reason = _abandoned_export_reason(export, _now_datetime())
	if not reason:
		return False
	_fail_abandoned_export(export, reason)
	return True


def _get_active_export(active_dedupe_key):
	# A current read must see admissions committed after this request began.
	rows = frappe.db.sql(
		f"""
		SELECT `name`, `status`, `expires_at`, `artifact_published`, `active_dedupe_key`, `permission_fingerprint`,
			`modified`, `export_uuid`
		FROM `tab{EXPORT_DOCTYPE}`
		WHERE `active_dedupe_key` IS NOT NULL AND `status` IN ('Queued', 'Running')
		ORDER BY (`active_dedupe_key` = %s) DESC
		LIMIT 1 FOR UPDATE
		""",
		(active_dedupe_key,),
		as_dict=True,
	)
	return rows[0] if rows else None


def _get_live_active_export(active_dedupe_key):
	for _ in range(EXPORT_RECOVERY_SCAN_LIMIT):
		existing = _get_active_export(active_dedupe_key)
		if not existing or not _recover_abandoned_export(existing):
			return existing
	raise ProfitExportBusyError("Profit export recovery is still settling. Retry shortly.")


def _whitelist():
	if frappe is not None and hasattr(frappe, "whitelist"):
		return frappe.whitelist()
	return lambda function: function


@_whitelist()
def enqueue_profit_csv_export(filters: dict | str | None = None) -> ExportEnqueueResult:
	_require_frappe()
	if isinstance(filters, str):
		filters = json.loads(filters)
	return enqueue_profit_csv_export_for_user(filters or {}, frappe.session.user, source="ui")


@_whitelist()
def download_profit_csv_export(export_log_name: str):
	from khitmee_ops.api.profit_export import download_export

	return download_export(export_log_name)


@_whitelist()
def get_profit_csv_export_status(export_log_name: str):
	_require_frappe()
	doc = frappe.get_doc(EXPORT_DOCTYPE, export_log_name)
	user = frappe.session.user
	if user != _doc_get(doc, "requested_by"):
		raise frappe.PermissionError("Not permitted to view this profit export")
	filters = json.loads(_doc_get(doc, "filters_json"))
	authorize_profit_request(filters, user, require_export=True)
	if compute_permission_fingerprint(filters, user) != _doc_get(doc, "permission_fingerprint"):
		raise frappe.PermissionError("Profit export permission fingerprint changed")
	return _export_result(doc, deduplicated=False)


def enqueue_profit_csv_export_for_user(
	filters: dict, user: str, source: str = "cli"
) -> ExportEnqueueResult:
	_require_frappe()
	if not user:
		raise frappe.PermissionError("A profit export must be bound to an explicit user")
	if source not in {"ui", "cli"}:
		raise frappe.ValidationError("Profit export source must be ui or cli")

	normalized_filters = canonical_filters(filters)
	authorize_profit_request(normalized_filters, user, require_export=True)
	filters_json = canonical_filters_json(normalized_filters)
	filters_hash = hashlib.sha256(filters_json.encode("utf-8")).hexdigest()
	active_dedupe_key = f"{user}:{filters_hash}"

	permission_fingerprint = compute_permission_fingerprint(normalized_filters, user)
	_lock_export_admission()
	existing = _get_live_active_export(active_dedupe_key)
	if existing:
		if _doc_get(existing, "active_dedupe_key") != active_dedupe_key:
			raise ProfitExportBusyError("A profit export is already queued or running. Retry after it finishes.")
		if _doc_get(existing, "permission_fingerprint") != permission_fingerprint:
			raise frappe.PermissionError("Profit export permission fingerprint changed")
		return _export_result(existing, deduplicated=True)

	export_uuid = str(uuid.uuid4())
	expires_at = _now_datetime() + timedelta(hours=24)
	doc = frappe.get_doc(
		{
			"doctype": EXPORT_DOCTYPE,
			"requested_by": user,
			"filters_json": filters_json,
			"filters_hash": filters_hash,
			"source": source,
			"status": "Queued",
			"active_dedupe_key": active_dedupe_key,
			"export_uuid": export_uuid,
			"permission_fingerprint": permission_fingerprint,
			"artifact_published": 0,
			"exported_invoice_sha256": None,
			"row_count": 0,
			"expires_at": expires_at,
		}
	)
	doc.insert(ignore_permissions=True)

	def enqueue_after_commit():
		export_log_name = _doc_get(doc, "name")
		if source == "cli" and frappe.db.get_value(EXPORT_DOCTYPE, export_log_name, "status") != "Queued":
			return  # --run-sync claimed the job in the transaction that just committed.
		try:
			frappe.enqueue(
				"khitmee_ops.profit_summary.export_service.run_profit_csv_export",
				queue="long",
				timeout=EXPORT_TIMEOUT_SECONDS,
				job_id=export_uuid,
				export_log_name=export_log_name,
			)
		except Exception as error:
			_mark_export_failed(export_log_name, error, expected_status="Queued")
			raise

	frappe.db.after_commit.add(enqueue_after_commit)
	return _export_result(doc, deduplicated=False)


def _update_export_log(export_log_name, **fields):
	assignments = []
	params = []
	for fieldname, value in fields.items():
		if value is NULL:
			assignments.append(f"`{fieldname}` = NULL")
		else:
			assignments.append(f"`{fieldname}` = %s")
			params.append(value)
	assignments.append("`modified` = %s")
	params.append(_now_datetime())
	params.append(export_log_name)
	frappe.db.sql(
		f"UPDATE `tab{EXPORT_DOCTYPE}` SET {', '.join(assignments)} WHERE `name` = %s",
		params,
	)


class _NullSentinel:
	pass


NULL = _NullSentinel()


FENCED_COMPLETION_DIAGNOSTIC = "fenced late completion: export ownership was lost before worker finished"


def _sql_row_count():
	rows = frappe.db.sql("SELECT ROW_COUNT()")
	return int(rows[0][0]) if rows else 0


def _log_export_diagnostic(message):
	try:
		logger = getattr(frappe, "logger", None)
		if logger:
			logger().warning(message)
	except Exception:
		pass


def _surface_fenced_completion(export_log_name):
	state = _lock_export_state(export_log_name)
	status = _doc_get(state, "status") or "missing"
	diagnostic = f"{FENCED_COMPLETION_DIAGNOSTIC} (current status: {status})"
	_log_export_diagnostic(f"Profit export {export_log_name}: {diagnostic}")
	if not state or status != "Failed":
		return diagnostic

	export_uuid = _doc_get(state, "export_uuid")
	if export_uuid:
		_, final_path = get_export_paths(export_uuid)
		_, scope_path = _export_scope_paths(export_uuid)
		for path in (final_path, scope_path):
			_remove_file_quietly(path)

	error = _doc_get(state, "error") or ""
	if FENCED_COMPLETION_DIAGNOSTIC not in error:
		error = f"{error}\n{diagnostic}".strip()[:1000]
		frappe.db.sql(
			f"UPDATE `tab{EXPORT_DOCTYPE}` SET `error` = %s, `modified` = %s WHERE `name` = %s AND `status` = 'Failed'",
			(error, _now_datetime(), export_log_name),
		)
	return diagnostic


def _commit_completed_export(export_log_name, exported_invoice_sha256, row_count):
	frappe.db.sql(
		f"""
		UPDATE `tab{EXPORT_DOCTYPE}`
		SET `artifact_published` = 1,
			`exported_invoice_sha256` = %s,
			`active_dedupe_key` = NULL,
			`row_count` = %s,
			`status` = 'Completed',
			`error` = NULL,
			`modified` = %s
		WHERE `name` = %s
			AND `status` = 'Running'
		""",
		(exported_invoice_sha256, row_count, _now_datetime(), export_log_name),
	)
	if _sql_row_count() == 1:
		frappe.db.commit()
		return True
	_surface_fenced_completion(export_log_name)
	frappe.db.commit()
	return False


def _lock_export_state(export_log_name):
	rows = frappe.db.sql(
		f"""
		SELECT `status`, `expires_at`, `modified`, `error`, `export_uuid`, `artifact_published`
		FROM `tab{EXPORT_DOCTYPE}`
		WHERE `name` = %s FOR UPDATE
		""",
		(export_log_name,),
		as_dict=True,
	)
	return rows[0] if rows else None


def _mark_export_failed(export_log_name, error, *, expected_status):
	state = _lock_export_state(export_log_name)
	if not state or state["status"] != expected_status:
		frappe.db.rollback()
		return False
	_update_export_log(
		export_log_name,
		status="Failed",
		active_dedupe_key=NULL,
		error=str(error)[:1000],
	)
	frappe.db.commit()
	return True


def _claim_export(export_log_name) -> bool:
	"""Claim the temporary paths once, including when a queued job is redelivered."""
	state = _lock_export_state(export_log_name)
	if not state or state["status"] != "Queued" or state["expires_at"] <= _now_datetime():
		frappe.db.rollback()
		return False
	_update_export_log(export_log_name, status="Running", error=NULL)
	frappe.db.commit()
	return True


def _scrub_column_label(label):
	if frappe is not None and hasattr(frappe, "scrub"):
		return frappe.scrub(label)
	return str(label or "").replace(" ", "_").replace("-", "_").lower()


def _column_fieldnames(columns):
	return [
		str(column.get("fieldname") or _scrub_column_label(column.get("label")) or index)
		for index, column in enumerate(columns or [])
	]


def _column_headers(columns):
	return [str(column.get("label") or column.get("fieldname") or "") for column in columns or []]


CSV_FORMULA_PREFIXES = ("=", "+", "-", "@", chr(9), chr(13))


def _neutralize_formula(text: str) -> str:
	"""Stop spreadsheet apps from evaluating editable text (customer names, items).

	OWASP CSV injection guidance: prefix a quote to cells that start with a formula
	trigger.  Plain numbers such as "-12.5" are left alone.
	"""
	if not text or not text.startswith(CSV_FORMULA_PREFIXES):
		return text
	try:
		float(text)
		return text
	except ValueError:
		return "'" + text


def _csv_value(value):
	if value is None:
		return ""
	if hasattr(value, "isoformat"):
		return value.isoformat()
	if isinstance(value, str):
		return _neutralize_formula(value)
	return value


def _row_values(row, fieldnames):
	if hasattr(row, "get"):
		return [_csv_value(row.get(fieldname)) for fieldname in fieldnames]
	if isinstance(row, (list, tuple)):
		return [_csv_value(value) for value in row]
	return [_csv_value(row)]


# Other groupings still use the materialized report and retain their input cap.
MAX_EXPORT_INPUT_ROWS = 50_000


class _InvoiceExportTiming:
	def __init__(self, db):
		# Unbuffered return reads fetch their rows after Database.sql returns.
		self.sql_code = db.sql.__func__.__code__
		self.stream_code = db._return_as_iterator.__func__.__code__
		self.phases = {}
		self.phase = "final"

	def _phase(self, phase):
		return self.phases.setdefault(phase, {
			"sql_seconds": 0.0, "row_build_seconds": 0.0, "csv_write_seconds": 0.0,
			"publish_seconds": 0.0, "sql_calls": 0, "batches": 0, "invoices": 0, "rows": 0,
			"batch_splits": 0, "invoices_retried_after_split": 0,
		})

	@contextmanager
	def measure(self, phase, stage, *, sql=False):
		profile = cProfile.Profile() if sql else None
		started = time.perf_counter()
		try:
			with profile if profile else nullcontext():
				yield
		finally:
			elapsed = time.perf_counter() - started
			stats = self._phase(phase)
			if profile:
				for entry in profile.getstats():
					if entry.code is self.sql_code:
						stats["sql_calls"] += entry.callcount
					if entry.code is self.sql_code or entry.code is self.stream_code:
						stats["sql_seconds"] += entry.totaltime
						elapsed -= entry.totaltime
			field = {"build": "row_build_seconds", "write": "csv_write_seconds", "publish": "publish_seconds"}[stage]
			stats[field] += max(0.0, elapsed)

	def record_batch(self, invoices, rows):
		stats = self._phase(self.phase)
		stats["batches"] += 1
		stats["invoices"] += invoices
		stats["rows"] += rows

	def record_split(self, phase, invoices):
		stats = self._phase(phase)
		stats["batch_splits"] += 1
		stats["invoices_retried_after_split"] += invoices


@contextmanager
def _invoice_export_execution(filters, export_uuid):
	from khitmee_ops.khitmee_ops.report.fast_gross_profit.fast_gross_profit import invoice_export_preloads
	from khitmee_ops.khitmee_ops.report.fast_gross_profit.invoice_batches import EXPORT_DIRECT_CSV, EXPORT_TIMING

	if (filters.get("group_by") or "Invoice") != "Invoice":
		yield None
		return
	config = getattr(frappe, "conf", {})
	timing = _InvoiceExportTiming(frappe.db) if os.environ.get("KHITMEE_PROFIT_EXPORT_TIMING") == "1" else None
	token = EXPORT_TIMING.set(timing)
	direct_token = EXPORT_DIRECT_CSV.set(config.get("khitmee_export_direct_csv_projection") is True)
	try:
		with invoice_export_preloads(
			reuse_rounding_method=config.get("khitmee_export_reuse_rounding_method") is True,
		):
			yield timing
	finally:
		EXPORT_DIRECT_CSV.reset(direct_token)
		EXPORT_TIMING.reset(token)
		if timing:
			print("PROFIT_EXPORT_TIMING", json.dumps({"export_uuid": export_uuid, "phases": timing.phases}), flush=True)


@contextmanager
def _packed_parent_writer_scope(job_name):
	if (job_name is None
			or getattr(frappe, "conf", {}).get("khitmee_export_packed_parent_factored_diagnostic") is not True):
		yield
		return

	from khitmee_ops.khitmee_ops.report.fast_gross_profit.fast_gross_profit import _EXPORT_PRELOADS
	from khitmee_ops.khitmee_ops.report.fast_gross_profit.packed_parent_diagnostic import PackedParentDiagnostic

	preloads = _EXPORT_PRELOADS.get()
	if preloads is None:
		yield
		return

	diagnostic = PackedParentDiagnostic(frappe.local.db)
	token = _EXPORT_PRELOADS.set({**preloads, "packed_parent_diagnostic": diagnostic})
	try:
		with diagnostic.track_writer():
			yield
	finally:
		_EXPORT_PRELOADS.reset(token)
		# A diagnostic output failure must stay outside artifact publication.
		with suppress(Exception):
			print("PACKED_PARENT_FACTORED_DIAGNOSTIC " + json.dumps(
				diagnostic.receipt(job_name), sort_keys=True, allow_nan=False,
			), flush=True)


def _write_invoice_csv(filters, path, invoice_ids, export_scope, heartbeat=None, ledger_snapshot=None):
	from khitmee_ops.khitmee_ops.report.fast_gross_profit.fast_gross_profit import (
		_InvoiceCsvRows,
		_copy_report_filters,
		flag_restricted_adjustment,
		invoice_total_row,
	)
	from khitmee_ops.khitmee_ops.report.fast_gross_profit.invoice_batches import (
		EXPORT_INVOICE_BATCH_SIZE,
		EXPORT_DIRECT_CSV,
		EXPORT_TIMING,
		invoice_detail_columns,
		iter_invoice_detail_batches,
	)

	filters = _copy_report_filters({**filters, "group_by": "Invoice"})
	total_base_amount = total_buying_amount = 0
	row_count = 0
	incomplete_total = False
	with open(path, "w", newline="", encoding="utf-8") as csv_file:
		writer = csv.writer(csv_file)
		fieldnames = None
		options = {} if export_scope is None else {"export_scope": export_scope}
		if ledger_snapshot is not None:
			options["ledger_snapshot"] = ledger_snapshot
			if invoice_ids is None and export_scope is None and EXPORT_DIRECT_CSV.get():
				options["_direct_csv"] = True
		timing = EXPORT_TIMING.get()
		for columns, data in iter_invoice_detail_batches(
			filters, invoice_ids=invoice_ids, batch_size=EXPORT_INVOICE_BATCH_SIZE, **options
		):
			with timing.measure(timing.phase, "write") if timing else nullcontext():
				if heartbeat is not None:
					heartbeat.raise_if_failed()
				if fieldnames is None:
					writer.writerow(_column_headers(columns))
					fieldnames = _column_fieldnames(columns)
				direct = data if isinstance(data, _InvoiceCsvRows) else None
				rows = direct.rows if direct is not None else data
				if direct is not None:
					plan = [(direct.source_fields.get(name), name == "currency") for name in fieldnames]
					batch_start_row = row_count
				selling_field = "base_amount" if direct is not None else "selling_amount"
				for row in rows:
					if heartbeat is not None:
						heartbeat.raise_if_failed()
					if row.get("indent") == 1:
						if row.get("restricted_adjustment"):
							incomplete_total = True
						else:
							total_base_amount += row.get(selling_field) or 0.0
							total_buying_amount += row.get("buying_amount") or 0.0
					if direct is None:
						writer.writerow(_row_values(row, fieldnames))
					else:
						writer.writerow([
							_csv_value(direct.currency if currency else row.get(field) if field is not None else None)
							for field, currency in plan
						])
						rows[row_count - batch_start_row] = None
					row_count += 1
				csv_file.flush()
		with timing.measure("final", "build", sql=True) if timing else nullcontext():
			columns = invoice_detail_columns(filters) if fieldnames is None else None
			if not filters.currency:
				filters.currency = frappe.get_cached_value("Company", filters.company, "default_currency")
			total = invoice_total_row(filters, total_base_amount, total_buying_amount)
			if incomplete_total:
				flag_restricted_adjustment(total)
		with timing.measure("final", "write") if timing else nullcontext():
			if columns is not None:
				writer.writerow(_column_headers(columns))
				fieldnames = _column_fieldnames(columns)
			writer.writerow(_row_values(total, fieldnames))
			csv_file.flush()
	return row_count + 1


def write_profit_csv(filters, path, *, invoice_ids=None, export_scope=None, heartbeat=None, ledger_snapshot=None):
	group_by = (filters or {}).get("group_by") or "Invoice"
	if group_by == "Invoice":
		return _write_invoice_csv(
			filters or {}, path, invoice_ids, export_scope, heartbeat=heartbeat, ledger_snapshot=ledger_snapshot
		)

	if invoice_ids is None:
		from khitmee_ops.profit_summary.budget import preflight_detail_input_rows

		input_rows = preflight_detail_input_rows(filters, cap=MAX_EXPORT_INPUT_ROWS)
		if input_rows > MAX_EXPORT_INPUT_ROWS:
			raise frappe.ValidationError(
				f"Profit export input cap exceeded ({MAX_EXPORT_INPUT_ROWS} invoice lines); narrow the date range"
			)
	options = {} if export_scope is None else {"export_scope": export_scope}
	columns, data = run_detail_gross_profit(filters, invoice_ids=invoice_ids, enforce_budget=False, **options)
	if max(len(data) - 1, 0) > MAX_EXPORT_GROUPS:
		raise frappe.ValidationError(f"Profit export group cap exceeded ({MAX_EXPORT_GROUPS} groups)")

	fieldnames = _column_fieldnames(columns)
	row_count = 0
	with open(path, "w", newline="", encoding="utf-8") as csv_file:
		writer = csv.writer(csv_file)
		writer.writerow(_column_headers(columns))
		for row in data:
			if heartbeat is not None:
				heartbeat.raise_if_failed()
			writer.writerow(_row_values(row, fieldnames))
			row_count += 1
			if row_count % EXPORT_FLUSH_LINES == 0:
				csv_file.flush()
	return row_count


def _remove_file_quietly(path):
	try:
		if path and os.path.exists(path):
			os.remove(path)
	except OSError:
		pass


def _begin_repeatable_read_snapshot():
	frappe.db.sql("SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ")
	frappe.db.sql("START TRANSACTION WITH CONSISTENT SNAPSHOT, READ ONLY")


def _export_ledger_snapshot(filters, path, invoice_ids, heartbeat):
	if invoice_ids is not None:
		return None
	config = getattr(frappe, "conf", {})
	if config.get("khitmee_export_ledger_snapshot") is not True:
		return None
	if filters.get("group_by", "Invoice") != "Invoice" or not filters.get("company"):
		return None
	if filters.keys() - {"company", "group_by", "from_date", "to_date", "currency"}:
		return None
	first, last = (_datetime_value(filters.get(key)) for key in ("from_date", "to_date"))
	# A full history scan is only a candidate for broad company exports.
	if first is None or last is None or (last.date() - first.date()).days < 89:
		return None
	from khitmee_ops.khitmee_ops.report.fast_gross_profit.ledger_snapshot import ExportLedgerSnapshot

	return ExportLedgerSnapshot(
		frappe.db, filters["company"], f"{path}.ledger.sqlite", heartbeat,
		certify_detail_row_limit=config.get("khitmee_export_ledger_detail_certificate") is True,
	)


def run_profit_csv_export(export_log_name):
	_require_frappe()
	doc = frappe.get_doc(EXPORT_DOCTYPE, export_log_name)
	if _doc_get(doc, "status") in {"Completed", "Failed", "Expired"}:
		return

	if not _claim_export(export_log_name):
		return

	previous_user = frappe.session.user
	temporary_paths = []
	renamed_paths = []
	heartbeat = None
	try:
		heartbeat = _start_export_heartbeat(export_log_name)
		_begin_repeatable_read_snapshot()
		filters = json.loads(_doc_get(doc, "filters_json") or "{}")
		requested_by = _doc_get(doc, "requested_by")
		frappe.set_user(requested_by)
		authorize_profit_request(filters, requested_by, require_export=True)
		live_fingerprint = compute_permission_fingerprint(filters, requested_by)
		if live_fingerprint != _doc_get(doc, "permission_fingerprint"):
			raise frappe.PermissionError("Profit export permission fingerprint changed")

		invoice_ids = None
		exported_invoice_sha256 = None
		export_scope = None
		if has_restricted_match_conditions(filters, requested_by):
			exported_invoice_sha256, invoice_ids, truncated = compute_exported_invoice_digest(
				filters, requested_by
			)
			if truncated:
				raise frappe.PermissionError(
					f"Restricted profit exports are limited to {RESTRICTED_EXPORT_MAX_INVOICES} invoices"
				)
			export_scope = _ExportInvoiceScope(build_sales_invoice_match_conditions())

		export_uuid = _doc_get(doc, "export_uuid")
		temporary_path, final_path = get_export_paths(export_uuid)
		temporary_paths.append(temporary_path)
		snapshot = _export_ledger_snapshot(filters, temporary_path, invoice_ids, heartbeat)
		options = {} if snapshot is None else {"ledger_snapshot": snapshot}
		packed_job = export_log_name if snapshot is not None and invoice_ids is None and export_scope is None else None
		with _invoice_export_execution(filters, export_uuid) as timing:
			try:
				with _packed_parent_writer_scope(packed_job):
					row_count = write_profit_csv(
						filters, temporary_path, invoice_ids=invoice_ids,
						export_scope=export_scope, heartbeat=heartbeat, **options,
					)
			finally:
				if snapshot is not None:
					snapshot.close()
					print(
						f"Profit export ledger snapshot matched {snapshot.hits} keys, "
						f"native lookup for {snapshot.native_keys} keys, job {export_log_name}, "
						f"detail_certificate={snapshot.detail_certificate_status}, "
						f"certified_detail_chunks={snapshot.certified_detail_chunks}, "
						f"counted_detail_chunks={snapshot.counted_detail_chunks}, "
						f"unmatched_ledger_chunks={snapshot.unmatched_ledger_chunks}",
						flush=True,
					)
			with timing.measure("final", "publish") if timing else nullcontext():
				if export_scope is not None:
					scope_tmp, scope_path = _export_scope_paths(export_uuid)
					temporary_paths.append(scope_tmp)
					_write_export_scope(
						scope_tmp, doc, exported_invoice_sha256, export_scope.invoice_names,
						hidden_invoice_names=export_scope.hidden_invoice_names,
					)
				if heartbeat is not None:
					heartbeat.raise_if_failed()
				# The heartbeat may have updated this row after the report's read view
				# opened. Publish the sealed files under a current row lock instead.
				frappe.db.commit()
				if _doc_get(_lock_export_state(export_log_name), "status") != "Running":
					_surface_fenced_completion(export_log_name)
					frappe.db.commit()
					return
				# Closing the read view or waiting for this lock can outlast liveness.
				if heartbeat is not None:
					heartbeat.raise_if_failed()
				if export_scope is not None:
					os.replace(scope_tmp, scope_path)
					renamed_paths.append(scope_path)
				os.replace(temporary_path, final_path)
				renamed_paths.append(final_path)
				_commit_completed_export(
					export_log_name,
					exported_invoice_sha256,
					row_count,
				)
	except Exception as error:
		frappe.db.rollback()
		if _mark_export_failed(export_log_name, error, expected_status="Running"):
			for path in renamed_paths:
				_remove_file_quietly(path)
		raise
	finally:
		if heartbeat is not None:
			heartbeat.close()
		for path in temporary_paths:
			_remove_file_quietly(path)
		frappe.set_user(previous_user)


def _expired_export_logs(now):
	return frappe.get_all(
		EXPORT_DOCTYPE,
		filters=[["expires_at", "<=", now]],
		fields=["name", "status", "export_uuid", "expires_at", "artifact_published", "exported_invoice_sha256"],
	)


def cleanup_expired_exports():
	_require_frappe()
	now = _now_datetime()
	expired_count = 0
	for doc in _expired_export_logs(now):
		name = _doc_get(doc, "name")
		state = _lock_export_state(name)
		if not state or state["expires_at"] > now:
			continue
		if state["status"] == "Running" and state["modified"] + timedelta(seconds=EXPORT_TIMEOUT_SECONDS) > now:
			continue  # A worker can start just before the original expiry.
		export_uuid = _doc_get(doc, "export_uuid")
		temporary_path, final_path = get_export_paths(export_uuid)
		for path in (temporary_path, final_path, f"{temporary_path}.ledger.sqlite", *_export_scope_paths(export_uuid)):
			_remove_file_quietly(path)
		if state["status"] != "Expired":
			_update_export_log(
				name,
				status="Expired",
				active_dedupe_key=NULL,
			)
			expired_count += 1
	frappe.db.commit()
	return expired_count
