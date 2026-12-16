"""Single owner of the request-wide profit work budget."""

from __future__ import annotations

import json
import re
from typing import Literal, TypedDict

try:  # pragma: no cover - offline tests install a stub before importing
	import frappe
except ImportError:  # pragma: no cover
	frappe = None


class BudgetInput(TypedDict):
	mode: Literal["summary", "detail"]
	detail_input_rows: int
	clean_work_rows: int
	dirty_work_rows: int
	combined_live_rows: int
	clean_replay_invoices: int
	largest_replay_family_rows: int
	estimated_output_rows: int
	dirty_days_count: int
	missing_days_count: int
	has_blocking_repost: bool


class BudgetDecision(TypedDict):
	allowed: bool
	outcome: Literal["ok", "pending", "budget_exceeded"]
	reason: str
	counts: dict[str, int]


DEFAULT_SYNC_ROW_BUDGET = 35_000
DEFAULT_MAX_OUTPUT_ROWS = 40_000
DEFAULT_MAX_REPLAY_INVOICES = 1_000
DEFAULT_MAX_REPLAY_FAMILY_ROWS = 5_000
DEFAULT_MAX_DIRTY_SUMMARY_DAYS = 7


def MAX_SAFE_ABS_SUM(precision: int):
	"""Normative additive magnitude cap: min(10**11, 10**(14 - precision))."""
	return min(10**11, 10 ** (14 - int(precision)))


def _cap(filters, name, default):
	try:
		return int((filters or {}).get(name) or default)
	except (TypeError, ValueError):
		return default


def _counts_as_ints(counts: BudgetInput) -> dict[str, int]:
	return {
		"detail_input_rows": int(counts.get("detail_input_rows", 0)),
		"clean_work_rows": int(counts.get("clean_work_rows", 0)),
		"dirty_work_rows": int(counts.get("dirty_work_rows", 0)),
		"combined_live_rows": int(counts.get("combined_live_rows", 0)),
		"clean_replay_invoices": int(counts.get("clean_replay_invoices", 0)),
		"largest_replay_family_rows": int(counts.get("largest_replay_family_rows", 0)),
		"estimated_output_rows": int(counts.get("estimated_output_rows", 0)),
		"dirty_days_count": int(counts.get("dirty_days_count", 0)),
		"missing_days_count": int(counts.get("missing_days_count", 0)),
		"has_blocking_repost": int(bool(counts.get("has_blocking_repost"))),
	}


def evaluate_work_budget(filters: dict, counts: BudgetInput) -> BudgetDecision:
	"""Apply the frozen disjoint summary/detail budget decision tree."""
	filters = filters or {}
	sync_row_budget = _cap(filters, "sync_row_budget", DEFAULT_SYNC_ROW_BUDGET)
	max_output_rows = _cap(filters, "max_output_rows", DEFAULT_MAX_OUTPUT_ROWS)
	max_replay_invoices = _cap(filters, "max_replay_invoices", DEFAULT_MAX_REPLAY_INVOICES)
	max_replay_family_rows = _cap(filters, "max_replay_family_rows", DEFAULT_MAX_REPLAY_FAMILY_ROWS)
	max_dirty_summary_days = _cap(filters, "max_dirty_summary_days", DEFAULT_MAX_DIRTY_SUMMARY_DAYS)
	counts_dict = _counts_as_ints(counts)

	outcome = "ok"
	reason = "within_budget"
	if counts.get("mode") == "detail":
		if int(counts.get("detail_input_rows", 0)) > sync_row_budget:
			outcome, reason = "budget_exceeded", "detail_input_rows_exceeds_sync_row_budget"
		elif int(counts.get("estimated_output_rows", 0)) > max_output_rows:
			outcome, reason = "budget_exceeded", "estimated_output_rows_exceeds_max_output_rows"
		elif int(counts.get("largest_replay_family_rows", 0)) > max_replay_family_rows:
			outcome, reason = "budget_exceeded", "largest_replay_family_rows_exceeds_cap"
	else:
		if int(counts.get("clean_work_rows", 0)) > sync_row_budget:
			outcome, reason = "budget_exceeded", "clean_work_rows_exceeds_sync_row_budget"
		elif int(counts.get("clean_replay_invoices", 0)) > max_replay_invoices:
			outcome, reason = "budget_exceeded", "clean_replay_invoices_exceeds_cap"
		elif int(counts.get("largest_replay_family_rows", 0)) > max_replay_family_rows:
			outcome, reason = "budget_exceeded", "largest_replay_family_rows_exceeds_cap"
		elif int(counts.get("estimated_output_rows", 0)) > max_output_rows:
			outcome, reason = "budget_exceeded", "estimated_output_rows_exceeds_max_output_rows"
		elif counts.get("has_blocking_repost"):
			outcome, reason = "pending", "blocking_repost_item_valuation"
		elif int(counts.get("dirty_days_count", 0)) + int(counts.get("missing_days_count", 0)) > max_dirty_summary_days:
			outcome, reason = "pending", "too_many_dirty_or_missing_summary_days"
		elif int(counts.get("combined_live_rows", 0)) > sync_row_budget:
			outcome, reason = "pending", "combined_live_rows_exceeds_sync_row_budget"

	return {
		"allowed": outcome == "ok",
		"outcome": outcome,
		"reason": reason,
		"counts": counts_dict,
	}


