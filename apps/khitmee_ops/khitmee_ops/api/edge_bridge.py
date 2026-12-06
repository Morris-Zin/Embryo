"""Thin opt-in parity dispatch bridge from khitmee_ops to khitmee-edge.

Disabled by default (no-op unless KHITMEE_EDGE_URL is set in the environment).
Used during parity verification so tools/perf_parity.py --require-db can exercise
the live Rust khitmee-edge service without modifying ERPNext/Frappe core.
"""

from __future__ import annotations

import json
import os
import threading
import urllib.error
import urllib.parse
import urllib.request

_DEFAULT_TIMEOUT_S = 30.0
_DEFAULT_SECTIONS = frozenset(("search", "gp", "voucher"))
_DEFAULT_PARITY_TOKEN = "khitmee-local-parity"
_FORBIDDEN_HOSTS = ("khitmee.localhost",)
_FORBIDDEN_PORTS = (18085,)
_BRIDGE_STATE = threading.local()


def edge_base_url() -> str | None:
	raw = (os.environ.get("KHITMEE_EDGE_URL") or "").strip().rstrip("/")
	if not raw:
		return None
	parsed = urllib.parse.urlparse(raw)
	host = (parsed.hostname or "").lower()
	if host in _FORBIDDEN_HOSTS or host.endswith(".khitmee.localhost") or parsed.port in _FORBIDDEN_PORTS:
		raise ValueError(f"Refusing to dispatch parity traffic to protected live stack: {raw}")
	return raw


def _enabled_sections() -> frozenset[str]:
	raw = (os.environ.get("KHITMEE_EDGE_SECTIONS") or "").strip()
	if not raw:
		return _DEFAULT_SECTIONS
	return frozenset(part.strip().lower() for part in raw.split(",") if part.strip())


def _parity_token() -> str:
	return (os.environ.get("KHITMEE_PARITY_TOKEN") or _DEFAULT_PARITY_TOKEN).strip()


def edge_enabled_for(section: str) -> bool:
	if getattr(_BRIDGE_STATE, "active", False):
		return False
	url = edge_base_url()
	if not url:
		return False
	if section.lower() not in _enabled_sections():
		return False
	if section.lower() == "voucher" and (os.environ.get("KHITMEE_EDGE_VOUCHER_DISPATCH") or "").strip() != "1":
		return False
	return True


def _strict_mode() -> bool:
	return (os.environ.get("KHITMEE_EDGE_STRICT") or "").strip() in {"1", "true", "True"}


def _timeout_seconds() -> float:
	raw = (os.environ.get("KHITMEE_EDGE_TIMEOUT") or "").strip()
	if not raw:
		return _DEFAULT_TIMEOUT_S
	try:
		return max(1.0, float(raw))
	except ValueError:
		return _DEFAULT_TIMEOUT_S


def _is_reentrant_request(frappe_mod) -> bool:
	"""Prevent backend -> khitmee-edge -> backend proxy loops."""
	if getattr(_BRIDGE_STATE, "active", False):
		return True
	req = getattr(frappe_mod, "request", None) or getattr(getattr(frappe_mod, "local", None), "request", None)
	headers = getattr(req, "headers", None)
	if headers is None:
		return False
	for header in ("X-Khitmee-Parity-Bridge", "X-Khitmee-Handled-By", "X-Khitmee-Edge-Handler"):
		try:
			val = headers.get(header)
		except Exception:
			val = None
		if val:
			return True
	return False


def _has_uncommitted_db_writes(frappe_mod) -> bool:
	"""Avoid external read dispatch when the caller holds uncommitted SAVEPOINT writes."""
	if (os.environ.get("KHITMEE_EDGE_ALLOW_DIRTY_TX") or "").strip() == "1":
		return False
	db = getattr(frappe_mod, "db", None)
	try:
		return int(getattr(db, "transaction_writes", 0) or 0) > 0
	except (TypeError, ValueError):
		return False


def _session_sid(frappe_mod) -> str | None:
	session = getattr(frappe_mod, "session", None)
	sid = getattr(session, "sid", None)
	if not sid or str(sid) == "Guest":
		return None
	return str(sid)


def _session_user(frappe_mod) -> str:
	session = getattr(frappe_mod, "session", None)
	return str(getattr(session, "user", None) or "Guest")


def _use_internal_parity_route(frappe_mod) -> bool:
	"""In sidecar runners without an HTTP sid cookie, use /internal/parity/* with token auth."""
	return _session_sid(frappe_mod) is None and _session_user(frappe_mod) != "Guest"


