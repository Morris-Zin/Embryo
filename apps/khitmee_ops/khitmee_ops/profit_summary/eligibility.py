"""Authorization and fail-closed Summary eligibility checks."""

from __future__ import annotations

import json
import re
from contextlib import contextmanager

try:  # pragma: no cover - offline tests install a stub before importing
	import frappe
except ImportError:  # pragma: no cover
	frappe = None

ALLOWED_SUMMARY_FILTER_KEYS = frozenset(
	{"company", "from_date", "to_date", "group_by", "warehouse", "include_returned_invoices", "currency"}
)
SALES_INVOICE_SCOPE_BATCH_SIZE = 256

LINK_FILTER_DOCTYPES = {
	"company": "Company",
	"warehouse": "Warehouse",
	"sales_invoice": "Sales Invoice",
	"customer": "Customer",
	"item_code": "Item",
	"item_group": "Item Group",
	"brand": "Brand",
	"cost_center": "Cost Center",
	"project": "Project",
	"territory": "Territory",
	"sales_person": "Sales Person",
}
MULTI_SELECT_LINK_FILTERS = frozenset({"cost_center", "project"})


def _require_frappe():
	if frappe is None:
		raise RuntimeError("profit eligibility requires Frappe")
	return frappe


def _validation_error(message):
	exc_type = getattr(_require_frappe(), "ValidationError", Exception)
	raise exc_type(message)


def _permission_error(message):
	exc_type = getattr(_require_frappe(), "PermissionError", PermissionError)
	raise exc_type(message)


def _session_user():
	session = getattr(_require_frappe(), "session", None)
	return getattr(session, "user", None) or "Guest"


@contextmanager
def _bound_user(user):
	frappe_obj = _require_frappe()
	previous = _session_user()
	bound_user = user or previous
	set_user = getattr(frappe_obj, "set_user", None)
	if bound_user == previous or not callable(set_user):
		yield bound_user
		return
	set_user(bound_user)
	try:
		yield bound_user
	finally:
		set_user(previous)


def _has_permission(doctype, ptype, user=None, doc=None):
	frappe_obj = _require_frappe()
	kwargs = {"user": user}
	if doc is not None:
		kwargs["doc"] = doc
	try:
		return bool(frappe_obj.has_permission(doctype, ptype, **kwargs))
	except TypeError:
		if doc is not None:
			try:
				return bool(frappe_obj.has_permission(doctype, ptype, doc, user))
			except TypeError:
				return bool(frappe_obj.has_permission(doctype, ptype, doc))
		try:
			return bool(frappe_obj.has_permission(doctype, ptype, user))
		except TypeError:
			return bool(frappe_obj.has_permission(doctype, ptype))


def _report_permission(user=None):
	frappe_obj = _require_frappe()
	permissions = getattr(frappe_obj, "permissions", None)
	has_permission = getattr(permissions, "has_permission", None) if permissions is not None else None
	if callable(has_permission):
		for kwargs in (
			{"ptype": "read", "doc": "Fast Gross Profit", "user": user},
			{"ptype": "read", "user": user},
		):
			try:
				return bool(has_permission("Report", **kwargs))
			except TypeError:
				continue
	return _has_permission("Report", "read", user=user, doc="Fast Gross Profit")


PROFIT_REPORT_NAME = "Fast Gross Profit"


def _report_role_permitted(user=None) -> bool:
	"""Mirror Report.is_permitted(): the user must hold one of the report's roles.

	Report document read access is not enough; desk only runs a report for users
	holding a role in its Has Role table (no rows means unrestricted).  Fail closed
	when the role lookup is unavailable.
	"""
	frappe_obj = _require_frappe()
	get_all = getattr(frappe_obj, "get_all", None)
	get_roles = getattr(frappe_obj, "get_roles", None)
	if not callable(get_all) or not callable(get_roles):
		return False
	allowed = {
		row.get("role") if hasattr(row, "get") else row
		for row in get_all(
			"Has Role",
			filters={"parent": PROFIT_REPORT_NAME, "parenttype": "Report"},
			fields=["role"],
		)
		or []
	}
	if not allowed:
		return True
	return bool(allowed.intersection(get_roles(user) or []))