def _tree_lft_rgt(doctype: str, name: str):
	if frappe is None or not hasattr(frappe, "get_cached_value"):
		return None
	lft_rgt = frappe.get_cached_value(doctype, name, ["lft", "rgt"])
	if (
		lft_rgt
		and len(lft_rgt) == 2
		and lft_rgt[0] is not None
		and lft_rgt[1] is not None
		and int(lft_rgt[1]) > int(lft_rgt[0]) + 1
	):
		return int(lft_rgt[0]), int(lft_rgt[1])
	return None


def _parse_filter_value(value):
	if not isinstance(value, str):
		return value
	parse_json = getattr(frappe, "parse_json", None) if frappe is not None else None
	if callable(parse_json):
		return parse_json(value)
	if isinstance(value, str):
		try:
			return json.loads(value)
		except (TypeError, ValueError):
			return value
	return value


def _filter_values(value, *, split_commas=False) -> list:
	value = _parse_filter_value(value)
	if isinstance(value, (list, tuple, set)):
		values = list(value)
	elif isinstance(value, str) and split_commas:
		values = [part.strip() for part in value.split(",")]
	else:
		values = [value]
	return [item for item in values if item not in (None, "")]


def _dedupe_values(values) -> list:
	return list(dict.fromkeys(values))


def _add_in_predicate(where, params, column: str, values) -> None:
	values = _dedupe_values(values)
	if not values:
		return
	where.append(f"{column} IN ({', '.join(['%s'] * len(values))})")
	params.extend(values)


def _safe_doctype_table(doctype: str) -> str | None:
	if not doctype or "`" in doctype or "\x00" in doctype:
		return None
	return f"`tab{doctype}`"


def _add_tree_or_value_predicate(where, params, column: str, doctype: str, values) -> None:
	clauses = []
	for value in _dedupe_values(values):
		lft_rgt = _tree_lft_rgt(doctype, value)
		table = _safe_doctype_table(str(doctype))
		if lft_rgt and table:
			clauses.append(
				f"{column} IN ("
				f"SELECT `d`.`name` FROM {table} AS `d` WHERE `d`.`lft` >= %s AND `d`.`rgt` <= %s"
				")"
			)
			params.extend([lft_rgt[0], lft_rgt[1]])
		else:
			clauses.append(f"{column} = %s")
			params.append(value)
	if len(clauses) == 1:
		where.append(clauses[0])
	elif clauses:
		where.append("(" + " OR ".join(clauses) + ")")


def _accounting_dimensions():
	try:
		from erpnext.accounts.doctype.accounting_dimension.accounting_dimension import get_accounting_dimensions
	except ImportError:
		return []
	try:
		return get_accounting_dimensions(as_list=False) or []
	except Exception:
		return []


def _is_tree_doctype(doctype: str) -> bool:
	if frappe is None or not hasattr(frappe, "get_cached_value"):
		return False
	try:
		return bool(frappe.get_cached_value("DocType", doctype, "is_tree"))
	except Exception:
		return False


