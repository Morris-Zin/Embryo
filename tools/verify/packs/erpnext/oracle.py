"""Run stock Gross Profit or read a pinned offline recording (ADR 0011 §5)."""

from __future__ import annotations

from collections.abc import Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from fast_verify import OracleCacheError, StockOracleCache, compare_gross_profit_reports

from verify.kernel.model import KernelError, Tier
from verify.packs.erpnext.protocol import ErpWorld, ProfitFilters

ProfitRow = dict[str, Any] | list[Any] | tuple[Any, ...]


@dataclass(frozen=True)
class OracleResult:
	rows: list[ProfitRow]
	fresh: bool
	columns: list[Any] | None = None
	precision_settings: dict[str, Any] | None = None


@dataclass(frozen=True)
class OfflineOracleInputs:
	"""Identity of the recorded database snapshot, ERPNext source, and precision."""

	db_fingerprint: str
	erpnext_source_sha256: str
	precision_settings: dict[str, Any]


def _report_filters(filters: ProfitFilters) -> dict[str, Any]:
	values = {
		"company": filters.company,
		"from_date": filters.from_date,
		"to_date": filters.to_date,
		"group_by": filters.group_by,
	}
	for name, value in filters.extra:
		if name in values or name in {"user", "warehouse"}:
			raise KernelError(f"duplicate Gross Profit filter: {name!r}")
		values[name] = value
	if filters.warehouse is not None:
		values["warehouse"] = filters.warehouse
	return values


def _read_recording(
	inputs: OfflineOracleInputs, filters: ProfitFilters, cache: StockOracleCache,
) -> OracleResult:
	key = {
		"db_fingerprint": inputs.db_fingerprint,
		"erpnext_source_sha256": inputs.erpnext_source_sha256,
		"report": "Gross Profit",
		"filters": _report_filters(filters),
		"user": filters.user,
		"precision_settings": inputs.precision_settings,
	}
	try:
		entry = cache.get(key)
	except (OracleCacheError, OSError) as exc:
		raise KernelError(f"invalid Gross Profit oracle recording: {exc}") from exc
	if entry is None:
		raise KernelError("no Gross Profit oracle recording matches the offline inputs")
	return OracleResult(entry["rows"], False, entry["columns"], entry["key"]["precision_settings"])


def _run_site(site: str, filters: ProfitFilters) -> OracleResult:
	try:
		import frappe
		from erpnext.accounts.report.gross_profit.gross_profit import execute
		from frappe.utils import cint
	except ImportError as exc:
		raise KernelError("the Gross Profit oracle requires a Frappe bench with ERPNext") from exc

	report_filters = _report_filters(filters)
	active_site = getattr(frappe.local, "site", None)
	if active_site and active_site != site:
		raise KernelError(f"Gross Profit oracle requested site {site!r} with {active_site!r} already active")
	try:
		if not active_site:
			frappe.init(site=site, sites_path=str(Path.cwd()))
			frappe.connect()
		if getattr(frappe.local, "db", None) is None:
			raise KernelError("the Gross Profit oracle requires a connected site database")
		previous_user = frappe.session.user
		try:
			if previous_user != filters.user:
				frappe.set_user(filters.user)
			precision = {
				"currency_precision": cint(frappe.db.get_default("currency_precision")) or 3,
				"float_precision": cint(frappe.db.get_default("float_precision")) or 2,
				"rounding_method": frappe.db.get_default("rounding_method") or "Banker's Rounding (legacy)",
			}
			result = execute(frappe._dict(report_filters))
		finally:
			if previous_user != filters.user:
				frappe.set_user(previous_user)
	finally:
		if not active_site:
			frappe.destroy()

	if not isinstance(result, (list, tuple)) or len(result) != 2:
		raise KernelError("stock Gross Profit did not return columns and rows")
	columns, rows = result
	if not isinstance(columns, list) or not isinstance(rows, list):
		raise KernelError("stock Gross Profit columns and rows must be lists")
	return OracleResult(rows, True, columns, precision)


def profit_oracle(
	world_or_site: ErpWorld | str | OfflineOracleInputs,
	filters: ProfitFilters,
	*,
	tier: Tier,
	cache: StockOracleCache | None = None,
) -> OracleResult:
	"""Query a world or site fresh, or read a fully keyed edit-tier recording.

	Bench worlds can pass their site name from ``oracle_profit``. A site name
	uses an active connection to that site or opens one from the bench sites
	directory for the duration of the query.
	"""
	if cache is not None:
		if tier != Tier.EDIT or not isinstance(world_or_site, OfflineOracleInputs):
			raise KernelError("Gross Profit oracle cache requires offline inputs in the edit tier")
		if not isinstance(cache, StockOracleCache):
			raise KernelError("Gross Profit oracle recordings require StockOracleCache")
		return _read_recording(world_or_site, filters, cache)
	if isinstance(world_or_site, OfflineOracleInputs):
		raise KernelError("offline Gross Profit oracle inputs require a recording cache")
	if isinstance(world_or_site, str):
		return _run_site(world_or_site, filters)
	return OracleResult(list(world_or_site.oracle_profit(filters)), True)


def compare_profit(
	actual_rows: Sequence[ProfitRow],
	oracle_rows: Sequence[ProfitRow],
	*,
	actual_columns: list[Any] | None = None,
	oracle_columns: list[Any] | None = None,
	precision_settings: dict[str, Any] | None = None,
) -> list[str]:
	"""Compare rows in report order, with column metadata when supplied."""
	precisions = {}
	if precision_settings is not None:
		rounding = precision_settings.get("rounding_method", "Banker's Rounding (legacy)")
		if "banker" not in str(rounding).lower():
			raise KernelError(f"unsupported rounding method for Gross Profit comparison: {rounding!r}")
		try:
			precisions = {
				"currency_precision": int(precision_settings["currency_precision"]),
				"float_precision": int(precision_settings["float_precision"]),
			}
		except (KeyError, TypeError, ValueError) as exc:
			raise KernelError("Gross Profit comparison requires currency and float precision") from exc
	differences = compare_gross_profit_reports(
		actual_columns, list(actual_rows), oracle_columns, list(oracle_rows), **precisions,
	)
	return [str(difference) for difference in differences]