def _iter_filter_values(value, *, multi_select=False):
	if isinstance(value, (list, tuple, set)):
		for item in value:
			yield item
	elif multi_select and isinstance(value, str):
		stripped = value.strip()
		if stripped.startswith("["):
			try:
				parsed = json.loads(stripped)
			except ValueError:
				parsed = None
			if isinstance(parsed, list):
				for item in parsed:
					yield item
				return
		if "," in value:
			for item in value.split(","):
				yield item.strip()
		else:
			yield value
	else:
		yield value


def _has_company_link_permission(company_name, user):
	if _has_permission("Company", "read", user=user, doc=company_name):
		return True
	if not _has_permission("Company", "read", user=user):
		return False
	frappe_obj = _require_frappe()
	permissions = getattr(frappe_obj, "permissions", None)
	get_role_permissions = getattr(permissions, "get_role_permissions", None) if permissions is not None else None
	if callable(get_role_permissions):
		try:
			role_perms = get_role_permissions("Company", user=user)
		except Exception:
			return False
		if isinstance(role_perms, dict):
			if_owner = role_perms.get("if_owner")
			if (isinstance(if_owner, dict) and ("read" in if_owner or any(if_owner.values()))) or (
				not isinstance(if_owner, dict) and if_owner
			):
				return False
	get_user_permissions = getattr(permissions, "get_user_permissions", None) if permissions is not None else None
	if not callable(get_user_permissions):
		defaults = getattr(frappe_obj, "defaults", None)
		get_user_permissions = getattr(defaults, "get_user_permissions", None) if defaults is not None else None
	if not callable(get_user_permissions):
		return False
	try:
		user_perms = get_user_permissions(user)
	except Exception:
		return False
	if not isinstance(user_perms, dict) or not user_perms:
		return False
	company_entries = [
		entry.get("doc")
		for entry in (user_perms.get("Company") or ())
		if isinstance(entry, dict)
		and entry.get("doc")
		and (entry.get("applicable_for") or "") in ("", "Company", "Sales Invoice")
	]
	if company_entries:
		return str(company_name) in company_entries
	return any(dt != "Company" and bool(entries) for dt, entries in user_perms.items())


def _validate_link_filters(filters, user):
	for fieldname, linked_doctype in LINK_FILTER_DOCTYPES.items():
		value = (filters or {}).get(fieldname)
		if value in (None, "", False):
			continue
		for linked_name in _iter_filter_values(value, multi_select=fieldname in MULTI_SELECT_LINK_FILTERS):
			if not linked_name:
				continue
			allowed = (
				_has_company_link_permission(linked_name, user)
				if linked_doctype == "Company"
				else _has_permission(linked_doctype, "read", user=user, doc=linked_name)
			)
			if not allowed:
				_permission_error(f"Not permitted to access {linked_doctype} {linked_name}")


def authorize_profit_request(filters: dict, user: str | None = None, *, require_export: bool = False) -> None:
	"""Fail-closed principal-bound authorization for all profit report/export paths."""
	filters = filters or {}
	frappe_obj = _require_frappe()
	bound_user = user or _session_user()
	for required in ("company", "from_date", "to_date"):
		if not filters.get(required):
			_validation_error(f"Missing required profit filter: {required}")

	if not _report_permission(user=bound_user):
		_permission_error("Not permitted to read Fast Gross Profit")
	if not _report_role_permitted(user=bound_user):
		_permission_error("Not permitted to run Fast Gross Profit")
	if not _has_permission("Sales Invoice", "report", user=bound_user):
		_permission_error("Not permitted to report Sales Invoice")
	if not _has_permission("Sales Invoice", "read", user=bound_user):
		_permission_error("Not permitted to read Sales Invoice")
	_validate_link_filters(filters, bound_user)

	if require_export:
		permissions = getattr(frappe_obj, "permissions", None)
		can_export = getattr(permissions, "can_export", None) if permissions is not None else None
		with _bound_user(bound_user):
			try:
				if callable(can_export):
					allowed = bool(can_export("Sales Invoice", raise_exception=False))
				else:
					allowed = _has_permission("Sales Invoice", "export", user=bound_user)
			except Exception:
				allowed = False
		if not allowed:
			_permission_error("Not permitted to export Sales Invoice")