def _valid_column_name(fieldname: str) -> bool:
	return bool(re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", str(fieldname or "")))


def _build_common_filter_sql(filters: dict):
	"""Render the active ERPNext apply_common_filters predicates once for all preflight branches."""
	params = [filters.get("company"), filters.get("from_date"), filters.get("to_date")]
	where = [
		"`si`.`company` = %s",
		"`si`.`docstatus` = 1",
		"`si`.`is_return` IN (0, 1)",
		"`si`.`is_opening` != 'Yes'",
		"`si`.`posting_date` BETWEEN %s AND %s",
	]
	joins = []

	sales_invoice = filters.get("sales_invoice")
	if sales_invoice:
		# Stock Gross Profit honours a selected invoice; count only its family.
		where.append("(`si`.`name` = %s OR `si`.`return_against` = %s)")
		params.extend([sales_invoice, sales_invoice])

	warehouse = filters.get("warehouse")
	if warehouse:
		lft_rgt = _tree_lft_rgt("Warehouse", warehouse)
		if lft_rgt:
			where.append(
				"`sii`.`warehouse` IN ("
				"SELECT `w`.`name` FROM `tabWarehouse` AS `w` WHERE `w`.`lft` >= %s AND `w`.`rgt` <= %s"
				")"
			)
			params.extend([lft_rgt[0], lft_rgt[1]])
		else:
			where.append("`sii`.`warehouse` = %s")
			params.append(warehouse)

	customer = filters.get("customer")
	if customer:
		where.append("`si`.`customer` = %s")
		params.append(customer)
	item_code = filters.get("item_code")
	if item_code:
		where.append("`sii`.`item_code` = %s")
		params.append(item_code)
	brand = filters.get("brand")
	if brand:
		where.append("`sii`.`brand` = %s")
		params.append(brand)

	item_group = filters.get("item_group")
	if item_group:
		joins.append("INNER JOIN `tabItem` AS `item` ON `item`.`name` = `sii`.`item_code`")
		_add_tree_or_value_predicate(where, params, "`item`.`item_group`", "Item Group", [item_group])

	sales_person = filters.get("sales_person")
	if sales_person:
		# Match ERPNext apply_common_filters: exact-name EXISTS predicate independent of Sales Person grouping.
		where.append(
			"EXISTS (SELECT 1 FROM `tabSales Team` AS `st_f` "
			"WHERE `st_f`.`parent` = `si`.`name` "
			"AND `st_f`.`sales_person` = %s)"
		)
		params.append(sales_person)

	cost_center = filters.get("cost_center")
	if cost_center:
		_add_tree_or_value_predicate(
			where,
			params,
			"`sii`.`cost_center`",
			"Cost Center",
			_filter_values(cost_center, split_commas=True),
		)

	project = filters.get("project")
	if project:
		_add_in_predicate(where, params, "`sii`.`project`", _filter_values(project))

	for dimension in _accounting_dimensions():
		fieldname = getattr(dimension, "fieldname", None)
		if fieldname is None and hasattr(dimension, "get"):
			fieldname = dimension.get("fieldname")
		if not _valid_column_name(fieldname):
			continue
		value = filters.get(fieldname)
		if not value:
			continue
		document_type = getattr(dimension, "document_type", None)
		if document_type is None and hasattr(dimension, "get"):
			document_type = dimension.get("document_type")
		column = f"`sii`.`{fieldname}`"
		if document_type and _is_tree_doctype(document_type):
			_add_tree_or_value_predicate(where, params, column, document_type, _filter_values(value))
		else:
			_add_in_predicate(where, params, column, _filter_values(value))

	return {"where": where, "joins": joins, "params": params}


def build_detail_preflight_query(filters: dict, cap: int | None = None):
	"""Build the bounded LIMIT(cap+1) Detail input-row probe.

	The probe counts every submitted non-opening Sales Invoice Item in the complete
	requested date population. It intentionally does not exclude clean-day Set A rows,
	so Summary fallback and direct Detail share one non-bypassable input ceiling.
	Active Sales Person / Payment Term grouping expands through their child tables,
	and packed bundle components are counted as additional input rows.
	"""
	filters = filters or {}
	cap = int(cap or _cap(filters, "sync_row_budget", DEFAULT_SYNC_ROW_BUDGET)) + 1
	common = _build_common_filter_sql(filters)
	where_sql = " AND ".join(common["where"])
	filter_joins = common["joins"]
	common_params = common["params"]

	sales_team_join = "LEFT JOIN `tabSales Team` AS `st` ON `st`.`parent` = `si`.`name`"
	group_joins = []
	group_by = str(filters.get("group_by") or "").lower()
	if group_by == "sales person":
		group_joins.append(sales_team_join)
	if group_by == "payment term":
		group_joins.append(
			"LEFT JOIN `tabPayment Schedule` AS `ps` ON `ps`.`parent` = `si`.`name` AND `si`.`is_return` = 0"
		)

	sales_invoice = filters.get("sales_invoice")
	warehouse = filters.get("warehouse")
	customer = filters.get("customer")
	item_code = filters.get("item_code")
	si_index_hint = " FORCE INDEX (`khitmee_si_co_ds_ret_date`)" if not (sales_invoice or customer) else ""
	sii_index_hint = " FORCE INDEX (`khitmee_sii_parent_warehouse`)" if (warehouse and not item_code) else ""
	base_join_sql = "\n\t\t".join([*filter_joins, *group_joins])
	packed_join_sql = "\n\t\t".join(filter_joins)
	base_select = f"""
		SELECT `sii`.`name` AS `input_row`
		FROM `tabSales Invoice` AS `si`{si_index_hint}
		STRAIGHT_JOIN `tabSales Invoice Item` AS `sii`{sii_index_hint} ON `sii`.`parent` = `si`.`name`
		{base_join_sql}
		WHERE {where_sql}
	"""
	# ERPNext's invoice tree expands the entire packed group for each matching
	# invoice line. The packed item's source detail ID is used for valuation.
	packed_select = f"""
		SELECT `pi`.`name` AS `input_row`
		FROM `tabSales Invoice` AS `si`{si_index_hint}
		STRAIGHT_JOIN `tabSales Invoice Item` AS `sii`{sii_index_hint} ON `sii`.`parent` = `si`.`name`
		STRAIGHT_JOIN `tabPacked Item` AS `pi` ON `pi`.`parent` = `si`.`name`
			AND `pi`.`parenttype` = 'Sales Invoice'
			AND `pi`.`parent_item` = `sii`.`item_code`
			AND `pi`.`docstatus` = 1
		{packed_join_sql}
		WHERE {where_sql}
	"""
	return_select = f"""
		SELECT `rii`.`name` AS `input_row`
		FROM `tabSales Invoice` AS `ri`{si_index_hint}
		STRAIGHT_JOIN `tabSales Invoice Item` AS `rii` ON `rii`.`parent` = `ri`.`name`
		WHERE `ri`.`company` = %s
			AND `ri`.`docstatus` = 1
			AND `ri`.`is_return` = 1
			AND `ri`.`posting_date` BETWEEN %s AND %s
			AND `ri`.`return_against` IS NOT NULL
			AND EXISTS (
				SELECT 1
				FROM `tabSales Invoice` AS `si`
				STRAIGHT_JOIN `tabSales Invoice Item` AS `sii`{sii_index_hint} ON `sii`.`parent` = `si`.`name`
				{packed_join_sql}
				WHERE `si`.`name` = `ri`.`return_against` AND {where_sql}
			)
	"""
	sql = f"""
		SELECT COUNT(*) AS `input_rows`
		FROM (
			SELECT `input_row` FROM (
				{base_select}
				UNION ALL
				{packed_select}
				UNION ALL
				{return_select}
			) AS `khitmee_detail_input`
			LIMIT %s
		) AS `khitmee_bounded_detail_input`
	"""
	return sql, [
		*common_params,
		*common_params,
		filters.get("company"),
		filters.get("from_date"),
		filters.get("to_date"),
		*common_params,
		cap,
	]


def preflight_detail_input_rows(filters: dict, cap: int | None = None) -> int:
	"""Execute the bounded detail preflight and return at most cap + 1."""
	if frappe is None:
		raise RuntimeError("detail budget preflight requires Frappe")
	sql, params = build_detail_preflight_query(filters, cap)
	rows = frappe.db.sql(sql, params)
	if not rows:
		return 0
	row = rows[0]
	if hasattr(row, "get"):
		return int(row.get("input_rows") or 0)
	return int(row[0] or 0)