def _is_fallback_response(resp_headers: dict[str, str]) -> tuple[bool, str]:
	handler = (resp_headers.get("x-khitmee-edge-handler") or "").strip().lower()
	legacy = (resp_headers.get("x-khitmee-edge-fallback") or "").strip()
	reason = (
		resp_headers.get("x-khitmee-edge-fallback-reason")
		or resp_headers.get("x-khitmee-fallback-reason")
		or "unknown"
	)
	if handler == "fallback" or legacy == "1":
		return True, reason
	return False, ""


def _request_headers(
	frappe_mod, *, content_type: str | None = None, include_parity_token: bool = False
) -> dict[str, str]:
	headers = {
		"Accept": "application/json",
		"X-Khitmee-Parity-Bridge": "1",
	}
	if content_type:
		headers["Content-Type"] = content_type
	if include_parity_token:
		headers["X-Khitmee-Parity-Token"] = _parity_token()

	local = getattr(frappe_mod, "local", None)
	site = getattr(local, "site", None) or getattr(frappe_mod, "site", None) or ""
	if site:
		lowered = str(site).lower()
		if lowered in _FORBIDDEN_HOSTS or lowered.endswith(".khitmee.localhost"):
			raise ValueError(f"Refusing parity dispatch for protected live site: {site}")
		headers["X-Frappe-Site-Name"] = str(site)
		headers["Host"] = str(site)

	sid = _session_sid(frappe_mod)
	if sid:
		headers["Cookie"] = f"sid={sid}"
	user = _session_user(frappe_mod)
	if user:
		headers["X-Khitmee-Parity-User"] = user

	session = getattr(frappe_mod, "session", None)
	session_data = getattr(session, "data", None)
	csrf_token = None
	if isinstance(session_data, dict):
		csrf_token = session_data.get("csrf_token")
	elif session_data is not None:
		csrf_token = getattr(session_data, "csrf_token", None)
	if csrf_token:
		headers["X-Frappe-CSRF-Token"] = str(csrf_token)

	return headers


def _http_call(
	method: str,
	path: str,
	*,
	frappe_mod,
	query: dict | None = None,
	json_body: dict | None = None,
	include_parity_token: bool = False,
) -> tuple[int, dict[str, str], dict] | None:
	base = edge_base_url()
	if not base:
		return None

	url = f"{base}{path}"
	if query:
		filtered = {k: v for k, v in query.items() if v is not None}
		if filtered:
			url = f"{url}?{urllib.parse.urlencode(filtered)}"

	data = None
	content_type = None
	if json_body is not None:
		data = json.dumps(json_body, default=str).encode("utf-8")
		content_type = "application/json"

	headers = _request_headers(
		frappe_mod, content_type=content_type, include_parity_token=include_parity_token
	)
	req = urllib.request.Request(url, data=data, headers=headers, method=method)

	_BRIDGE_STATE.active = True
	try:
		try:
			with urllib.request.urlopen(req, timeout=_timeout_seconds()) as resp:
				status = int(getattr(resp, "status", 200))
				resp_headers = {k.lower(): v for k, v in resp.headers.items()}
				raw_body = resp.read()
		except urllib.error.HTTPError as exc:
			status = int(exc.code)
			resp_headers = {k.lower(): v for k, v in (exc.headers.items() if exc.headers else ())}
			raw_body = exc.read()
			is_fallback, reason = _is_fallback_response(resp_headers)
			if is_fallback:
				if _strict_mode():
					raise RuntimeError(f"khitmee-edge fell back to Oracle on HTTP {status} (reason={reason!r})") from exc
				return None
			try:
				parsed = json.loads(raw_body.decode("utf-8")) if raw_body else {}
			except ValueError:
				parsed = {"raw": raw_body.decode("utf-8", errors="replace")}
			return status, resp_headers, parsed
		except (urllib.error.URLError, TimeoutError, OSError):
			if _strict_mode():
				raise
			return None
	finally:
		_BRIDGE_STATE.active = False

	is_fallback, reason = _is_fallback_response(resp_headers)
	if is_fallback:
		if _strict_mode():
			raise RuntimeError(f"khitmee-edge fell back to Oracle (reason={reason!r})")
		return None

	try:
		parsed = json.loads(raw_body.decode("utf-8")) if raw_body else {}
	except ValueError:
		if _strict_mode():
			raise
		return None
	return status, resp_headers, parsed