def _empty_filter_value(value) -> bool:
	return value is None or value is False or value == "" or value == [] or value == {} or value == () or value == 0


def build_match_conditions(doctype: str, user: str | None = None):
	"""Call Frappe/ERPNext's match-condition builder, preserving user binding in tests."""
	frappe_obj = _require_frappe()
	permissions = getattr(frappe_obj, "permissions", None)
	builder = getattr(permissions, "build_match_conditions", None) if permissions is not None else None
	if not callable(builder):
		builder = getattr(frappe_obj, "build_match_conditions", None)
	if not callable(builder):
		reportview = getattr(getattr(frappe_obj, "desk", None), "reportview", None)
		builder = getattr(reportview, "build_match_conditions", None) if reportview is not None else None
	if not callable(builder):
		try:
			from frappe.desk.reportview import build_match_conditions as reportview_builder
		except ImportError:
			reportview_builder = None
		builder = reportview_builder
	if not callable(builder):
		raise RuntimeError("build_match_conditions is unavailable")
	try:
		return builder(doctype, user=user)
	except TypeError:
		return builder(doctype)


def company_only_match_conditions(match_conditions: str | None, company: str) -> bool:
	"""Strict proof that visibility is empty or exactly one company equality."""
	if not match_conditions:
		return True
	condition = str(match_conditions).strip().rstrip(";").strip()
	while condition.startswith("(") and condition.endswith(")"):
		condition = condition[1:-1].strip()
	pattern = r"^(?:`?(?:tab)?Sales\s+Invoice`?\s*\.\s*)?`?company`?\s*=\s*([\"'])(.*?)\1$"
	match = re.match(pattern, condition, flags=re.IGNORECASE)
	return bool(match and match.group(2) == str(company))


def sales_invoice_match_conditions(user: str | None = None) -> str:
	user = user or _session_user()
	if user == "Administrator":
		return ""
	return build_match_conditions("Sales Invoice", user=user) or ""


def restricted_sales_invoice_match_conditions(company: str) -> str:
	"""Return the session's Sales Invoice predicate beyond the report's company scope."""
	conditions = sales_invoice_match_conditions()
	return "" if company_only_match_conditions(conditions, company) else conditions


def evaluate_summary_eligibility(filters: dict, user: str | None = None) -> dict:
	"""Return the frozen eligibility dictionary without ever widening visibility."""
	filters = filters or {}
	result = {
		"eligible": True,
		"reason": "eligible",
		"match_conditions_safe": False,
		"has_blocking_repost": False,
		"dirty_days": [],
		"replay_invoices": 0,
	}
	for required in ("company", "from_date", "to_date"):
		if not filters.get(required):
			result.update({"eligible": False, "reason": f"missing_{required}"})
			return result

	extra_keys = sorted(
		key for key, value in filters.items() if key not in ALLOWED_SUMMARY_FILTER_KEYS and not _empty_filter_value(value)
	)
	if extra_keys:
		result.update({"eligible": False, "reason": "disallowed_filter_keys:" + ",".join(extra_keys)})
		return result

	if filters.get("group_by") not in {"Warehouse", "Monthly"}:
		result.update({"eligible": False, "reason": "unsupported_group_by"})
		return result

	with _bound_user(user or _session_user()) as bound_user:
		try:
			match_conditions = sales_invoice_match_conditions(bound_user)
		except Exception:
			result.update({"eligible": False, "reason": "match_conditions_unproven"})
			return result
	safe = company_only_match_conditions(match_conditions, filters.get("company"))
	result["match_conditions_safe"] = safe
	if not safe:
		result.update({"eligible": False, "reason": "match_conditions_not_company_only"})
	return result


def is_summary_eligible(filters: dict, user: str | None = None) -> bool:
	return bool(evaluate_summary_eligibility(filters, user).get("eligible"))
