"""Token-authenticated internal scheduler hooks for khitmee-edge Tokio scheduler.

Allows khitmee-edge's Tokio background loop (`KHITMEE_REPOST_HOOK_URL` and
`KHITMEE_SALE_POSTING_HOOK_URL`) to trigger ERPNext Oracle `repost_entries`
and `dispatch_pending_sales` cleanly without running legacy Python scheduler
or RQ worker containers.

Security model (fail-closed):
- Rejects unauthenticated/missing-token callers with HTTP 403 (`PermissionError`).
- Accepts constant-time (`hmac.compare_digest`) matches against:
  1. `X-Khitmee-Parity-Token: <token>` or `Authorization: Bearer <token>` using
     `KHITMEE_SCHEDULER_TOKEN` (or `KHITMEE_PARITY_TOKEN` on non-live sites).
  2. `Authorization: <exact>` matching `KHITMEE_ORACLE_AUTH`.
  3. An already-authenticated `Administrator` session (e.g. Frappe API key
     `Authorization: token <key>:<secret>`).
- On protected live sites (`khitmee.localhost` / `*.khitmee.localhost`), refuses
  execution unless an explicit non-default `KHITMEE_SCHEDULER_TOKEN` (>= 16 chars)
  is configured.
"""

from __future__ import annotations

import hmac
import os

try:  # pragma: no cover - offline unit tests stub frappe before import
	import frappe
except ImportError:  # pragma: no cover
	frappe = None

_LOCAL_NON_LIVE_SITES = ("bench-loadtest.localhost", "test_site", "frontend", "localhost", "127.0.0.1")
_DEFAULT_DEV_TOKEN = "khitmee-local-parity"
_MIN_LIVE_TOKEN_LEN = 16
_REPOST_ENTRIES_METHOD = "erpnext.stock.doctype.repost_item_valuation.repost_item_valuation.repost_entries"
_REPOST_ENTRIES_JOB_ID = "khitmee_repost_entries"
_REPOST_ENTRIES_TIMEOUT_SECONDS = 3600


def _whitelist_post():
	if frappe is not None and hasattr(frappe, "whitelist"):
		return frappe.whitelist(allow_guest=True, methods=["POST"])
	return lambda fn: fn


def _current_site(frappe_mod) -> str:
	local = getattr(frappe_mod, "local", None)
	return str(getattr(local, "site", None) or getattr(frappe_mod, "site", None) or "").strip().lower()


def _is_live_site(site: str) -> bool:
	normalized = str(site or "").strip().lower()
	if not normalized:
		return True
	if normalized in _LOCAL_NON_LIVE_SITES:
		return False
	return True


def _compare_secret(left: str, right: str) -> bool:
	return hmac.compare_digest(left.encode("utf-8"), right.encode("utf-8"))


def _get_header(frappe_mod, name: str) -> str:
	getter = getattr(frappe_mod, "get_request_header", None)
	if callable(getter):
		val = getter(name)
		if val:
			return str(val).strip()
	req = getattr(frappe_mod, "request", None) or getattr(getattr(frappe_mod, "local", None), "request", None)
	headers = getattr(req, "headers", None)
	if headers is not None:
		try:
			val = headers.get(name)
		except Exception:
			val = None
		if val:
			return str(val).strip()
	return ""


def _throw_permission_error(frappe_mod, message: str) -> None:
	exc_cls = getattr(frappe_mod, "PermissionError", PermissionError)
	if frappe_mod is not None and hasattr(frappe_mod, "throw"):
		frappe_mod.throw(message, exc_cls)
	raise exc_cls(message)


def authorize_internal_scheduler(frappe_mod=None) -> str:
	"""Validate fail-closed internal scheduler auth; return authenticated actor label."""
	fm = frappe_mod if frappe_mod is not None else frappe
	site = _current_site(fm)

	explicit_sched_token = (os.environ.get("KHITMEE_SCHEDULER_TOKEN") or "").strip()
	parity_token = (os.environ.get("KHITMEE_PARITY_TOKEN") or "").strip()
	oracle_auth = (os.environ.get("KHITMEE_ORACLE_AUTH") or "").strip()

	if _is_live_site(site):
		if (
			not explicit_sched_token
			or explicit_sched_token == _DEFAULT_DEV_TOKEN
			or len(explicit_sched_token) < _MIN_LIVE_TOKEN_LEN
		):
			_throw_permission_error(
				fm,
				"Internal scheduler hook is disabled on live site without an explicit strong KHITMEE_SCHEDULER_TOKEN",
			)
		expected_token = explicit_sched_token
		if _DEFAULT_DEV_TOKEN in oracle_auth:
			oracle_auth = ""
	else:
		expected_token = explicit_sched_token or parity_token

	req_parity_token = _get_header(fm, "X-Khitmee-Parity-Token")
	req_auth = _get_header(fm, "Authorization")

	if expected_token and req_parity_token and _compare_secret(req_parity_token, expected_token):
		return "token:x-khitmee-parity-token"

	if expected_token and req_auth:
		parts = req_auth.split(None, 1)
		if len(parts) == 2 and parts[0].lower() == "bearer" and _compare_secret(parts[1].strip(), expected_token):
			return "token:bearer"

	if oracle_auth and req_auth and _compare_secret(req_auth, oracle_auth):
		return "token:oracle-auth"

	session = getattr(fm, "session", None)
	session_user = str(getattr(session, "user", None) or "")
	if session_user == "Administrator":
		return "session:Administrator"

	_throw_permission_error(fm, "Unauthorized internal scheduler hook request")
	return ""  # pragma: no cover


def _run_as_administrator(frappe_mod, fn):
	previous_user = str(getattr(getattr(frappe_mod, "session", None), "user", None) or "Guest")
	switched = previous_user != "Administrator"
	if switched:
		frappe_mod.set_user("Administrator")
	try:
		return fn()
	finally:
		if switched:
			frappe_mod.set_user(previous_user)


def _enqueue_repost_entries(frappe_mod):
	return frappe_mod.enqueue(
		_REPOST_ENTRIES_METHOD,
		queue="long",
		timeout=_REPOST_ENTRIES_TIMEOUT_SECONDS,
		job_id=_REPOST_ENTRIES_JOB_ID,
		deduplicate=True,
	)


@_whitelist_post()
def trigger_repost_entries():
	"""Trigger ERPNext `repost_entries` from khitmee-edge Tokio scheduler."""
	actor = authorize_internal_scheduler(frappe)
	job = _run_as_administrator(frappe, lambda: _enqueue_repost_entries(frappe))
	return {"ok": True, "job": "repost_entries", "actor": actor, "queued": job is not None}


@_whitelist_post()
def trigger_dispatch_pending_sales():
	"""Trigger Khitmee `dispatch_pending_sales` from khitmee-edge Tokio scheduler."""
	actor = authorize_internal_scheduler(frappe)

	def _exec():
		from khitmee_ops.api.sale_posting import dispatch_pending_sales

		return dispatch_pending_sales()

	result = _run_as_administrator(frappe, _exec)
	return {"ok": True, "job": "dispatch_pending_sales", "actor": actor, "result": result}