def _unwrap_internal_parity_result(frappe_mod, status: int, body: dict):
	"""Decode `/internal/parity/{op}` JSON envelope (`handled`, `result`, `fallback_reason`, `error_status`)."""
	if not isinstance(body, dict):
		if _strict_mode():
			raise RuntimeError(f"Unexpected /internal/parity payload: {type(body).__name__}")
		return None
	if body.get("handled") is False:
		reason = body.get("fallback_reason") or "unknown"
		if _strict_mode():
			raise RuntimeError(f"khitmee-edge /internal/parity fell back to Oracle (reason={reason!r})")
		return None
	err_status = body.get("error_status")
	if err_status is not None or status >= 400:
		code = int(err_status or status)
		_raise_frappe_error_if_needed(frappe_mod, code, body)
	return body.get("result")


def _raise_frappe_error_if_needed(frappe_mod, status: int, body: dict) -> None:
	if 200 <= status < 300:
		return
	exc_type = str(body.get("exc_type") or "")
	message = str(body.get("exception") or body.get("error") or body.get("message") or f"khitmee-edge HTTP {status}")
	if status == 403 or exc_type == "PermissionError":
		exc_cls = getattr(frappe_mod, "PermissionError", PermissionError)
		frappe_mod.throw(message, exc_cls)
	if status == 417 or exc_type == "ValidationError":
		exc_cls = getattr(frappe_mod, "ValidationError", ValueError)
		frappe_mod.throw(message, exc_cls)
	raise RuntimeError(f"khitmee-edge returned HTTP {status}: {message}")


def dispatch_search_items(
	frappe_mod,
	*,
	q,
	warehouse,
	price_list=None,
	limit=15,
	customer=None,
	uom=None,
	include_rates=True,
) -> dict | None:
	"""Optionally dispatch search_items to khitmee-edge when KHITMEE_EDGE_URL is set."""
	if not edge_enabled_for("search") or _is_reentrant_request(frappe_mod) or _has_uncommitted_db_writes(frappe_mod):
		return None

	if _use_internal_parity_route(frappe_mod):
		result = _http_call(
			"POST",
			"/internal/parity/search_items",
			frappe_mod=frappe_mod,
			include_parity_token=True,
			json_body={
				"user": _session_user(frappe_mod),
				"rollback": False,
				"payload": {
					"q": "" if q is None else str(q),
					"warehouse": warehouse,
					"price_list": price_list,
					"limit": int(limit),
					"customer": customer,
					"uom": uom,
					"include_rates": bool(include_rates),
				},
			},
		)
		if result is None:
			return None
		status, _headers, body = result
		payload = _unwrap_internal_parity_result(frappe_mod, status, body)
		if payload is None:
			return None
		if isinstance(payload, dict) and isinstance(payload.get("items"), list):
			return payload
		if _strict_mode():
			raise RuntimeError(f"Unexpected khitmee-edge search_items payload: {type(payload).__name__}")
		return None

	result = _http_call(
		"GET",
		"/api/method/khitmee_ops.api.search.search_items",
		frappe_mod=frappe_mod,
		query={
			"q": "" if q is None else str(q),
			"warehouse": warehouse,
			"price_list": price_list,
			"limit": limit,
			"customer": customer,
			"uom": uom,
			"include_rates": "1" if include_rates else "0",
		},
	)
	if result is None:
		return None
	status, _headers, body = result
	_raise_frappe_error_if_needed(frappe_mod, status, body)
	payload = body.get("message") if isinstance(body, dict) and "message" in body else body
	if isinstance(payload, dict) and isinstance(payload.get("items"), list):
		return payload
	if _strict_mode():
		raise RuntimeError(f"Unexpected khitmee-edge search_items payload: {type(payload).__name__}")
	return None


def dispatch_fast_gross_profit(frappe_mod, filters: dict) -> tuple | None:
	"""Optionally dispatch Fast Gross Profit to khitmee-edge when KHITMEE_EDGE_URL is set."""
	if not edge_enabled_for("gp") or _is_reentrant_request(frappe_mod) or _has_uncommitted_db_writes(frappe_mod):
		return None

	clean_filters = dict(filters or {})
	if _use_internal_parity_route(frappe_mod):
		result = _http_call(
			"POST",
			"/internal/parity/query_report",
			frappe_mod=frappe_mod,
			include_parity_token=True,
			json_body={
				"user": _session_user(frappe_mod),
				"rollback": False,
				"payload": {
					"report_name": "Fast Gross Profit",
					"filters": clean_filters,
					"ignore_prepared_report": True,
					"are_default_filters": False,
				},
			},
		)
		if result is None:
			return None
		status, _headers, body = result
		envelope = _unwrap_internal_parity_result(frappe_mod, status, body)
		if envelope is None:
			return None
	else:
		result = _http_call(
			"POST",
			"/api/method/frappe.desk.query_report.run",
			frappe_mod=frappe_mod,
			json_body={
				"report_name": "Fast Gross Profit",
				"filters": clean_filters,
				"ignore_prepared_report": 1,
				"are_default_filters": False,
			},
		)
		if result is None:
			return None
		status, _headers, body = result
		_raise_frappe_error_if_needed(frappe_mod, status, body)
		envelope = body.get("message") if isinstance(body, dict) and "message" in body else body

	if not isinstance(envelope, dict):
		if _strict_mode():
			raise RuntimeError(f"Unexpected khitmee-edge query_report payload: {type(envelope).__name__}")
		return None
	columns = envelope.get("columns")
	rows = envelope.get("result")
	if not isinstance(columns, list) or not isinstance(rows, list):
		if _strict_mode():
			raise RuntimeError("khitmee-edge query_report response missing columns/result lists")
		return None
	message = envelope.get("message")
	if message and not rows:
		return columns, rows, str(message)
	return columns, rows


def dispatch_submit_sale(frappe_mod, payload: dict) -> dict | None:
	"""Optionally dispatch submit_sale to khitmee-edge when explicitly enabled."""
	if not edge_enabled_for("voucher") or _is_reentrant_request(frappe_mod):
		return None
	if _use_internal_parity_route(frappe_mod):
		result = _http_call(
			"POST",
			"/internal/parity/submit_sale",
			frappe_mod=frappe_mod,
			include_parity_token=True,
			json_body={"user": _session_user(frappe_mod), "rollback": False, "payload": payload},
		)
		if result is None:
			return None
		status, _headers, body = result
		msg = _unwrap_internal_parity_result(frappe_mod, status, body)
		if msg is None:
			return None
	else:
		result = _http_call(
			"POST",
			"/api/method/khitmee_ops.api.vouchers.submit_sale",
			frappe_mod=frappe_mod,
			json_body=payload,
		)
		if result is None:
			return None
		status, _headers, body = result
		if status == 202:
			local = getattr(frappe_mod, "local", None)
			if local is not None and hasattr(local, "response") and isinstance(local.response, dict):
				local.response["http_status_code"] = 202
			return body.get("message") if isinstance(body, dict) and "message" in body else body
		_raise_frappe_error_if_needed(frappe_mod, status, body)
		msg = body.get("message") if isinstance(body, dict) and "message" in body else body
	if isinstance(msg, dict) and msg.get("voucher_no"):
		return msg
	if _strict_mode():
		raise RuntimeError(f"Unexpected khitmee-edge submit_sale response: {msg!r}")
	return None


def dispatch_submit_transfer(frappe_mod, payload: dict) -> dict | None:
	"""Optionally dispatch submit_transfer to khitmee-edge when explicitly enabled."""
	if not edge_enabled_for("voucher") or _is_reentrant_request(frappe_mod):
		return None
	if _use_internal_parity_route(frappe_mod):
		result = _http_call(
			"POST",
			"/internal/parity/submit_transfer",
			frappe_mod=frappe_mod,
			include_parity_token=True,
			json_body={"user": _session_user(frappe_mod), "rollback": False, "payload": payload},
		)
		if result is None:
			return None
		status, _headers, body = result
		msg = _unwrap_internal_parity_result(frappe_mod, status, body)
		if msg is None:
			return None
	else:
		result = _http_call(
			"POST",
			"/api/method/khitmee_ops.api.vouchers.submit_transfer",
			frappe_mod=frappe_mod,
			json_body=payload,
		)
		if result is None:
			return None
		status, _headers, body = result
		_raise_frappe_error_if_needed(frappe_mod, status, body)
		msg = body.get("message") if isinstance(body, dict) and "message" in body else body
	if isinstance(msg, dict) and msg.get("voucher_no"):
		return msg
	if _strict_mode():
		raise RuntimeError(f"Unexpected khitmee-edge submit_transfer response: {msg!r}")
	return None
