#!/usr/bin/env python3
"""Fast paired differential verifier: khitmee-edge (Rust) vs unmodified ERPNext Oracle.

Importable on plain host Python (pure diffing/normalization helpers at module level;
Frappe is imported lazily only inside the isolated khitmee-perf sidecar container).

Default mode (`--mode rollback`) checks net row counts across PERSISTED_TABLES
and touched stock/series values across the transaction boundary:
  - Oracle: Python voucher API with edge dispatch disabled, native ERPNext submit and real binding rows in a rolled-back transaction
  - Rust edge: loopback `/internal/parity/{submit_sale,submit_transfer}` with
    `X-Khitmee-Parity-Rollback: 1` (executes khitmee-core, returns full table
    snapshot + HTTP envelope, then rolls back on its own MariaDB connection)
  - Read-only HTTP parity for `search_items` (incl. Myanmar Unicode, `%`, `_`),
    `Fast Gross Profit` (Warehouse, Monthly, Invoice detail),
    and `Stock Balance`.

Optional `--mode live-http --allow-writes` exercises real committed HTTP writes
on a disposable restored fixture. Cancellation, returns and CSV export require
separate evidence.
"""

from __future__ import annotations

import argparse
import csv
import io
import json
import math
import os
import re
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from collections import Counter
from contextlib import contextmanager
from datetime import date, datetime
from decimal import ROUND_HALF_UP, Decimal, InvalidOperation
from http.cookies import SimpleCookie
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]
TOOLS_DIR = Path(__file__).resolve().parent
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

PROJECT = os.environ.get("KHITMEE_PERF_PROJECT", "khitmee-perf")
FORBIDDEN_PROJECT = "khitmee-erpnext"
FORBIDDEN_HOSTS = ("khitmee.localhost",)
FORBIDDEN_PORTS = (18085,)
DEFAULT_SITE = "bench-loadtest.localhost"
DEFAULT_EDGE_URL = "http://khitmee-edge:8088"
DEFAULT_PARITY_TOKEN = "khitmee-local-parity"
DEFAULT_ORACLE_URL = "http://127.0.0.1:18087"
DEFAULT_PERF_URL = "http://127.0.0.1:18086"
ALL_SECTIONS = ("voucher", "search", "gp", "sb", "fs", "permissions")
DEFAULT_SECTIONS = ("voucher", "search", "gp")

PUBLIC_ITEM_FIELDS = frozenset(("item_code", "item_name", "stock_uom", "barcode", "rate", "actual_qty"))
SENSITIVE_ITEM_FIELDS = frozenset(
	("valuation_rate", "standard_rate", "last_purchase_rate", "opening_stock", "default_supplier", "supplier")
)
HASH_NAME_RE = re.compile(r"^[a-z0-9]{10}$")

# ---------------------------------------------------------------------------
# Column specifications for full column-level ledger diffing
# ---------------------------------------------------------------------------

SALES_INVOICE_COLS = (
	"company",
	"customer",
	"posting_date",
	"currency",
	"conversion_rate",
	"selling_price_list",
	"price_list_currency",
	"plc_conversion_rate",
	"is_pos",
	"update_stock",
	"set_warehouse",
	"cost_center",
	"tax_category",
	"po_no",
	"language",
	"title",
	"letter_head",
	"total_qty",
	"base_total",
	"total",
	"base_net_total",
	"net_total",
	"base_grand_total",
	"grand_total",
	"rounding_adjustment",
	"base_rounding_adjustment",
	"rounded_total",
	"base_rounded_total",
	"amount_eligible_for_commission",
	"in_words",
	"base_in_words",
	"disable_rounded_total",
	"paid_amount",
	"base_paid_amount",
	"outstanding_amount",
	"change_amount",
	"base_change_amount",
	"discount_amount",
	"total_taxes_and_charges",
	"status",
	"debit_to",
	"is_return",
	"docstatus",
)
SALES_INVOICE_EXACT_DECIMAL_COLS = frozenset(
	(
		"conversion_rate",
		"plc_conversion_rate",
		"total_qty",
		"base_total",
		"total",
		"base_net_total",
		"net_total",
		"base_grand_total",
		"grand_total",
		"rounding_adjustment",
		"base_rounding_adjustment",
		"rounded_total",
		"base_rounded_total",
		"amount_eligible_for_commission",
		"paid_amount",
		"base_paid_amount",
		"outstanding_amount",
		"change_amount",
		"base_change_amount",
		"discount_amount",
		"total_taxes_and_charges",
	)
)

SALES_INVOICE_ITEM_COLS = (
	"idx",
	"item_code",
	"item_name",
	"qty",
	"stock_qty",
	"uom",
	"stock_uom",
	"conversion_factor",
	"price_list_rate",
	"base_price_list_rate",
	"margin_type",
	"margin_rate_or_amount",
	"rate_with_margin",
	"discount_percentage",
	"discount_amount",
	"base_rate_with_margin",
	"rate",
	"amount",
	"net_rate",
	"net_amount",
	"base_rate",
	"base_amount",
	"base_net_rate",
	"base_net_amount",
	"incoming_rate",
	"company_total_stock",
	"image",
	"warehouse",
	"income_account",
	"expense_account",
	"cost_center",
)
SALES_INVOICE_ITEM_FLOAT_COLS = frozenset(("incoming_rate", "margin_rate_or_amount", "discount_percentage", "company_total_stock"))
SALES_INVOICE_ITEM_EXACT_DECIMAL_COLS = frozenset(
	(
		"qty",
		"stock_qty",
		"conversion_factor",
		"price_list_rate",
		"base_price_list_rate",
		"rate_with_margin",
		"discount_amount",
		"base_rate_with_margin",
		"rate",
		"amount",
		"net_rate",
		"net_amount",
		"base_rate",
		"base_amount",
		"base_net_rate",
		"base_net_amount",
	)
)

SALES_INVOICE_PAYMENT_COLS = ("mode_of_payment", "type", "account", "amount", "base_amount")
SALES_INVOICE_PAYMENT_EXACT_DECIMAL_COLS = frozenset(("amount", "base_amount"))

STOCK_ENTRY_COLS = (
	"stock_entry_type",
	"purpose",
	"company",
	"posting_date",
	"from_warehouse",
	"to_warehouse",
	"add_to_transit",
	"total_outgoing_value",
	"total_incoming_value",
	"value_difference",
	"total_amount",
	"docstatus",
)
STOCK_ENTRY_FLOAT_COLS = frozenset(
	("total_outgoing_value", "total_incoming_value", "value_difference", "total_amount")
)

STOCK_ENTRY_DETAIL_COLS = (
	"idx",
	"item_code",
	"s_warehouse",
	"t_warehouse",
	"qty",
	"transfer_qty",
	"uom",
	"stock_uom",
	"conversion_factor",
	"basic_rate",
	"valuation_rate",
	"basic_amount",
	"amount",
	"expense_account",
	"cost_center",
)
STOCK_ENTRY_DETAIL_FLOAT_COLS = frozenset(("basic_rate", "valuation_rate", "basic_amount", "amount"))
STOCK_ENTRY_DETAIL_EXACT_DECIMAL_COLS = frozenset(("qty", "transfer_qty", "conversion_factor"))

SLE_COLS = (
	"item_code",
	"warehouse",
	"posting_date",
	"voucher_type",
	"actual_qty",
	"qty_after_transaction",
	"incoming_rate",
	"outgoing_rate",
	"valuation_rate",
	"stock_value",
	"stock_value_difference",
	"stock_queue",
	"is_cancelled",
	"fiscal_year",
	"company",
)
SLE_FLOAT_COLS = frozenset(
	("incoming_rate", "outgoing_rate", "valuation_rate", "stock_value", "stock_value_difference")
)
SLE_EXACT_DECIMAL_COLS = frozenset(("actual_qty", "qty_after_transaction"))

GL_COLS = (
	"account",
	"party_type",
	"party",
	"debit",
	"credit",
	"debit_in_account_currency",
	"credit_in_account_currency",
	"account_currency",
	"against",
	"against_voucher_type",
	"cost_center",
	"fiscal_year",
	"is_opening",
	"is_advance",
	"is_cancelled",
)
GL_FLOAT_COLS = frozenset(("debit", "credit", "debit_in_account_currency", "credit_in_account_currency"))

PLE_COLS = (
	"posting_date",
	"account_type",
	"account",
	"party_type",
	"party",
	"voucher_type",
	"against_voucher_type",
	"amount",
	"account_currency",
	"amount_in_account_currency",
	"delinked",
	"company",
	"cost_center",
	"due_date",
)
PLE_EXACT_DECIMAL_COLS = frozenset(("amount", "amount_in_account_currency"))

BIN_DELTA_COLS = ("actual_qty", "projected_qty", "reserved_qty", "valuation_rate", "stock_value")
BIN_FLOAT_COLS = frozenset(("valuation_rate", "stock_value"))
BIN_EXACT_DECIMAL_COLS = frozenset(("actual_qty", "projected_qty", "reserved_qty"))


# ---------------------------------------------------------------------------
# Safety guards
# ---------------------------------------------------------------------------


def assert_safe_url(url: str, label: str = "target") -> str:
	cleaned = (url or "").strip().rstrip("/")
	if not cleaned:
		raise ValueError(f"{label} URL must not be empty")
	parsed = urllib.parse.urlparse(cleaned)
	if parsed.scheme not in ("http", "https"):
		raise ValueError(f"{label} URL must be http(s): {url!r}")
	host = (parsed.hostname or "").lower()
	if host in FORBIDDEN_HOSTS or host.endswith(".khitmee.localhost") or parsed.port in FORBIDDEN_PORTS:
		raise ValueError(f"Refusing to target protected live stack ({label}={url!r})")
	return cleaned


def assert_safe_site(site: str) -> str:
	lowered = (site or "").strip().lower()
	if not lowered or lowered in FORBIDDEN_HOSTS or lowered.endswith(".khitmee.localhost"):
		raise ValueError(f"Refusing to target protected live site: {site!r}")
	return site.strip()


@contextmanager
def _disable_edge_bridge():
	"""Force khitmee_ops.api.edge_bridge OFF so the Oracle arm always runs unmodified ERPNext."""
	saved: dict[str, str | None] = {}
	for key in ("KHITMEE_EDGE_URL", "KHITMEE_EDGE_STRICT", "KHITMEE_EDGE_VOUCHER_DISPATCH"):
		saved[key] = os.environ.pop(key, None)
	try:
		yield
	finally:
		for key, val in saved.items():
			if val is not None:
				os.environ[key] = val
			else:
				os.environ.pop(key, None)


def _extract_handler_and_reason(
	headers: dict[str, str] | None, body: Any = None
) -> tuple[str, str | None]:
	hdrs = headers or {}
	handled_by = None
	fallback_reason = None
	if isinstance(body, dict):
		handled_by = body.get("handled_by")
		fallback_reason = body.get("fallback_reason")
	if not handled_by:
		handled_by = hdrs.get("x-khitmee-edge-handler") or "unknown"
	if not fallback_reason:
		fallback_reason = hdrs.get("x-khitmee-edge-fallback-reason") or hdrs.get("x-khitmee-fallback-reason")
	return str(handled_by), (str(fallback_reason) if fallback_reason else None)


def validate_section_coverage(sections: set[str] | list[str] | tuple[str, ...], cases: list[dict[str, Any]]) -> list[str]:
	"""Return sorted list of requested sections that recorded zero cases (fail-closed guard)."""
	counts = Counter(case.get("section") for case in (cases or []))
	return sorted(section for section in set(sections) if counts.get(section, 0) == 0)


def execution_claim(case: dict[str, Any]) -> str:
	if not case.get("passed"):
		return "failed"
	if case.get("section") == "permissions":
		return "boundary_check"
	if case.get("handled_by") == "rust" and not case.get("fallback_reason"):
		return "native_match"
	if case.get("handled_by") == "fallback" and case.get("fallback_reason") == "unauthenticated_or_session_miss":
		# Data probes log in. Equal rows do not certify the intended authenticated route.
		return "session_unverified"
	if case.get("handled_by") == "fallback" and case.get("fallback_reason"):
		return "oracle_fallback"
	return "unattributed"


def handler_diffs(case: dict[str, Any], *, require_rust: bool) -> list[dict[str, Any]]:
	claim = execution_claim({**case, "passed": True})
	if claim in ("unattributed", "session_unverified") or (require_rust and claim == "oracle_fallback"):
		return [{"path": "handler", "kind": claim, "handled_by": case.get("handled_by"), "reason": case.get("fallback_reason")}]
	return []


FS_EXACT_MESSAGE_KEYS = (
	"columns",
	"result",
	"message",
	"chart",
	"report_summary",
	"skip_total_row",
	"status",
	"add_total_row",
)


def _diff_exact_json(rust_val: Any, oracle_val: Any, path: str, diffs: list[dict[str, Any]]) -> None:
	if type(rust_val) is not type(oracle_val):
		diffs.append(
			{
				"path": path,
				"kind": "type",
				"rust_type": type(rust_val).__name__,
				"oracle_type": type(oracle_val).__name__,
				"rust": rust_val,
				"oracle": oracle_val,
			}
		)
		return
	if isinstance(rust_val, dict):
		rust_keys = list(rust_val.keys())
		oracle_keys = list(oracle_val.keys())
		if set(rust_keys) != set(oracle_keys):
			diffs.append(
				{
					"path": path,
					"kind": "keys",
					"rust_only": sorted(set(rust_keys) - set(oracle_keys)),
					"oracle_only": sorted(set(oracle_keys) - set(rust_keys)),
				}
			)
		elif rust_keys != oracle_keys:
			diffs.append({"path": path, "kind": "key_order", "rust": rust_keys, "oracle": oracle_keys})
		for key in oracle_keys:
			if key in rust_val:
				_diff_exact_json(rust_val[key], oracle_val[key], f"{path}.{key}" if path else key, diffs)
		return
	if isinstance(rust_val, list):
		if len(rust_val) != len(oracle_val):
			diffs.append({"path": path, "kind": "length", "rust": len(rust_val), "oracle": len(oracle_val)})
			return
		for idx, (r_item, o_item) in enumerate(zip(rust_val, oracle_val)):
			_diff_exact_json(r_item, o_item, f"{path}[{idx}]", diffs)
		return
	if rust_val != oracle_val:
		diffs.append({"path": path, "kind": "exact", "rust": rust_val, "oracle": oracle_val})


def diff_financial_statement_response(rust_msg: dict[str, Any], oracle_msg: dict[str, Any]) -> list[dict[str, Any]]:
	diffs: list[dict[str, Any]] = []
	for key in FS_EXACT_MESSAGE_KEYS:
		if (key in rust_msg) != (key in oracle_msg):
			diffs.append(
				{
					"path": f"message.{key}",
					"kind": "key_presence",
					"rust_present": key in rust_msg,
					"oracle_present": key in oracle_msg,
				}
			)
			continue
		if key in oracle_msg:
			_diff_exact_json(rust_msg[key], oracle_msg[key], f"message.{key}", diffs)
	return diffs


# ---------------------------------------------------------------------------
# Pure normalization & column-level diff engine (offline testable)
# ---------------------------------------------------------------------------


def to_decimal(value: Any) -> Decimal | None:
	if value is None or isinstance(value, bool):
		return None
	if isinstance(value, Decimal):
		return value
	try:
		text = str(value).strip()
		if not text:
			return None
		dec = Decimal(text)
		return dec if dec.is_finite() else None
	except (InvalidOperation, ValueError, TypeError):
		return None


def norm_scalar(value: Any) -> Any:
	if isinstance(value, datetime):
		return value.isoformat(sep=" ")
	if isinstance(value, date):
		return value.isoformat()
	if isinstance(value, Decimal):
		return str(value.normalize()) if value != 0 else "0"
	if value is None:
		return None
	if isinstance(value, bool):
		return int(value)
	return value


def diff_stock_queue(
	rust_queue: Any,
	oracle_queue: Any,
	path: str,
	*,
	float_tol: float = 1e-7,
) -> list[dict[str, Any]]:
	"""Compare ERPNext SLE `stock_queue` JSON (`[[qty, rate], ...]`) structurally."""
	diffs: list[dict[str, Any]] = []

	def parse_q(raw: Any) -> tuple[bool, Any]:
		if raw is None or raw == "":
			return True, []
		if isinstance(raw, list):
			return True, raw
		if isinstance(raw, str):
			try:
				parsed = json.loads(raw)
				return (isinstance(parsed, list), parsed)
			except ValueError:
				return False, raw
		return False, raw

	ok_r, parsed_r = parse_q(rust_queue)
	ok_o, parsed_o = parse_q(oracle_queue)
	if not ok_r or not ok_o:
		if rust_queue != oracle_queue:
			diffs.append({"path": path, "kind": "stock_queue_parse", "rust": rust_queue, "oracle": oracle_queue})
		return diffs

	if len(parsed_r) != len(parsed_o):
		diffs.append(
			{
				"path": path,
				"kind": "stock_queue_length",
				"rust": len(parsed_r),
				"oracle": len(parsed_o),
			}
		)
		return diffs

	for idx, (layer_r, layer_o) in enumerate(zip(parsed_r, parsed_o, strict=True)):
		if not (isinstance(layer_r, list) and isinstance(layer_o, list) and len(layer_r) == len(layer_o) == 2):
			if layer_r != layer_o:
				diffs.append({"path": f"{path}[{idx}]", "kind": "stock_queue_shape", "rust": layer_r, "oracle": layer_o})
			continue
		for part_idx, label in ((0, "qty"), (1, "rate")):
			dec_r = to_decimal(layer_r[part_idx])
			dec_o = to_decimal(layer_o[part_idx])
			if dec_r is None or dec_o is None:
				if layer_r[part_idx] != layer_o[part_idx]:
					diffs.append(
						{
							"path": f"{path}[{idx}].{label}",
							"kind": "stock_queue_value",
							"rust": layer_r[part_idx],
							"oracle": layer_o[part_idx],
						}
					)
				continue
			delta = abs(float(dec_r - dec_o))
			if delta > float_tol + 1e-12:
				diffs.append(
					{
						"path": f"{path}[{idx}].{label}",
						"kind": "stock_queue_numeric",
						"rust": str(dec_r),
						"oracle": str(dec_o),
						"diff": delta,
					}
				)
	return diffs


def diff_field(
	rust_val: Any,
	oracle_val: Any,
	path: str,
	*,
	exact_decimal: bool = False,
	float_tol: float | None = None,
) -> list[dict[str, Any]]:
	if path.endswith(".stock_queue"):
		return diff_stock_queue(rust_val, oracle_val, path, float_tol=float_tol or 1e-7)

	if exact_decimal:
		dec_r = to_decimal(rust_val)
		dec_o = to_decimal(oracle_val)
		if dec_r is not None and dec_o is not None:
			if dec_r != dec_o:
				return [
					{
						"path": path,
						"kind": "decimal_exact",
						"rust": str(dec_r),
						"oracle": str(dec_o),
						"diff": str(dec_r - dec_o),
					}
				]
			return []

	if float_tol is not None:
		dec_r = to_decimal(rust_val)
		dec_o = to_decimal(oracle_val)
		if dec_r is not None and dec_o is not None:
			delta = abs(float(dec_r - dec_o))
			if delta > float_tol + 1e-12:
				return [
					{
						"path": path,
						"kind": "float_tol",
						"rust": str(dec_r),
						"oracle": str(dec_o),
						"diff": delta,
						"tol": float_tol,
					}
				]
			return []

	# Treat empty string and None distinctly unless both falsy? In ERPNext MariaDB,
	# optional varchar fields may be NULL or "" — compare exact string/null!
	nr = norm_scalar(rust_val)
	no = norm_scalar(oracle_val)
	if nr != no:
		return [{"path": path, "kind": "exact", "rust": nr, "oracle": no}]
	return []


def diff_record(
	rust_row: dict[str, Any],
	oracle_row: dict[str, Any],
	cols: tuple[str, ...],
	prefix: str,
	*,
	exact_decimal_cols: frozenset[str] = frozenset(),
	float_cols: frozenset[str] = frozenset(),
	float_tol: float = 1e-7,
) -> list[dict[str, Any]]:
	diffs: list[dict[str, Any]] = []
	for col in cols:
		if col not in rust_row or col not in oracle_row:
			diffs.append({"path": f"{prefix}.{col}", "kind": "missing_column", "rust_present": col in rust_row, "oracle_present": col in oracle_row})
			continue
		diffs.extend(
			diff_field(
				rust_row.get(col),
				oracle_row.get(col),
				f"{prefix}.{col}",
				exact_decimal=col in exact_decimal_cols,
				float_tol=float_tol if col in float_cols else None,
			)
		)
	return diffs


def diff_table_rows(
	table_label: str,
	rust_rows: list[dict[str, Any]],
	oracle_rows: list[dict[str, Any]],
	cols: tuple[str, ...],
	*,
	sort_key=None,
	exact_decimal_cols: frozenset[str] = frozenset(),
	float_cols: frozenset[str] = frozenset(),
	float_tol: float = 1e-7,
) -> list[dict[str, Any]]:
	diffs: list[dict[str, Any]] = []
	r_list = list(rust_rows or [])
	o_list = list(oracle_rows or [])
	if sort_key is not None:
		r_list.sort(key=sort_key)
		o_list.sort(key=sort_key)
	if len(r_list) != len(o_list):
		diffs.append(
			{
				"path": table_label,
				"kind": "row_count",
				"rust": len(r_list),
				"oracle": len(o_list),
			}
		)
		return diffs
	for idx, (r_row, o_row) in enumerate(zip(r_list, o_list, strict=True)):
		diffs.extend(
			diff_record(
				r_row,
				o_row,
				cols,
				f"{table_label}[{idx}]",
				exact_decimal_cols=exact_decimal_cols,
				float_cols=float_cols,
				float_tol=float_tol,
			)
		)
	return diffs


def _gl_sort_key(row: dict[str, Any]) -> tuple:
	return (
		str(row.get("account") or ""),
		str(row.get("party_type") or ""),
		str(row.get("party") or ""),
		str(row.get("cost_center") or ""),
		str(row.get("against") or ""),
		round(float(to_decimal(row.get("debit")) or 0), 6),
		round(float(to_decimal(row.get("credit")) or 0), 6),
	)


def _ple_sort_key(row: dict[str, Any]) -> tuple:
	return (
		str(row.get("account_type") or ""),
		str(row.get("account") or ""),
		str(row.get("party_type") or ""),
		str(row.get("party") or ""),
		round(float(to_decimal(row.get("amount")) or 0), 6),
	)


def _sle_sort_key(row: dict[str, Any]) -> tuple:
	return (
		str(row.get("item_code") or ""),
		str(row.get("warehouse") or ""),
		round(float(to_decimal(row.get("actual_qty")) or 0), 6),
		round(float(to_decimal(row.get("qty_after_transaction")) or 0), 6),
	)


def _check_gl_double_entry(gl_rows: list[dict[str, Any]], label: str) -> list[dict[str, Any]]:
	debit_sum = sum((to_decimal(r.get("debit")) or Decimal(0)) for r in gl_rows)
	credit_sum = sum((to_decimal(r.get("credit")) or Decimal(0)) for r in gl_rows)
	if debit_sum != credit_sum:
		return [
			{
				"path": f"{label}.gl_balance",
				"kind": "double_entry_violation",
				"debit_sum": str(debit_sum),
				"credit_sum": str(credit_sum),
				"diff": str(debit_sum - credit_sum),
			}
		]
	return []


def diff_http_voucher_response(
	rust_resp: dict[str, Any],
	oracle_resp: dict[str, Any],
	*,
	float_tol: float = 1e-7,
) -> list[dict[str, Any]]:
	"""Compare HTTP status code + response JSON envelope, normalizing volatile voucher_no."""
	diffs: list[dict[str, Any]] = []
	if rust_resp.get("status_code") != oracle_resp.get("status_code"):
		diffs.append(
			{
				"path": "http.status_code",
				"kind": "exact",
				"rust": rust_resp.get("status_code"),
				"oracle": oracle_resp.get("status_code"),
			}
		)

	r_body = rust_resp.get("body")
	o_body = oracle_resp.get("body")
	for side, body in (("rust", r_body), ("oracle", o_body)):
		if not isinstance(body, dict) or not isinstance(body.get("message"), dict):
			diffs.append({"path": "http.message", "kind": "missing_success_envelope", "side": side})
	if not all(isinstance(body, dict) and isinstance(body.get("message"), dict) for body in (r_body, o_body)):
		return diffs
	r_msg, o_msg = r_body["message"], o_body["message"]

	# Names may differ between arms, but each receipt must point to its own voucher.
	for side, msg in (("rust", r_msg), ("oracle", o_msg)):
		name = msg.get("voucher_no")
		receipt = msg.get("receipt_payload")
		if not isinstance(name, str) or not name.strip():
			diffs.append({"path": "http.message.voucher_no", "kind": "missing_identity", "side": side})
		if not isinstance(receipt, dict) or receipt.get("voucher_no") != name:
			diffs.append({"path": "http.message.receipt_payload.voucher_no", "kind": "broken_reference", "side": side})

	def walk(left: Any, right: Any, path: str) -> None:
		if path in ("http.message.voucher_no", "http.message.receipt_payload.voucher_no"):
			return
		if isinstance(left, dict) and isinstance(right, dict):
			for key in sorted(set(left) | set(right)):
				if key not in left or key not in right:
					diffs.append({"path": f"{path}.{key}", "kind": "missing_key", "rust_present": key in left, "oracle_present": key in right})
				else:
					walk(left[key], right[key], f"{path}.{key}")
		elif isinstance(left, list) and isinstance(right, list):
			if len(left) != len(right):
				diffs.append({"path": path, "kind": "length", "rust": len(left), "oracle": len(right)})
				return
			for idx, (lv, rv) in enumerate(zip(left, right, strict=True)):
				walk(lv, rv, f"{path}[{idx}]")
		else:
			is_num = isinstance(left, (int, float, Decimal)) and not isinstance(left, bool)
			is_num_r = isinstance(right, (int, float, Decimal)) and not isinstance(right, bool)
			if is_num and is_num_r:
				diffs.extend(diff_field(left, right, path, float_tol=float_tol))
			elif type(left) is not type(right) or left != right:
				diffs.append({"path": path, "kind": "exact", "rust": left, "oracle": right})

	walk(r_body, o_body, "http")
	return diffs


def _transfer_against_shape(tables: dict[str, Any]) -> dict[str, Any] | None:
	stock_entry = tables.get("stock_entry")
	details = tables.get("stock_entry_details")
	context = tables.get("transfer_context")
	gl_rows = tables.get("gl_entries")
	if not all(isinstance(value, dict) for value in (stock_entry, context)):
		return None
	if not isinstance(details, list) or not details or not isinstance(gl_rows, list):
		return None
	if context.get("item_wise_inventory_account"):
		return None
	if (
		str(stock_entry.get("stock_entry_type") or "") != "Material Transfer"
		or str(stock_entry.get("purpose") or "") != "Material Transfer"
		or int(stock_entry.get("docstatus") or 0) != 1
		or int(stock_entry.get("add_to_transit") or 0) != 0
	):
		return None

	source_warehouse = str(context.get("source_warehouse") or "")
	target_warehouse = str(context.get("target_warehouse") or "")
	if (
		not source_warehouse
		or not target_warehouse
		or source_warehouse == target_warehouse
		or str(stock_entry.get("from_warehouse") or "") != source_warehouse
		or str(stock_entry.get("to_warehouse") or "") != target_warehouse
	):
		return None
	adjustment_account = str(context.get("stock_adjustment_account") or "")
	if not adjustment_account:
		return None
	for row in details:
		if not isinstance(row, dict):
			return None
		if (
			str(row.get("s_warehouse") or "") != source_warehouse
			or str(row.get("t_warehouse") or "") != target_warehouse
			or str(row.get("expense_account") or "") != adjustment_account
		):
			return None

	source_account = str(context.get("source_stock_account") or "")
	target_account = str(context.get("target_stock_account") or "")
	if (
		not source_account
		or not target_account
		or source_account == target_account
		or adjustment_account in (source_account, target_account)
	):
		return None
	if len(gl_rows) != 3 or any(not isinstance(row, dict) for row in gl_rows):
		return None
	adjustment_rows = [row for row in gl_rows if str(row.get("account") or "") == adjustment_account]
	if len(adjustment_rows) != 1:
		return None
	adjustment_row = adjustment_rows[0]
	adj_debit = to_decimal(adjustment_row.get("debit")) or Decimal(0)
	adj_credit = to_decimal(adjustment_row.get("credit")) or Decimal(0)
	if not ((adj_debit != 0) != (adj_credit != 0)):
		return None

	source_rows = [row for row in gl_rows if str(row.get("account") or "") == source_account]
	target_rows = [row for row in gl_rows if str(row.get("account") or "") == target_account]
	if len(source_rows) != 1 or len(target_rows) != 1:
		return None
	source_debit = to_decimal(source_rows[0].get("debit")) or Decimal(0)
	source_credit = to_decimal(source_rows[0].get("credit")) or Decimal(0)
	target_debit = to_decimal(target_rows[0].get("debit")) or Decimal(0)
	target_credit = to_decimal(target_rows[0].get("credit")) or Decimal(0)
	if not (source_debit == 0 and source_credit > 0 and target_debit > 0 and target_credit == 0):
		return None
	return {
		"source_account": source_account,
		"target_account": target_account,
		"adjustment_account": adjustment_account,
		"adjustment_index": gl_rows.index(adjustment_row),
	}


def _normalize_transfer_against_equivalence(
	rust_tables: dict[str, Any], oracle_tables: dict[str, Any]
) -> tuple[list[dict[str, Any]] | None, list[dict[str, Any]] | None, dict[str, Any] | None]:
	rust_shape = _transfer_against_shape(rust_tables)
	oracle_shape = _transfer_against_shape(oracle_tables)
	if rust_shape is None or oracle_shape is None:
		return None, None, None
	rust_rows = rust_tables.get("gl_entries") or []
	oracle_rows = oracle_tables.get("gl_entries") or []
	rust_index = int(rust_shape["adjustment_index"])
	oracle_index = int(oracle_shape["adjustment_index"])
	rust_against = str(rust_rows[rust_index].get("against") or "")
	oracle_against = str(oracle_rows[oracle_index].get("against") or "")
	if rust_against not in {rust_shape["source_account"], rust_shape["target_account"]}:
		return None, None, None
	if oracle_against not in {oracle_shape["source_account"], oracle_shape["target_account"]}:
		return None, None, None

	rust_normalized = [dict(row) for row in rust_rows]
	oracle_normalized = [dict(row) for row in oracle_rows]
	rust_normalized[rust_index]["against"] = "<transfer-adjustment-against-equivalence>"
	oracle_normalized[oracle_index]["against"] = "<transfer-adjustment-against-equivalence>"
	return rust_normalized, oracle_normalized, {
		"kind": "against_equivalence",
		"field": "tabGL Entry.against",
		"rust_against": rust_against,
		"oracle_against": oracle_against,
		"accepted_accounts": {
			"rust": [rust_shape["source_account"], rust_shape["target_account"]],
			"oracle": [oracle_shape["source_account"], oracle_shape["target_account"]],
		},
		"stock_adjustment_account": {
			"rust": rust_shape["adjustment_account"],
			"oracle": oracle_shape["adjustment_account"],
		},
	}


def diff_voucher_snapshots(
	rust_snap: dict[str, Any],
	oracle_snap: dict[str, Any],
	*,
	voucher_kind: str,
	float_tol: float = 1e-7,
	against_equivalence_events: list[dict[str, Any]] | None = None,
) -> list[dict[str, Any]]:
	"""Diff EVERY column across all voucher, SLE, Bin, GL, PLE, Series, Idempotency, Profit & HTTP outputs."""
	diffs: list[dict[str, Any]] = []
	r_tables = rust_snap.get("tables") if isinstance(rust_snap.get("tables"), dict) else {}
	o_tables = oracle_snap.get("tables") if isinstance(oracle_snap.get("tables"), dict) else {}
	document_tables = {
		"sale": ("sales_invoice", "sales_invoice_items", "sales_invoice_payments", "profit_day_state"),
		"transfer": ("stock_entry", "stock_entry_details", "profit_dirty_range_added"),
	}
	required_tables = ("stock_ledger_entries", "bin_deltas", "gl_entries", "payment_ledger_entries", "series_deltas", "idempotency_log")
	for side, tables in (("rust", r_tables), ("oracle", o_tables)):
		for key in (*required_tables, *document_tables.get(voucher_kind, ())):
			if key not in tables:
				diffs.append({"path": f"tables.{key}", "kind": "missing_table_evidence", "side": side})

	if not r_tables:
		diffs.append({"path": "tables", "kind": "empty_rust_tables", "rust": {}, "oracle": sorted(o_tables)})
	if not o_tables:
		diffs.append({"path": "tables", "kind": "empty_oracle_tables", "rust": sorted(r_tables), "oracle": {}})

	if voucher_kind == "sale":
		r_si = r_tables.get("sales_invoice") or {}
		o_si = o_tables.get("sales_invoice") or {}
		if not r_si or not o_si:
			diffs.append(
				{
					"path": "tabSales Invoice",
					"kind": "missing_parent_row",
					"rust_present": bool(r_si),
					"oracle_present": bool(o_si),
				}
			)
		else:
			diffs.extend(
				diff_record(
					r_si,
					o_si,
					SALES_INVOICE_COLS,
					"tabSales Invoice",
					exact_decimal_cols=SALES_INVOICE_EXACT_DECIMAL_COLS,
				)
			)
		diffs.extend(
			diff_table_rows(
				"tabSales Invoice Item",
				r_tables.get("sales_invoice_items") or [],
				o_tables.get("sales_invoice_items") or [],
				SALES_INVOICE_ITEM_COLS,
				sort_key=lambda r: int(r.get("idx") or 0),
				exact_decimal_cols=SALES_INVOICE_ITEM_EXACT_DECIMAL_COLS,
				float_cols=SALES_INVOICE_ITEM_FLOAT_COLS,
				float_tol=float_tol,
			)
		)
		diffs.extend(
			diff_table_rows(
				"tabSales Invoice Payment",
				r_tables.get("sales_invoice_payments") or [],
				o_tables.get("sales_invoice_payments") or [],
				SALES_INVOICE_PAYMENT_COLS,
				sort_key=lambda r: str(r.get("mode_of_payment") or ""),
				exact_decimal_cols=SALES_INVOICE_PAYMENT_EXACT_DECIMAL_COLS,
			)
		)
		# Verify profit day state invalidation (dirty status + bumped dirty_generation)
		r_pds = r_tables.get("profit_day_state") or {}
		o_pds = o_tables.get("profit_day_state") or {}
		if r_pds or o_pds:
			diffs.extend(
				diff_record(
					r_pds,
					o_pds,
					("company", "posting_date", "status", "dirty_generation_delta"),
					"profit_day_state",
				)
			)
	elif voucher_kind == "transfer":
		r_ste = r_tables.get("stock_entry") or {}
		o_ste = o_tables.get("stock_entry") or {}
		if not r_ste or not o_ste:
			diffs.append(
				{
					"path": "tabStock Entry",
					"kind": "missing_parent_row",
					"rust_present": bool(r_ste),
					"oracle_present": bool(o_ste),
				}
			)
		else:
			diffs.extend(
				diff_record(
					r_ste,
					o_ste,
					STOCK_ENTRY_COLS,
					"tabStock Entry",
					float_cols=STOCK_ENTRY_FLOAT_COLS,
					float_tol=float_tol,
				)
			)
		diffs.extend(
			diff_table_rows(
				"tabStock Entry Detail",
				r_tables.get("stock_entry_details") or [],
				o_tables.get("stock_entry_details") or [],
				STOCK_ENTRY_DETAIL_COLS,
				sort_key=lambda r: int(r.get("idx") or 0),
				exact_decimal_cols=STOCK_ENTRY_DETAIL_EXACT_DECIMAL_COLS,
				float_cols=STOCK_ENTRY_DETAIL_FLOAT_COLS,
				float_tol=float_tol,
			)
		)
		r_dr = r_tables.get("profit_dirty_range_added")
		o_dr = o_tables.get("profit_dirty_range_added")
		if r_dr is not None or o_dr is not None:
			diffs.extend(diff_field(r_dr, o_dr, "profit_dirty_range_added"))
	else:
		raise ValueError(f"Unsupported voucher_kind: {voucher_kind!r}")

	# Stock Ledger Entries (every column incl. stock_queue JSON)
	diffs.extend(
		diff_table_rows(
			"tabStock Ledger Entry",
			r_tables.get("stock_ledger_entries") or [],
			o_tables.get("stock_ledger_entries") or [],
			SLE_COLS,
			sort_key=_sle_sort_key,
			exact_decimal_cols=SLE_EXACT_DECIMAL_COLS,
			float_cols=SLE_FLOAT_COLS,
			float_tol=float_tol,
		)
	)

	# Bin deltas
	r_bins = r_tables.get("bin_deltas") or {}
	o_bins = o_tables.get("bin_deltas") or {}
	for pair_key in sorted(set(r_bins) | set(o_bins)):
		if pair_key not in r_bins or pair_key not in o_bins:
			diffs.append(
				{
					"path": f"tabBin[{pair_key}]",
					"kind": "missing_bin_pair",
					"rust": r_bins.get(pair_key),
					"oracle": o_bins.get(pair_key),
				}
			)
			continue
		diffs.extend(
			diff_record(
				r_bins[pair_key],
				o_bins[pair_key],
				BIN_DELTA_COLS,
				f"tabBin[{pair_key}]",
				exact_decimal_cols=BIN_EXACT_DECIMAL_COLS,
				float_cols=BIN_FLOAT_COLS,
				float_tol=float_tol,
			)
		)

	# GL Entries + ironclad double-entry check
	r_gl = r_tables.get("gl_entries") or []
	o_gl = o_tables.get("gl_entries") or []
	diffs.extend(_check_gl_double_entry(r_gl, "rust"))
	diffs.extend(_check_gl_double_entry(o_gl, "oracle"))
	r_gl_compare = r_gl
	o_gl_compare = o_gl
	if voucher_kind == "transfer":
		r_normalized, o_normalized, equivalence_event = _normalize_transfer_against_equivalence(r_tables, o_tables)
		if r_normalized is not None and o_normalized is not None:
			r_gl_compare = r_normalized
			o_gl_compare = o_normalized
			if equivalence_event is not None and against_equivalence_events is not None:
				against_equivalence_events.append(equivalence_event)
	diffs.extend(
		diff_table_rows(
			"tabGL Entry",
			r_gl_compare,
			o_gl_compare,
			GL_COLS,
			sort_key=_gl_sort_key,
			float_cols=GL_FLOAT_COLS,
			float_tol=float_tol,
		)
	)

	# Payment Ledger Entries
	diffs.extend(
		diff_table_rows(
			"tabPayment Ledger Entry",
			r_tables.get("payment_ledger_entries") or [],
			o_tables.get("payment_ledger_entries") or [],
			PLE_COLS,
			sort_key=_ple_sort_key,
			exact_decimal_cols=PLE_EXACT_DECIMAL_COLS,
		)
	)

	# Series deltas (exact consecutive count per prefix, zero gaps)
	r_series = r_tables.get("series_deltas") or {}
	o_series = o_tables.get("series_deltas") or {}
	if r_series or o_series:
		for prefix in sorted(set(r_series) | set(o_series)):
			diffs.extend(diff_field(r_series.get(prefix, 0), o_series.get(prefix, 0), f"tabSeries[{prefix}]"))

	# A successful voucher must bind its idempotency key, even if both arms omit it.
	r_idem = r_tables.get("idempotency_log")
	o_idem = o_tables.get("idempotency_log")
	if not isinstance(r_idem, dict) or not isinstance(o_idem, dict):
		diffs.append({
			"path": "tabKhitmee Idempotency Log", "kind": "missing_idempotency_log",
			"rust_present": isinstance(r_idem, dict), "oracle_present": isinstance(o_idem, dict),
		})
	else:
		diffs.extend(diff_record(
			r_idem, o_idem, ("idempotency_key", "reference_doctype", "request_fingerprint"),
			"tabKhitmee Idempotency Log",
		))

	# HTTP response JSON envelope + status code
	for side, snap, idem in (("rust", rust_snap, r_idem), ("oracle", oracle_snap, o_idem)):
		http = snap.get("http")
		if not isinstance(http, dict) or http.get("status_code") != 200 or not isinstance(http.get("body"), dict):
			diffs.append({"path": "http", "kind": "missing_success_evidence", "side": side})
			continue
		msg = http["body"].get("message", http["body"])
		if isinstance(idem, dict) and (not isinstance(msg, dict) or not idem.get("reference_name") or idem["reference_name"] != msg.get("voucher_no")):
			diffs.append({"path": "tabKhitmee Idempotency Log.reference_name", "kind": "broken_reference", "side": side})
	if all(isinstance(snap.get("http"), dict) for snap in (rust_snap, oracle_snap)):
		diffs.extend(diff_http_voucher_response(rust_snap["http"], oracle_snap["http"], float_tol=float_tol))

	return diffs


def diff_search_responses(
	rust_payload: dict[str, Any],
	oracle_payload: dict[str, Any],
	*,
	float_tol: float = 1e-7,
) -> list[dict[str, Any]]:
	"""Diff `search_items` outputs + enforce strict 6-field public allowlist security check."""
	diffs: list[dict[str, Any]] = []
	r_items = (rust_payload or {}).get("items")
	o_items = (oracle_payload or {}).get("items")
	if not isinstance(r_items, list) or not isinstance(o_items, list):
		return [{"path": "search.items", "kind": "shape", "rust": type(r_items).__name__, "oracle": type(o_items).__name__}]

	for idx, row in enumerate(r_items):
		if not isinstance(row, dict):
			diffs.append({"path": f"search.items[{idx}]", "kind": "row_type", "rust": type(row).__name__})
			continue
		extra = sorted(set(row) - PUBLIC_ITEM_FIELDS)
		if extra:
			leaked_sensitive = sorted(set(extra) & SENSITIVE_ITEM_FIELDS)
			diffs.append(
				{
					"path": f"search.items[{idx}].allowlist",
					"kind": "sensitive_field_leak" if leaked_sensitive else "extra_field",
					"extra": extra,
					"sensitive": leaked_sensitive,
				}
			)

	if len(r_items) != len(o_items):
		diffs.append({"path": "search.items", "kind": "row_count", "rust": len(r_items), "oracle": len(o_items)})
		return diffs

	for idx, (r_row, o_row) in enumerate(zip(r_items, o_items, strict=True)):
		if not isinstance(r_row, dict) or not isinstance(o_row, dict):
			diffs.append({"path": f"search.items[{idx}]", "kind": "invalid_record"})
			continue
		diffs.extend(
			diff_record(
				r_row,
				o_row,
				("item_code", "item_name", "stock_uom", "barcode", "rate", "actual_qty"),
				f"search.items[{idx}]",
				float_cols=frozenset(("rate", "actual_qty")),
				float_tol=float_tol,
			)
		)
	return diffs


GP_PAGE_NUMERIC_FIELDS = frozenset(
	("qty", "avg._selling_rate", "valuation_rate", "selling_amount", "buying_amount", "gross_profit", "gross_profit_%")
)


def _canonicalize_bundle_runs(rows: list[dict[str, Any]]) -> list[dict[str, Any]]:
	"""Sort only contiguous indent==2.0 product-bundle component runs (ERPNext Packed Item order is unordered)."""
	out: list[dict[str, Any]] = []
	i = 0
	n = len(rows)
	while i < n:
		row = rows[i]
		if isinstance(row, dict) and row.get("indent") == 2.0:
			parent = str(row.get("parent_invoice") or "")
			j = i + 1
			while j < n and isinstance(rows[j], dict) and rows[j].get("indent") == 2.0 and str(rows[j].get("parent_invoice") or "") == parent:
				j += 1
			run = sorted(
				rows[i:j],
				key=lambda r: (
					str(r.get("item_code") or r.get("sales_invoice") or ""),
					str(r.get("warehouse") or ""),
					str(to_decimal(r.get("qty")) or Decimal(0)),
					str(to_decimal(r.get("buying_amount")) or Decimal(0)),
				),
			)
			out.extend(run)
			i = j
		else:
			out.append(row)
			i += 1
	return out


def diff_paginated_invoice_page(
	rust_cols: list[dict[str, Any]],
	rust_rows: list[dict[str, Any]],
	oracle_cols: list[dict[str, Any]],
	oracle_rows: list[dict[str, Any]],
	*,
	page_size: int = 50,
	tolerance: float = 0.001,
) -> list[dict[str, Any]]:
	"""Diff paginated Fast Gross Profit (`group_by=Invoice`, `invoice_page=1`) against stock ERPNext Oracle prefix."""
	diffs: list[dict[str, Any]] = []
	r_cols = list(rust_cols or [])
	o_cols = list(oracle_cols or [])
	if len(r_cols) != len(o_cols):
		diffs.append({"path": "gp_page.columns", "kind": "column_count", "rust": len(r_cols), "oracle": len(o_cols)})
	else:
		for idx, (rc, oc) in enumerate(zip(r_cols, o_cols, strict=True)):
			if rc != oc:
				diffs.append({"path": f"gp_page.columns[{idx}]", "kind": "column_metadata", "rust": rc, "oracle": oc})

	r_list = list(rust_rows or [])
	o_full = list(oracle_rows or [])
	expected_len = min(int(page_size), len(o_full))
	if len(r_list) != expected_len:
		diffs.append({"path": "gp_page.rows", "kind": "row_count", "rust": len(r_list), "oracle": expected_len})
		return diffs

	r_norm = _canonicalize_bundle_runs(r_list)
	o_norm = _canonicalize_bundle_runs(o_full[:expected_len])
	for idx, (r_row, o_row) in enumerate(zip(r_norm, o_norm, strict=True)):
		if not isinstance(r_row, dict) or not isinstance(o_row, dict):
			if r_row != o_row:
				diffs.append({"path": f"gp_page.rows[{idx}]", "kind": "row_type", "rust": r_row, "oracle": o_row})
			continue
		for field in sorted(set(r_row) | set(o_row)):
			rv = r_row.get(field)
			ov = o_row.get(field)
			if field in GP_PAGE_NUMERIC_FIELDS:
				if (rv is None) != (ov is None):
					diffs.append({"path": f"gp_page.rows[{idx}].{field}", "kind": "null_numeric", "rust": rv, "oracle": ov})
				elif rv is not None:
					diffs.extend(diff_field(rv, ov, f"gp_page.rows[{idx}].{field}", float_tol=tolerance))
			else:
				diffs.extend(diff_field(rv, ov, f"gp_page.rows[{idx}].{field}"))
	return diffs


def diff_csv_exports(rust_csv: bytes | str, oracle_csv: bytes | str, *, currency_precision: int = 3) -> list[dict[str, Any]]:
	"""Issue #28 logical parity: exact header/details and a final Total at pinned currency precision."""
	diffs: list[dict[str, Any]] = []
	r_text = rust_csv.decode("utf-8") if isinstance(rust_csv, bytes) else rust_csv
	o_text = oracle_csv.decode("utf-8") if isinstance(oracle_csv, bytes) else oracle_csv
	r_rows = list(csv.reader(io.StringIO(r_text)))
	o_rows = list(csv.reader(io.StringIO(o_text)))

	if not r_rows or not o_rows:
		return [{"path": "csv", "kind": "empty", "rust_rows": len(r_rows), "oracle_rows": len(o_rows)}]

	if r_rows[0] != o_rows[0]:
		diffs.append({"path": "csv.header", "kind": "exact", "rust": r_rows[0], "oracle": o_rows[0]})
		return diffs

	expected_cols = len(o_rows[0])
	for side, rows in (("rust", r_rows), ("oracle", o_rows)):
		for idx, row in enumerate(rows[1:], start=1):
			if len(row) != expected_cols:
				return [{"path": f"csv.row[{idx}].cols", "kind": "column_count", "side": side, "count": len(row), "expected": expected_cols}]

	r_body = r_rows[1:]
	o_body = o_rows[1:]
	r_total = r_body[-1] if r_body and r_body[-1] and r_body[-1][0] == "Total" else None
	o_total = o_body[-1] if o_body and o_body[-1] and o_body[-1][0] == "Total" else None
	if r_total is None or o_total is None:
		return [{"path": "csv.total_row", "kind": "presence", "rust": r_total is not None, "oracle": o_total is not None}]
	elif r_total is not None and o_total is not None:
		for col_idx, (lv, rv) in enumerate(zip(r_total, o_total, strict=True)):
			dl = to_decimal(lv)
			dr = to_decimal(rv)
			if dl is not None and dr is not None:
				quantum = Decimal(1).scaleb(-currency_precision)
				if dl.quantize(quantum, rounding=ROUND_HALF_UP) != dr.quantize(quantum, rounding=ROUND_HALF_UP):
					diffs.append({"path": f"csv.total[{col_idx}]", "kind": "numeric", "rust": lv, "oracle": rv})
			elif lv != rv:
				diffs.append({"path": f"csv.total[{col_idx}]", "kind": "exact", "rust": lv, "oracle": rv})
		r_body = r_body[:-1]
		o_body = o_body[:-1]

	if len(r_body) != len(o_body):
		diffs.append({"path": "csv.detail_count", "kind": "row_count", "rust": len(r_body), "oracle": len(o_body)})
		return diffs

	r_counter = Counter(tuple(row) for row in r_body)
	o_counter = Counter(tuple(row) for row in o_body)
	if r_counter != o_counter:
		missing = list((o_counter - r_counter).items())[:5]
		extra = list((r_counter - o_counter).items())[:5]
		diffs.append(
			{
				"path": "csv.detail_multiset",
				"kind": "multiset_mismatch",
				"missing_sample": missing,
				"extra_sample": extra,
			}
		)
	return diffs


# ---------------------------------------------------------------------------
# HTTP session helper (stdlib-only, zero third-party deps)
# ---------------------------------------------------------------------------


class FrappeHttpClient:
	def __init__(self, base_url: str, site_name: str, *, timeout: float = 60.0):
		self.base_url = assert_safe_url(base_url, "http")
		self.site_name = assert_safe_site(site_name)
		self.timeout = timeout
		self.sid: str | None = None
		self.csrf_token: str | None = None

	def _headers(self, extra: dict[str, str] | None = None) -> dict[str, str]:
		headers = {
			"Accept": "application/json",
			"Host": self.site_name,
			"X-Frappe-Site-Name": self.site_name,
		}
		if self.sid:
			headers["Cookie"] = f"sid={self.sid}"
		if self.csrf_token:
			headers["X-Frappe-CSRF-Token"] = self.csrf_token
		if extra:
			headers.update(extra)
		return headers

	def request(
		self,
		method: str,
		path: str,
		*,
		query: dict[str, Any] | None = None,
		json_body: dict[str, Any] | None = None,
		form_body: dict[str, Any] | None = None,
		extra_headers: dict[str, str] | None = None,
	) -> tuple[int, dict[str, str], bytes, list[str]]:
		url = f"{self.base_url}{path}"
		if query:
			filtered = {k: v for k, v in query.items() if v is not None}
			if filtered:
				url = f"{url}?{urllib.parse.urlencode(filtered)}"
		headers = self._headers(extra_headers)
		data = None
		if json_body is not None:
			data = json.dumps(json_body, default=str).encode("utf-8")
			headers["Content-Type"] = "application/json"
		elif form_body is not None:
			data = urllib.parse.urlencode(form_body).encode("utf-8")
			headers["Content-Type"] = "application/x-www-form-urlencoded"
		req = urllib.request.Request(url, data=data, headers=headers, method=method)
		try:
			with urllib.request.urlopen(req, timeout=self.timeout) as resp:
				set_cookies = list(resp.headers.get_all("Set-Cookie") or [])
				return int(resp.status), {k.lower(): v for k, v in resp.headers.items()}, resp.read(), set_cookies
		except urllib.error.HTTPError as exc:
			set_cookies = list(exc.headers.get_all("Set-Cookie") or []) if exc.headers else []
			return int(exc.code), {k.lower(): v for k, v in (exc.headers.items() if exc.headers else ())}, exc.read(), set_cookies

	def login(self, user: str, password: str) -> None:
		status, _headers, raw, set_cookies = self.request("POST", "/api/method/login", form_body={"usr": user, "pwd": password})
		if status != 200:
			raise RuntimeError(f"Login failed on {self.base_url} for {user}: HTTP {status}")
		cookie = SimpleCookie()
		for raw_cookie in set_cookies:
			cookie.load(raw_cookie)
		if "sid" in cookie:
			self.sid = cookie["sid"].value
		if "csrf_token" in cookie:
			self.csrf_token = cookie["csrf_token"].value
		try:
			body = json.loads(raw.decode("utf-8"))
		except ValueError:
			body = {}
		if not self.csrf_token and isinstance(body, dict):
			msg = body.get("message")
			if isinstance(msg, dict) and msg.get("csrf_token"):
				self.csrf_token = str(msg["csrf_token"])
		if not self.sid:
			raise RuntimeError(f"Login succeeded on {self.base_url} but returned no sid cookie")
		if not self.csrf_token:
			# Fetch /app once to extract csrf_token
			app_status, _app_headers, app_raw, _app_cookies = self.request(
				"GET", "/app", extra_headers={"Accept": "text/html,application/xhtml+xml"}
			)
			if 200 <= app_status < 400:
				html = app_raw.decode("utf-8", errors="replace")
				match = re.search(r'(?:frappe\.csrf_token|window\.csrf_token)\s*=\s*["\']([^"\']+)["\']', html)
				if match:
					self.csrf_token = match.group(1)

	def get_json(self, path: str, *, query: dict[str, Any] | None = None, extra_headers: dict[str, str] | None = None):
		status, headers, raw, _cookies = self.request("GET", path, query=query, extra_headers=extra_headers)
		try:
			body = json.loads(raw.decode("utf-8")) if raw else {}
		except ValueError:
			body = {"raw": raw.decode("utf-8", errors="replace")}
		return {"status_code": status, "headers": headers, "body": body}

	def post_json(self, path: str, payload: dict[str, Any], *, extra_headers: dict[str, str] | None = None):
		status, headers, raw, _cookies = self.request("POST", path, json_body=payload, extra_headers=extra_headers)
		try:
			body = json.loads(raw.decode("utf-8")) if raw else {}
		except ValueError:
			body = {"raw": raw.decode("utf-8", errors="replace")}
		return {"status_code": status, "headers": headers, "body": body}


# ---------------------------------------------------------------------------
# In-container Frappe Oracle snapshot & rollback-isolated parity runner
# ---------------------------------------------------------------------------


def _query_dicts(frappe_mod, sql: str, params: tuple[Any, ...]) -> list[dict[str, Any]]:
	rows = frappe_mod.db.sql(sql, params, as_dict=True)
	return [dict(row) for row in (rows or [])]


def _capture_series_snapshot(frappe_mod, prefixes: tuple[str, ...]) -> dict[str, int]:
	if not prefixes:
		return {}
	out: dict[str, int] = {}
	for prefix in prefixes:
		rows = frappe_mod.db.sql("SELECT `current` FROM `tabSeries` WHERE `name` = %s", (prefix,))
		out[prefix] = int(rows[0][0]) if rows else 0
	return out


def _capture_bin_map(frappe_mod, pairs: list[tuple[str, str]]) -> dict[str, dict[str, Any]]:
	out: dict[str, dict[str, Any]] = {}
	for item_code, warehouse in sorted(set(pairs)):
		rows = _query_dicts(
			frappe_mod,
			"SELECT `actual_qty`, `projected_qty`, `reserved_qty`, `valuation_rate`, `stock_value` "
			"FROM `tabBin` WHERE `item_code` = %s AND `warehouse` = %s LIMIT 1",
			(item_code, warehouse),
		)
		row = rows[0] if rows else {col: 0 for col in BIN_DELTA_COLS}
		out[f"{item_code}|{warehouse}"] = row
	return out


def _compute_bin_deltas(
	before: dict[str, dict[str, Any]], after: dict[str, dict[str, Any]]
) -> dict[str, dict[str, str]]:
	deltas: dict[str, dict[str, str]] = {}
	for key in sorted(set(before) | set(after)):
		b = before.get(key) or {}
		a = after.get(key) or {}
		deltas[key] = {
			col: str((to_decimal(a.get(col)) or Decimal(0)) - (to_decimal(b.get(col)) or Decimal(0)))
			for col in BIN_DELTA_COLS
		}
	return deltas


def diff_rollback_state(before: dict, after: dict) -> list[dict[str, Any]]:
	"""Row counts cannot detect an update to an existing Bin or numbering series."""
	return [
		{"path": f"rollback.{key}", "kind": "persisted_update"}
		for key in sorted(set(before) | set(after))
		if key not in before or key not in after or before[key] != after[key]
	]


def _stock_state_after_rollback(frappe_mod, pairs, prefixes):
	# The previous read transaction predates the Rust request; don't reuse its snapshot.
	frappe_mod.db.rollback()
	return {"bins": _capture_bin_map(frappe_mod, pairs), "series": _capture_series_snapshot(frappe_mod, prefixes)}


def _capture_oracle_sale_tables(
	frappe_mod,
	name: str,
	*,
	company: str,
	posting_date: str,
	pairs: list[tuple[str, str]],
	bin_before: dict[str, dict[str, Any]],
	series_before: dict[str, int],
	day_gen_before: int,
	idempotency_key_str: str | None = None,
) -> dict[str, Any]:
	from khitmee_ops.profit_summary import store as profit_store

	year = posting_date[:4]
	series_prefixes = (f"ACC-SINV-{year}-", f"MAT-SLE-{year}-", f"ACC-GLE-{year}-", f"ACC-PLE-{year}-")
	series_after = _capture_series_snapshot(frappe_mod, series_prefixes)
	series_deltas = {p: series_after.get(p, 0) - series_before.get(p, 0) for p in series_prefixes}

	si_cols = ", ".join(f"`{c}`" for c in SALES_INVOICE_COLS)
	sii_cols = ", ".join(f"`{c}`" for c in SALES_INVOICE_ITEM_COLS)
	sip_cols = ", ".join(f"`{c}`" for c in SALES_INVOICE_PAYMENT_COLS)
	sle_cols = ", ".join(f"`{c}`" for c in SLE_COLS)
	gl_cols = ", ".join(f"`{c}`" for c in GL_COLS)
	ple_cols = ", ".join(f"`{c}`" for c in PLE_COLS)

	si_rows = _query_dicts(frappe_mod, f"SELECT {si_cols} FROM `tabSales Invoice` WHERE `name` = %s", (name,))
	sii_rows = _query_dicts(
		frappe_mod, f"SELECT {sii_cols} FROM `tabSales Invoice Item` WHERE `parent` = %s ORDER BY `idx` ASC", (name,)
	)
	sip_rows = _query_dicts(
		frappe_mod, f"SELECT {sip_cols} FROM `tabSales Invoice Payment` WHERE `parent` = %s ORDER BY `idx` ASC", (name,)
	)
	sle_rows = _query_dicts(
		frappe_mod,
		f"SELECT {sle_cols} FROM `tabStock Ledger Entry` WHERE `voucher_type` = 'Sales Invoice' AND `voucher_no` = %s",
		(name,),
	)
	gl_rows = _query_dicts(
		frappe_mod,
		f"SELECT {gl_cols} FROM `tabGL Entry` WHERE `voucher_type` = 'Sales Invoice' AND `voucher_no` = %s",
		(name,),
	)
	ple_rows = _query_dicts(
		frappe_mod,
		f"SELECT {ple_cols} FROM `tabPayment Ledger Entry` WHERE `voucher_type` = 'Sales Invoice' AND `voucher_no` = %s",
		(name,),
	)
	bin_after = _capture_bin_map(frappe_mod, pairs)
	day_state = profit_store.get_day_state(company, posting_date) or {}
	day_gen_after = int(day_state.get("dirty_generation") or 0)

	idem_row = None
	if idempotency_key_str:
		idem_rows = _query_dicts(
			frappe_mod,
			"SELECT `idempotency_key`, `reference_doctype`, `reference_name`, `request_fingerprint` "
			"FROM `tabKhitmee Idempotency Log` WHERE `idempotency_key` = %s",
			(idempotency_key_str,),
		)
		idem_row = idem_rows[0] if idem_rows else None

	return {
		"sales_invoice": si_rows[0] if si_rows else {},
		"sales_invoice_items": sii_rows,
		"sales_invoice_payments": sip_rows,
		"stock_ledger_entries": sle_rows,
		"bin_deltas": _compute_bin_deltas(bin_before, bin_after),
		"gl_entries": gl_rows,
		"payment_ledger_entries": ple_rows,
		"series_deltas": series_deltas,
		"idempotency_log": idem_row,
		"profit_day_state": {
			"company": day_state.get("company") or company,
			"posting_date": str(day_state.get("posting_date") or posting_date)[:10],
			"status": day_state.get("status"),
			"dirty_generation_delta": day_gen_after - day_gen_before,
		},
	}


def _capture_transfer_account_context(
	frappe_mod, stock_entry: dict[str, Any], company: str
) -> dict[str, Any]:
	source = str(stock_entry.get("from_warehouse") or "").strip()
	target = str(stock_entry.get("to_warehouse") or "").strip()
	if not source or not target or not company:
		return {}
	company_rows = _query_dicts(
		frappe_mod,
		"SELECT `default_inventory_account`, `stock_adjustment_account`, `enable_item_wise_inventory_account` "
		"FROM `tabCompany` WHERE `name` = %s LIMIT 1",
		(company,),
	)
	if not company_rows:
		return {}
	company_row = company_rows[0]
	warehouse_rows = _query_dicts(
		frappe_mod,
		"SELECT `name`, `account`, `parent_warehouse`, `company` FROM `tabWarehouse` WHERE `company` = %s",
		(company,),
	)
	warehouses = {str(row.get("name") or ""): row for row in warehouse_rows}

	def clean(value: Any) -> str:
		return str(value or "").strip()

	default_account = clean(company_row.get("default_inventory_account"))
	if not default_account:
		stock_accounts = [
			str(row[0])
			for row in (frappe_mod.db.sql(
				"SELECT `name` FROM `tabAccount` WHERE `account_type` = 'Stock' AND `is_group` = 0 AND `company` = %s",
				(company,),
			) or [])
		]
		if len(stock_accounts) == 1:
			default_account = stock_accounts[0]

	def resolve(warehouse: str) -> str | None:
		row = warehouses.get(warehouse)
		if row is None:
			return None
		account = clean(row.get("account"))
		if account:
			return account
		seen: set[str] = set()
		parent = clean(row.get("parent_warehouse"))
		while parent and parent not in seen:
			seen.add(parent)
			parent_row = warehouses.get(parent)
			if parent_row is None:
				break
			account = clean(parent_row.get("account"))
			if account:
				return account
			parent = clean(parent_row.get("parent_warehouse"))
		return default_account or None

	return {
		"source_warehouse": source,
		"target_warehouse": target,
		"source_stock_account": resolve(source),
		"target_stock_account": resolve(target),
		"stock_adjustment_account": clean(company_row.get("stock_adjustment_account")) or None,
		"item_wise_inventory_account": bool(int(company_row.get("enable_item_wise_inventory_account") or 0)),
	}


def _capture_oracle_transfer_tables(
	frappe_mod,
	name: str,
	*,
	company: str,
	posting_date: str,
	pairs: list[tuple[str, str]],
	bin_before: dict[str, dict[str, Any]],
	series_before: dict[str, int],
	dirty_ranges_before: int,
	idempotency_key_str: str | None = None,
) -> dict[str, Any]:
	from khitmee_ops.profit_summary import store as profit_store

	year = posting_date[:4]
	series_prefixes = (f"MAT-STE-{year}-", f"MAT-SLE-{year}-", f"ACC-GLE-{year}-")
	series_after = _capture_series_snapshot(frappe_mod, series_prefixes)
	series_deltas = {p: series_after.get(p, 0) - series_before.get(p, 0) for p in series_prefixes}

	ste_cols = ", ".join(f"`{c}`" for c in STOCK_ENTRY_COLS)
	sted_cols = ", ".join(f"`{c}`" for c in STOCK_ENTRY_DETAIL_COLS)
	ple_cols = ", ".join(f"`{c}`" for c in PLE_COLS)
	sle_cols = ", ".join(f"`{c}`" for c in SLE_COLS)
	gl_cols = ", ".join(f"`{c}`" for c in GL_COLS)

	ste_rows = _query_dicts(frappe_mod, f"SELECT {ste_cols} FROM `tabStock Entry` WHERE `name` = %s", (name,))
	sted_rows = _query_dicts(
		frappe_mod, f"SELECT {sted_cols} FROM `tabStock Entry Detail` WHERE `parent` = %s ORDER BY `idx` ASC", (name,)
	)
	sle_rows = _query_dicts(
		frappe_mod,
		f"SELECT {sle_cols} FROM `tabStock Ledger Entry` WHERE `voucher_type` = 'Stock Entry' AND `voucher_no` = %s",
		(name,),
	)
	gl_rows = _query_dicts(
		frappe_mod,
		f"SELECT {gl_cols} FROM `tabGL Entry` WHERE `voucher_type` = 'Stock Entry' AND `voucher_no` = %s",
		(name,),
	)
	bin_after = _capture_bin_map(frappe_mod, pairs)
	dirty_ranges_after = len(profit_store.get_unprocessed_dirty_ranges(company))

	idem_row = None
	if idempotency_key_str:
		idem_rows = _query_dicts(
			frappe_mod,
			"SELECT `idempotency_key`, `reference_doctype`, `reference_name`, `request_fingerprint` "
			"FROM `tabKhitmee Idempotency Log` WHERE `idempotency_key` = %s",
			(idempotency_key_str,),
		)
		idem_row = idem_rows[0] if idem_rows else None

	return {
		"stock_entry": ste_rows[0] if ste_rows else {},
		"stock_entry_details": sted_rows,
		"transfer_context": _capture_transfer_account_context(frappe_mod, ste_rows[0] if ste_rows else {}, company),
		"stock_ledger_entries": sle_rows,
		"bin_deltas": _compute_bin_deltas(bin_before, bin_after),
		"gl_entries": gl_rows,
		"payment_ledger_entries": _query_dicts(
			frappe_mod,
			f"SELECT {ple_cols} FROM `tabPayment Ledger Entry` WHERE `voucher_type` = 'Stock Entry' AND `voucher_no` = %s",
			(name,),
		),
		"series_deltas": series_deltas,
		"idempotency_log": idem_row,
		"profit_dirty_range_added": dirty_ranges_after - dirty_ranges_before,
	}


class DiffOracleReportCache:
	"""Hash-pinned in-process report oracle access backed by perf_parity.ParityOracleCache."""

	def __init__(
		self,
		parity_module,
		frappe_mod,
		*,
		cache_dir,
		manifest_path=None,
		manifest_sha256=None,
		site=None,
		user="Administrator",
	):
		self.parity = parity_module
		self.cache = parity_module.ParityOracleCache(
			cache_dir,
			manifest_path=manifest_path,
			manifest_sha256=manifest_sha256,
		)
		self.db_fingerprint = parity_module.capture_db_fingerprint(frappe_mod, site)
		self.precision_settings = parity_module.capture_precision_settings(frappe_mod)
		self.user = str(user or "Administrator")
		self._source_sha256 = {}

	def source_sha256(self, report):
		if report not in ("Gross Profit", "Stock Balance"):
			raise self.parity.OracleCacheDriftError(f"oracle caching is not allowed for report {report!r}")
		if report not in self._source_sha256:
			if report == "Gross Profit":
				self._source_sha256[report] = self.parity.capture_erpnext_gp_source_sha256()
			else:
				self._source_sha256[report] = self.parity.capture_erpnext_stock_balance_source_sha256()
		return self._source_sha256[report]

	def key(self, report, filters):
		return self.parity.build_oracle_cache_key(
			db_fingerprint=self.db_fingerprint,
			erpnext_source_sha256=self.source_sha256(report),
			report=report,
			filters=dict(filters or {}),
			user=self.user,
			precision_settings=self.precision_settings,
		)

	def get_or_run(self, report, filters, run_live):
		key = self.key(report, filters)
		cached = self.cache.get(
			key,
			expected_db_fingerprint=self.db_fingerprint,
			expected_source_sha256=key["erpnext_source_sha256"],
			expected_precision=self.precision_settings,
		)
		if cached is not None:
			columns, rows = cached
			return columns, rows, True
		columns, rows = run_live()
		if self.cache.manifest_sha256 is None:
			self.cache.put(key, columns, rows)
		return columns, rows, False


def run_inside_container(args: argparse.Namespace) -> int:
	"""Execute paired differential verification inside the khitmee-perf sidecar."""
	import perf_parity
	from khitmee_ops.api import search as search_mod
	from khitmee_ops.api import vouchers as vouchers_mod
	from khitmee_ops.api.payloads import idempotency_key
	from khitmee_ops.profit_summary import store as profit_store

	frappe, site = perf_parity.connect_frappe(args.site)
	frappe.set_user(args.user)
	edge_url = assert_safe_url(args.edge_url, "edge")
	edge_client = FrappeHttpClient(edge_url, site, timeout=args.timeout)
	def report_client():
		if args.report_session_mode == "reuse":
			return edge_client
		if not args.admin_password:
			raise ValueError("fresh-per-case requires a configured perf login")
		client = FrappeHttpClient(edge_url, site, timeout=args.timeout)
		client.login(args.user, args.admin_password)
		return client

	if args.admin_password:
		edge_client.login(args.user, args.admin_password)

	sections = set(args.sections)
	report: dict[str, Any] = {
		"site": site,
		"edge_url": edge_url,
		"mode": args.mode,
		"report_session_mode": args.report_session_mode,
		"voucher_oracle": "Python voucher API, edge bridge disabled, pre-rollback SQL readback",
		"voucher_response_scope": "internal rollback payload adapted to Frappe envelope" if args.mode == "rollback" else "public edge HTTP response",
		"sections": sorted(sections),
		"cases": [],
		"passed": True,
	}

	before_counts = perf_parity.persisted_table_counts(frappe)
	t_all = time.monotonic()
	oracle_report_cache = None
	if args.oracle_cache_dir:
		oracle_report_cache = DiffOracleReportCache(
			perf_parity,
			frappe,
			cache_dir=args.oracle_cache_dir,
			manifest_path=args.oracle_manifest,
			manifest_sha256=args.oracle_manifest_sha256,
			site=site,
			user=args.user,
		)

	def oracle_report_wire(report_name, filters):
		def run_live():
			with _disable_edge_bridge():
				raw = frappe.get_attr("frappe.desk.query_report.run")(
					report_name,
					filters=filters,
					ignore_prepared_report=True,
					are_default_filters=False,
				)
			return raw.get("columns") or [], raw.get("result") or []

		oracle_cache_hit = False
		if oracle_report_cache is not None:
			columns_raw, rows_raw, oracle_cache_hit = oracle_report_cache.get_or_run(report_name, filters, run_live)
		else:
			columns_raw, rows_raw = run_live()
		wire = json.loads(frappe.as_json({"columns": columns_raw, "result": rows_raw}))
		return wire.get("columns") or [], wire.get("result") or [], oracle_cache_hit

	try:
		shop1 = perf_parity.resolve_warehouse(frappe, "Shop 1")
		shop2 = perf_parity.resolve_warehouse(frappe, "Shop 2")
		dist1 = perf_parity.resolve_warehouse(frappe, "Dist Hub 1")
		company = perf_parity.company_for_warehouse(frappe, shop1)

		# 1. VOUCHER DIFFERENTIAL (Sales 10/50/200L, price-override, credit, multi-UOM, transfer)
		if "voucher" in sections:
			sizes = [int(s.strip()) for s in args.sizes.split(",") if s.strip()]
			sale_cases = []
			for idx, line_count in enumerate(sizes):
				sale_cases.append((f"pos_cash_{line_count}L", line_count, False, True, args.seed + 10 + idx))
			sale_cases.append(("price_override_rounding_4L", 4, True, True, args.seed + 100))
			sale_cases.append(("credit_sale_3L", 3, False, False, args.seed + 101))

			for label, line_count, override_rate, is_pos, seed_val in sale_cases:
				t0 = time.monotonic()
				inputs = perf_parity.choose_sale_inputs(frappe, shop1, seed_val, lines=line_count, override=override_rate)
				if not is_pos:
					inputs["payment_mode"] = None
				pairs = perf_parity.sale_pairs(inputs)
				client_vid = f"rustdiff-{label}-{seed_val}"
				idem_key = idempotency_key("sale", client_vid, user=frappe.session.user)
				posting_date = str(frappe.utils.nowdate())
				year = posting_date[:4]
				series_prefixes = (f"ACC-SINV-{year}-", f"MAT-SLE-{year}-", f"ACC-GLE-{year}-", f"ACC-PLE-{year}-")

				# The public Python path exercises ERPNext submit AND the real idempotency reservation.
				frappe.db.rollback()
				bin_before = _capture_bin_map(frappe, pairs)
				series_before = _capture_series_snapshot(frappe, series_prefixes)
				day_before = profit_store.get_day_state(company, posting_date) or {}
				day_gen_before = int(day_before.get("dirty_generation") or 0)
				try:
					with _disable_edge_bridge():
						if vouchers_mod.sale_posting.enabled() and line_count >= 100:
							raise RuntimeError("voucher rollback verification requires synchronous sale posting")
						oracle_payload = perf_parity.build_new_sale(frappe, vouchers_mod, inputs, override_rate, client_vid)()
						oracle_tables = _capture_oracle_sale_tables(
							frappe,
							oracle_payload["voucher_no"],
							company=company,
							posting_date=posting_date,
							pairs=pairs,
							bin_before=bin_before,
							series_before=series_before,
							day_gen_before=day_gen_before,
							idempotency_key_str=idem_key,
						)
						oracle_snap = {
							"tables": oracle_tables,
							"http": {"status_code": 200, "body": {"message": oracle_payload}},
						}
				finally:
					frappe.db.rollback()
					perf_parity.clear_document_cache(frappe)

				# --- Rust khitmee-edge arm ---
				req_body = {
					"client_voucher_id": client_vid,
					"warehouse": inputs["warehouse"],
					"customer": inputs["customer"],
					"price_list": inputs["price_list"],
					"items": inputs["items"],
					"payment_mode": inputs["payment_mode"],
					"printer_type": "voucher",
					"override_rate": override_rate,
				}
				diffs: list[dict[str, Any]] = []
				if args.mode == "rollback":
					parity_headers = {"X-Khitmee-Parity-Rollback": "1"}
					if args.parity_token:
						parity_headers["X-Khitmee-Parity-Token"] = args.parity_token
					rust_http = edge_client.post_json(
						"/internal/parity/submit_sale",
						{"user": args.user, "rollback": True, "payload": req_body},
						extra_headers=parity_headers,
					)
					body = rust_http.get("body") if isinstance(rust_http.get("body"), dict) else {}
					handled_by, fallback_reason = _extract_handler_and_reason(rust_http["headers"], body)
					if rust_http["status_code"] != 200:
						diffs.append(
							{
								"path": "parity.http.status_code",
								"kind": "parity_http_error",
								"rust": rust_http["status_code"],
								"oracle": 200,
								"error": body.get("error") if isinstance(body, dict) else body,
							}
						)
					rust_snap = {
						"tables": body.get("tables") if isinstance(body.get("tables"), dict) else {},
						"http": {
							"status_code": body.get("status_code", rust_http["status_code"]),
							"body": {"message": body.get("response")},
						},
					}
				else:
					rust_http = edge_client.post_json("/api/method/khitmee_ops.api.vouchers.submit_sale", req_body)
					handled_by, fallback_reason = _extract_handler_and_reason(rust_http["headers"], rust_http.get("body"))
					# End any MariaDB REPEATABLE READ snapshot before reading edge's committed rows.
					frappe.db.rollback()
					vno = ((rust_http.get("body") or {}).get("message") or {}).get("voucher_no")
					rust_tables = (
						_capture_oracle_sale_tables(
							frappe,
							vno,
							company=company,
							posting_date=posting_date,
							pairs=pairs,
							bin_before=bin_before,
							series_before=series_before,
							day_gen_before=day_gen_before,
							idempotency_key_str=idem_key,
						)
						if vno
						else {}
					)
					rust_snap = {"tables": rust_tables, "http": rust_http}

				diffs.extend(diff_voucher_snapshots(rust_snap, oracle_snap, voucher_kind="sale"))
				if args.mode == "rollback":
					diffs.extend(diff_rollback_state(
						{"bins": bin_before, "series": series_before},
						_stock_state_after_rollback(frappe, pairs, series_prefixes),
					))
				case_ok = len(diffs) == 0
				if not case_ok:
					report["passed"] = False
				report["cases"].append(
					{
						"section": "voucher",
						"case": label,
						"handled_by": handled_by,
						"fallback_reason": fallback_reason,
						"elapsed_ms": round((time.monotonic() - t0) * 1000, 1),
						"passed": case_ok,
						"diff_count": len(diffs),
						"diffs": diffs[:20],
					}
				)

			# Direct transfer case
			t0 = time.monotonic()
			transfer_items = perf_parity.choose_sale_inputs(frappe, dist1, args.seed + 200, lines=args.transfer_lines, override=False)["items"]
			transfer_inputs = {"source": dist1, "target": shop2, "items": transfer_items}
			t_pairs = perf_parity.transfer_pairs(transfer_inputs)
			t_vid = f"rustdiff-transfer-{args.seed}"
			if args.transfer_lines != 3:
				t_vid += f"-{args.transfer_lines}L"
			t_idem = idempotency_key("transfer", t_vid, user=frappe.session.user)
			posting_date = str(frappe.utils.nowdate())
			year = posting_date[:4]
			t_series_prefixes = (f"MAT-STE-{year}-", f"MAT-SLE-{year}-", f"ACC-GLE-{year}-")

			frappe.db.rollback()
			t_bin_before = _capture_bin_map(frappe, t_pairs)
			t_series_before = _capture_series_snapshot(frappe, t_series_prefixes)
			t_dr_before = len(profit_store.get_unprocessed_dirty_ranges(company))
			try:
				with _disable_edge_bridge():
					oracle_t_payload = perf_parity.build_new_transfer(frappe, vouchers_mod, transfer_inputs, t_vid)()
					oracle_t_tables = _capture_oracle_transfer_tables(
						frappe,
						oracle_t_payload["voucher_no"],
						company=company,
						posting_date=posting_date,
						pairs=t_pairs,
						bin_before=t_bin_before,
						series_before=t_series_before,
						dirty_ranges_before=t_dr_before,
						idempotency_key_str=t_idem,
					)
					oracle_t_snap = {
						"tables": oracle_t_tables,
						"http": {"status_code": 200, "body": {"message": oracle_t_payload}},
					}
			finally:
				frappe.db.rollback()
				perf_parity.clear_document_cache(frappe)

			t_req = {
				"client_voucher_id": t_vid,
				"source_warehouse": dist1,
				"target_warehouse": shop2,
				"transfer_mode": "direct",
				"items": transfer_items,
				"printer_type": "voucher",
			}
			t_diffs: list[dict[str, Any]] = []
			if args.mode == "rollback":
				parity_headers = {"X-Khitmee-Parity-Rollback": "1"}
				if args.parity_token:
					parity_headers["X-Khitmee-Parity-Token"] = args.parity_token
				rust_t_http = edge_client.post_json(
					"/internal/parity/submit_transfer",
					{"user": args.user, "rollback": True, "payload": t_req},
					extra_headers=parity_headers,
				)
				tbody = rust_t_http.get("body") if isinstance(rust_t_http.get("body"), dict) else {}
				t_handled, t_fallback_reason = _extract_handler_and_reason(rust_t_http["headers"], tbody)
				if rust_t_http["status_code"] != 200:
					t_diffs.append(
						{
							"path": "parity.http.status_code",
							"kind": "parity_http_error",
							"rust": rust_t_http["status_code"],
							"oracle": 200,
							"error": tbody.get("error") if isinstance(tbody, dict) else tbody,
						}
					)
				rust_t_snap = {
					"tables": tbody.get("tables") if isinstance(tbody.get("tables"), dict) else {},
					"http": {
						"status_code": tbody.get("status_code", rust_t_http["status_code"]),
						"body": {"message": tbody.get("response")},
					},
				}
			else:
				rust_t_http = edge_client.post_json("/api/method/khitmee_ops.api.vouchers.submit_transfer", t_req)
				t_handled, t_fallback_reason = _extract_handler_and_reason(rust_t_http["headers"], rust_t_http.get("body"))
				# End any MariaDB REPEATABLE READ snapshot before reading edge's committed rows.
				frappe.db.rollback()
				tvno = ((rust_t_http.get("body") or {}).get("message") or {}).get("voucher_no")
				rust_t_tables = (
					_capture_oracle_transfer_tables(
						frappe,
						tvno,
						company=company,
						posting_date=posting_date,
						pairs=t_pairs,
						bin_before=t_bin_before,
						series_before=t_series_before,
						dirty_ranges_before=t_dr_before,
						idempotency_key_str=t_idem,
					)
					if tvno
					else {}
				)
				rust_t_snap = {"tables": rust_t_tables, "http": rust_t_http}

			t_against_events: list[dict[str, Any]] = []
			t_diffs.extend(diff_voucher_snapshots(
				rust_t_snap,
				oracle_t_snap,
				voucher_kind="transfer",
				against_equivalence_events=t_against_events,
			))
			if args.mode == "rollback":
				t_diffs.extend(diff_rollback_state(
					{"bins": t_bin_before, "series": t_series_before},
					_stock_state_after_rollback(frappe, t_pairs, t_series_prefixes),
				))
			t_ok = len(t_diffs) == 0
			if not t_ok:
				report["passed"] = False
			report["cases"].append(
				{
					"section": "voucher",
					"case": f"direct_transfer_{len(transfer_items)}L",
					"handled_by": t_handled,
					"fallback_reason": t_fallback_reason,
					"elapsed_ms": round((time.monotonic() - t0) * 1000, 1),
					"passed": t_ok,
					"diff_count": len(t_diffs),
					"diffs": t_diffs[:20],
					"against_equivalence": t_against_events,
				}
			)

		# 2. SEARCH DIFFERENTIAL (incl. Myanmar Unicode, %, _, case-swap, barcode, misses)
		if "search" in sections:
			terms = list(perf_parity.discover_search_terms(frappe))
			for extra_term in ("%", "_", "မြန်မာ", "၀၁၂", "___no_such_item___"):
				if extra_term not in terms:
					terms.append(extra_term)
			search_cases = [(f"search:{term}", term, 15) for term in terms]
			# Use a broad term: zero/default and one return indistinguishable
			# results on the exact-code fixture, masking HTTP coercion errors.
			search_cases.extend((f"limit:{limit!r}", "KM", limit) for limit in (0, -3, "2.9", "invalid", 99))
			for case_name, term, limit in search_cases:
				t0 = time.monotonic()
				with _disable_edge_bridge():
					oracle_res = search_mod.search_items(q=term, warehouse=shop1, price_list=args.price_list, limit=limit)
				rust_http = edge_client.get_json(
					"/api/method/khitmee_ops.api.search.search_items",
					query={"q": term, "warehouse": shop1, "price_list": args.price_list, "limit": limit},
				)
				handled_by, fallback_reason = _extract_handler_and_reason(rust_http["headers"], rust_http.get("body"))
				rust_msg = (rust_http.get("body") or {}).get("message") if isinstance(rust_http.get("body"), dict) else {}
				diffs = []
				if rust_http["status_code"] != 200:
					diffs.append({"path": "http.status_code", "kind": "exact", "rust": rust_http["status_code"], "oracle": 200})
				else:
					diffs.extend(diff_search_responses(rust_msg or {}, oracle_res or {}))
				ok = len(diffs) == 0
				if not ok:
					report["passed"] = False
				report["cases"].append(
					{
						"section": "search",
						"case": case_name,
						"handled_by": handled_by,
						"fallback_reason": fallback_reason,
						"elapsed_ms": round((time.monotonic() - t0) * 1000, 1),
						"passed": ok,
						"diff_count": len(diffs),
						"diffs": diffs[:10],
					}
				)

		# 3. GROSS PROFIT DIFFERENTIAL (Warehouse, Monthly, Invoice detail; ret0 + ret1)
		if "gp" in sections:
			gp_from = perf_parity.DATE_30D_FROM if args.gp_window == "30d" else perf_parity.DATE_1D_FROM
			gp_prefix = "30d" if args.gp_window == "30d" else "1d"
			gp_cases = [
				(
					f"{gp_prefix}-Warehouse-ret0",
					{
						"company": company,
						"from_date": gp_from,
						"to_date": perf_parity.DATE_TO,
						"group_by": "Warehouse",
						"include_returned_invoices": 0,
					},
				),
				(
					f"{gp_prefix}-Warehouse-ret1",
					{
						"company": company,
						"from_date": gp_from,
						"to_date": perf_parity.DATE_TO,
						"group_by": "Warehouse",
						"include_returned_invoices": 1,
					},
				),
				(
					f"{gp_prefix}-Monthly-ret0",
					{
						"company": company,
						"from_date": gp_from,
						"to_date": perf_parity.DATE_TO,
						"group_by": "Monthly",
						"include_returned_invoices": 0,
					},
				),
				(
					f"{gp_prefix}-Monthly-ret1",
					{
						"company": company,
						"from_date": gp_from,
						"to_date": perf_parity.DATE_TO,
						"group_by": "Monthly",
						"include_returned_invoices": 1,
					},
				),
				(
					"1d-Shop_1-Invoice-ret0",
					{
						"company": company,
						"from_date": perf_parity.DATE_1D_FROM,
						"to_date": perf_parity.DATE_TO,
						"warehouse": shop1,
						"group_by": "Invoice",
						"include_returned_invoices": 0,
					},
				),
				(
					"1d-Shop_1-Invoice-ret0-page1",
					{
						"company": company,
						"from_date": perf_parity.DATE_1D_FROM,
						"to_date": perf_parity.DATE_TO,
						"warehouse": shop1,
						"group_by": "Invoice",
						"include_returned_invoices": 0,
						"invoice_page": 1,
					},
				),
				(
					"1d-Shop_1-Invoice-ret1",
					{
						"company": company,
						"from_date": perf_parity.DATE_1D_FROM,
						"to_date": perf_parity.DATE_TO,
						"warehouse": shop1,
						"group_by": "Invoice",
						"include_returned_invoices": 1,
					},
				),
				(
					"30d-Shop_1-Invoice-ret0",
					{
						"company": company,
						"from_date": perf_parity.DATE_30D_FROM,
						"to_date": perf_parity.DATE_TO,
						"warehouse": shop1,
						"group_by": "Invoice",
						"include_returned_invoices": 0,
					},
				),
				(
					"30d-Shop_1-Invoice-ret1",
					{
						"company": company,
						"from_date": perf_parity.DATE_30D_FROM,
						"to_date": perf_parity.DATE_TO,
						"warehouse": shop1,
						"group_by": "Invoice",
						"include_returned_invoices": 1,
					},
				),
			]
			multiline_rows = frappe.db.sql(
				"""
				SELECT `si`.`name`, `si`.`posting_date`,
					GROUP_CONCAT(`sii`.`name` ORDER BY `sii`.`idx` ASC) AS `idx_seq`,
					GROUP_CONCAT(`sii`.`name` ORDER BY `sii`.`name` ASC) AS `name_seq`
				FROM `tabSales Invoice` AS `si`
				INNER JOIN `tabSales Invoice Item` AS `sii` ON `sii`.`parent` = `si`.`name`
				WHERE `si`.`company` = %s AND `si`.`docstatus` = 1 AND `si`.`is_opening` != 'Yes'
					AND `si`.`is_return` = 0
					AND `si`.`posting_date` BETWEEN %s AND %s
					AND `sii`.`warehouse` = %s
				GROUP BY `si`.`name`, `si`.`posting_date`
				HAVING COUNT(*) > 1
				ORDER BY `si`.`posting_date` DESC, `si`.`name` DESC
				LIMIT 30
				""",
				(company, perf_parity.DATE_30D_FROM, perf_parity.DATE_TO, shop1),
				as_dict=True,
			)
			multiline = next((row for row in multiline_rows if row.get("idx_seq") != row.get("name_seq")), None)
			if multiline:
				multiline_day = str(multiline["posting_date"])
				gp_cases.append(
					(
						"scoped-Shop_1-Invoice-multiline-ret0",
						{
							"company": company,
							"from_date": multiline_day,
							"to_date": multiline_day,
							"warehouse": shop1,
							"sales_invoice": multiline["name"],
							"group_by": "Invoice",
							"include_returned_invoices": 0,
						},
					)
				)
			runtime_precision = perf_parity.capture_precision_settings(frappe)
			for label, filters in gp_cases:
				t0 = time.monotonic()
				is_paginated = filters.get("invoice_page") is not None
				oracle_filters = {k: v for k, v in filters.items() if k != "invoice_page"} if is_paginated else filters
				# Compare Oracle values in the same Frappe JSON wire form as the HTTP report response.
				upstream_cols, upstream_data, oracle_cache_hit = oracle_report_wire("Gross Profit", oracle_filters)
				candidate_report_name = (
					"Gross Profit"
					if filters.get("group_by") in {"Warehouse", "Invoice"} and "invoice_page" not in filters
					else "Fast Gross Profit"
				)
				rust_http = report_client().post_json(
					"/api/method/frappe.desk.query_report.run",
					{
						"report_name": candidate_report_name,
						"filters": filters,
						"ignore_prepared_report": 1,
						"are_default_filters": False,
					},
				)
				handled_by, fallback_reason = _extract_handler_and_reason(rust_http["headers"], rust_http.get("body"))
				diffs = []
				if rust_http["status_code"] != 200:
					diffs.append({"path": "http.status_code", "kind": "exact", "rust": rust_http["status_code"], "oracle": 200})
				else:
					msg = (rust_http.get("body") or {}).get("message") or {}
					if is_paginated:
						diffs.extend(
							diff_paginated_invoice_page(
								msg.get("columns") or [],
								msg.get("result") or [],
								upstream_cols,
								upstream_data,
								page_size=50,
							)
						)
					else:
						diffs.extend(
							perf_parity.compare_live_gross_profit_reports(
								msg.get("columns") or [],
								msg.get("result") or [],
								upstream_cols,
								upstream_data,
								runtime_precision,
							)
						)
				ok = len(diffs) == 0
				if not ok:
					report["passed"] = False
				report["cases"].append(
					{
						"section": "gp",
						"case": label,
						"handled_by": handled_by,
						"fallback_reason": fallback_reason,
						"oracle_cache_hit": oracle_cache_hit,
						"elapsed_ms": round((time.monotonic() - t0) * 1000, 1),
						"passed": ok,
						"diff_count": len(diffs),
						"diffs": diffs[:10],
					}
				)

		# 4. STOCK BALANCE DIFFERENTIAL
		if "sb" in sections:
			sb_cases = [
				(
					"1d-Shop_1-Stock_Balance",
					{
						"company": company,
						"from_date": perf_parity.DATE_1D_FROM,
						"to_date": perf_parity.DATE_TO,
						"warehouse": shop1,
					},
				),
				(
					"1d-company-wide-Stock_Balance",
					{
						"company": company,
						"from_date": perf_parity.DATE_1D_FROM,
						"to_date": perf_parity.DATE_TO,
					},
				),
			]
			for sb_case_name, sb_filters in sb_cases:
				t0 = time.monotonic()
				company_wide = sb_case_name == "1d-company-wide-Stock_Balance"
				sb_client = report_client()
				saved_timeout = sb_client.timeout
				if company_wide:
					sb_client.timeout = max(saved_timeout, 600.0)
				try:
					rust_http = sb_client.post_json(
						"/api/method/frappe.desk.query_report.run",
						{"report_name": "Stock Balance", "filters": sb_filters, "ignore_prepared_report": 1},
					)
				finally:
					sb_client.timeout = saved_timeout
				handled_by, fallback_reason = _extract_handler_and_reason(rust_http["headers"], rust_http.get("body"))
				diffs = []
				oracle_cache_hit = False
				if not (company_wide and handled_by == "fallback" and fallback_reason):
					oracle_sb_cols, oracle_sb_rows, oracle_cache_hit = oracle_report_wire("Stock Balance", sb_filters)
					if rust_http["status_code"] != 200:
						diffs.append({"path": "http.status_code", "kind": "exact", "rust": rust_http["status_code"], "oracle": 200})
					else:
						msg = (rust_http.get("body") or {}).get("message") or {}
						diffs.extend(
							perf_parity.compare_stock_balance_rows(
								msg.get("columns") or [],
								msg.get("result") or [],
								oracle_sb_cols or [],
								oracle_sb_rows or [],
							)
						)
						diffs.extend(
							perf_parity.compare_tree(
								{"columns": msg.get("columns") or [], "result": msg.get("result") or []},
								{"columns": oracle_sb_cols or [], "result": oracle_sb_rows or []},
								"sb",
							)
						)
				ok = len(diffs) == 0
				if not ok:
					report["passed"] = False
				report["cases"].append(
					{
						"section": "sb",
						"case": sb_case_name,
						"handled_by": handled_by,
						"fallback_reason": fallback_reason,
						"oracle_cache_hit": oracle_cache_hit,
						"elapsed_ms": round((time.monotonic() - t0) * 1000, 1),
						"passed": ok,
						"diff_count": len(diffs),
						"diffs": diffs[:10],
					}
				)

		# 4b. FINANCIAL STATEMENTS DIFFERENTIAL (P&L, Balance Sheet, Cash Flow — exact comparison)
		if "fs" in sections:
			import gc

			fs_cases = [
				(
					"pnl-1m-yearly-desk",
					"Profit and Loss Statement",
					{
						"company": company,
						"filter_based_on": "Date Range",
						"period_start_date": "2026-10-01",
						"period_end_date": "2026-10-31",
						"periodicity": "Yearly",
						"accumulated_values": 0,
						"include_default_book_entries": 1,
						"selected_view": "Report",
					},
					{
						"is_tree": 1,
						"parent_field": "parent_account",
						"js_filters": [{"fieldname": "company", "fieldtype": "Link", "options": "Company"}],
					},
				),
				(
					"pnl-1m-monthly",
					"Profit and Loss Statement",
					{
						"company": company,
						"filter_based_on": "Date Range",
						"period_start_date": "2026-10-01",
						"period_end_date": "2026-10-31",
						"periodicity": "Monthly",
						"accumulated_values": 0,
						"include_default_book_entries": 1,
						"selected_view": "Report",
					},
					{},
				),
				(
					"pnl-1y-yearly",
					"Profit and Loss Statement",
					{
						"company": company,
						"filter_based_on": "Fiscal Year",
						"from_fiscal_year": "2026",
						"to_fiscal_year": "2026",
						"periodicity": "Yearly",
						"accumulated_values": 0,
						"include_default_book_entries": 1,
						"selected_view": "Report",
					},
					{},
				),
				(
					"pnl-1y-monthly",
					"Profit and Loss Statement",
					{
						"company": company,
						"filter_based_on": "Fiscal Year",
						"from_fiscal_year": "2026",
						"to_fiscal_year": "2026",
						"periodicity": "Monthly",
						"accumulated_values": 0,
						"include_default_book_entries": 1,
						"selected_view": "Report",
					},
					{},
				),
				(
					"bs-1m-yearly",
					"Balance Sheet",
					{
						"company": company,
						"filter_based_on": "Date Range",
						"period_start_date": "2026-10-01",
						"period_end_date": "2026-10-31",
						"periodicity": "Yearly",
						"accumulated_values": 1,
						"include_default_book_entries": 1,
						"selected_view": "Report",
					},
					{},
				),
				(
					"bs-1y-yearly",
					"Balance Sheet",
					{
						"company": company,
						"filter_based_on": "Fiscal Year",
						"from_fiscal_year": "2026",
						"to_fiscal_year": "2026",
						"periodicity": "Yearly",
						"accumulated_values": 1,
						"include_default_book_entries": 1,
						"selected_view": "Report",
					},
					{},
				),
				(
					"cf-1m-yearly-openclose",
					"Cash Flow",
					{
						"company": company,
						"filter_based_on": "Date Range",
						"period_start_date": "2026-10-01",
						"period_end_date": "2026-10-31",
						"periodicity": "Yearly",
						"accumulated_values": 0,
						"include_default_book_entries": 1,
						"show_opening_and_closing_balance": 1,
					},
					{},
				),
				(
					"cf-1y-yearly",
					"Cash Flow",
					{
						"company": company,
						"filter_based_on": "Fiscal Year",
						"from_fiscal_year": "2026",
						"to_fiscal_year": "2026",
						"periodicity": "Yearly",
						"accumulated_values": 0,
						"include_default_book_entries": 1,
					},
					{},
				),
			]
			for fs_case_name, fs_report_name, fs_filters, extra_params in fs_cases:
				t0 = time.monotonic()
				fs_client = report_client()
				saved_timeout = fs_client.timeout
				fs_client.timeout = max(saved_timeout, 300.0)
				req_payload = {
					"report_name": fs_report_name,
					"filters": fs_filters,
					"ignore_prepared_report": 1,
					**extra_params,
				}
				try:
					rust_http = fs_client.post_json("/api/method/frappe.desk.query_report.run", req_payload)
				finally:
					fs_client.timeout = saved_timeout
				handled_by, fallback_reason = _extract_handler_and_reason(rust_http["headers"], rust_http.get("body"))
				diffs = []
				if rust_http["status_code"] != 200:
					diffs.append({"path": "http.status_code", "kind": "exact", "rust": rust_http["status_code"], "oracle": 200})
				else:
					with _disable_edge_bridge():
						raw_oracle = frappe.get_attr("frappe.desk.query_report.run")(
							fs_report_name,
							filters=dict(fs_filters),
							ignore_prepared_report=True,
							are_default_filters=False,
						)
					from frappe.utils.response import json_handler, orjson_dumps

					oracle_msg = json.loads(orjson_dumps(raw_oracle, default=json_handler))
					del raw_oracle
					gc.collect()
					rust_msg = (rust_http.get("body") or {}).get("message") or {}
					diffs.extend(diff_financial_statement_response(rust_msg, oracle_msg))
				ok = len(diffs) == 0
				if not ok:
					report["passed"] = False
				report["cases"].append(
					{
						"section": "fs",
						"case": fs_case_name,
						"handled_by": handled_by,
						"fallback_reason": fallback_reason,
						"oracle_cache_hit": False,
						"elapsed_ms": round((time.monotonic() - t0) * 1000, 1),
						"passed": ok,
						"diff_count": len(diffs),
						"diffs": diffs[:20],
					}
				)

		# 5. PERMISSIONS (Guest 403 / Bad-CSRF 400 checks over live HTTP)
		if "permissions" in sections:
			t0 = time.monotonic()
			guest_client = FrappeHttpClient(edge_url, site, timeout=args.timeout)
			guest_search = guest_client.get_json(
				"/api/method/khitmee_ops.api.search.search_items",
				query={"q": "KM", "warehouse": shop1, "price_list": args.price_list},
			)
			guest_sale = guest_client.post_json(
				"/api/method/khitmee_ops.api.vouchers.submit_sale",
				{"client_voucher_id": "guest-denied", "warehouse": shop1, "customer": "x", "price_list": args.price_list, "items": []},
			)
			diffs = []
			if guest_search["status_code"] != 403:
				diffs.append({"path": "guest.search_items.status", "rust": guest_search["status_code"], "expected": 403})
			if guest_sale["status_code"] not in (400, 403):
				diffs.append({"path": "guest.submit_sale.status", "rust": guest_sale["status_code"], "expected": "400|403"})
			ok = len(diffs) == 0
			if not ok:
				report["passed"] = False
			report["cases"].append(
				{
					"section": "permissions",
					"case": "guest_denied",
					"elapsed_ms": round((time.monotonic() - t0) * 1000, 1),
					"passed": ok,
					"diff_count": len(diffs),
					"diffs": diffs,
				}
			)

			# Authenticated POST with invalid CSRF token MUST return 400 (CSRFTokenError).
			# Use a fresh session so earlier requests in the run cannot mutate session state.
			t0 = time.monotonic()
			csrf_diffs: list[dict[str, Any]] = []
			if not args.admin_password and not edge_client.sid:
				csrf_diffs.append({"path": "bad_csrf.sid", "kind": "missing_authenticated_session"})
			else:
				bad_csrf_client = FrappeHttpClient(edge_url, site, timeout=args.timeout)
				if args.admin_password:
					bad_csrf_client.login(args.user, args.admin_password)
				else:
					bad_csrf_client.sid = edge_client.sid
				bad_csrf_client.csrf_token = "invalid-csrf-token-parity"
				bad_csrf_resp = bad_csrf_client.post_json(
					"/api/method/khitmee_ops.api.vouchers.submit_sale",
					{"client_voucher_id": "bad-csrf-denied", "warehouse": shop1, "customer": "x", "price_list": args.price_list, "items": []},
				)
				if bad_csrf_resp["status_code"] != 400:
					csrf_diffs.append(
						{
							"path": "bad_csrf.submit_sale.status",
							"rust": bad_csrf_resp["status_code"],
							"expected": 400,
							"exc_type": (bad_csrf_resp.get("body") or {}).get("exc_type")
							if isinstance(bad_csrf_resp.get("body"), dict)
							else None,
						}
					)
			csrf_ok = len(csrf_diffs) == 0
			if not csrf_ok:
				report["passed"] = False
			report["cases"].append(
				{
					"section": "permissions",
					"case": "bad_csrf_rejected",
					"elapsed_ms": round((time.monotonic() - t0) * 1000, 1),
					"passed": csrf_ok,
					"diff_count": len(csrf_diffs),
					"diffs": csrf_diffs,
				}
			)

	finally:
		frappe.db.rollback()
		frappe.destroy()

	for case in report["cases"]:
		case.setdefault("oracle_cache_hit", False)
		case["execution_claim"] = execution_claim(case)
		errors = handler_diffs(case, require_rust=args.require_rust_handled)
		if errors:
			case["diff_count"] += len(errors)
			case["diffs"].extend(errors)
			case["passed"] = False
			report["passed"] = False
	report["execution_claim_counts"] = dict(Counter(case["execution_claim"] for case in report["cases"]))
	# Fail-closed guard: every requested section MUST have executed at least 1 case
	missing_sections = validate_section_coverage(sections, report["cases"])
	if missing_sections:
		report["missing_sections"] = missing_sections
		report["passed"] = False

	if args.mode == "rollback":
		after_counts = perf_parity.capture_fresh_persisted_table_counts(site)
		persisted = perf_parity.compare_persisted_table_counts(before_counts, after_counts)
		report["persisted_write_check"] = persisted
		if not persisted["ok"]:
			report["passed"] = False

	report["total_elapsed_s"] = round(time.monotonic() - t_all, 3)
	_print_report(report)
	if args.json_out:
		out_path = Path(args.json_out)
		out_path.parent.mkdir(parents=True, exist_ok=True)
		out_path.write_text(json.dumps(report, indent=2, default=str) + "\n", encoding="utf-8")
	return 0 if report["passed"] else 1


def _print_report(report: dict[str, Any]) -> None:
	print(f"=== rust_oracle_diff ({report.get('mode')}) edge={report.get('edge_url')} elapsed={report.get('total_elapsed_s')}s ===")
	for case in report.get("cases") or []:
		status = "PASS" if case["passed"] else "FAIL"
		handler = case.get("handled_by", "-")
		reason = f" reason={case['fallback_reason']}" if case.get("fallback_reason") else ""
		print(f"  [{status}] {case['section']:11s} {case['case']:28s} handler={handler:8s} {case['elapsed_ms']:7.1f}ms diffs={case['diff_count']}{reason}")
		for diff in (case.get("diffs") or [])[:5]:
			print(f"         DIFF {json.dumps(diff, default=str)}")
	if report.get("missing_sections"):
		print(f"  MISSING_SECTIONS: {report['missing_sections']}")
	pw = report.get("persisted_write_check")
	if pw is not None:
		print(f"  PERSISTED_WRITES: ok={pw['ok']} persisted_writes={pw['persisted_writes']}")
	print("Execution claims:", json.dumps(report.get("execution_claim_counts", {}), sort_keys=True))
	print("VERDICT:", "PASS" if report.get("passed") else "FAIL")


def _read_perf_env() -> dict[str, str]:
	env_path = ROOT / "perf-suite/docker/.env"
	if not env_path.is_file():
		return {}
	out: dict[str, str] = {}
	for line in env_path.read_text(encoding="utf-8").splitlines():
		if "=" in line and not line.lstrip().startswith("#"):
			k, v = line.split("=", 1)
			out[k.strip()] = v.strip().strip("'\"")
	return out


def _to_wsl_path(path: Path) -> str:
	raw = str(path)
	if raw.startswith("/mnt/"):
		return raw
	text = str(path.resolve()).replace("\\", "/")
	if re.match(r"^[A-Za-z]:/", text):
		return f"/mnt/{text[0].lower()}/{text[3:]}"
	return text


def launch_in_sidecar(args: argparse.Namespace) -> int:
	"""Launch this script inside a disposable khitmee-perf sidecar container (never OOMs backend-1)."""
	env_entries = _read_perf_env()
	admin_pwd = args.admin_password or env_entries.get("ADMIN_PASSWORD", "")
	inner_args = [
		"--inside-container",
		"--edge-url",
		args.edge_url,
		"--parity-token",
		args.parity_token,
		"--mode",
		args.mode,
		"--site",
		args.site,
		"--price-list",
		args.price_list,
		"--seed",
		str(args.seed),
		"--sizes",
		args.sizes,
		"--transfer-lines",
		str(args.transfer_lines),
		"--gp-window",
		args.gp_window,
		"--report-session-mode",
		args.report_session_mode,
		"--user",
		args.user,
		"--timeout",
		str(args.timeout),
		"--sections",
		*args.sections,
	]
	if args.require_rust_handled:
		inner_args.append("--require-rust-handled")
	if args.allow_writes:
		inner_args.append("--allow-writes")

	repo_wsl = _to_wsl_path(ROOT)
	tools_mount = f"{repo_wsl}/tools:/opt/khitmee-tools:ro"
	extra_mounts: list[str] = []
	if args.json_out:
		out_path = Path(args.json_out).expanduser().resolve()
		out_path.parent.mkdir(parents=True, exist_ok=True)
		extra_mounts.extend(["-v", f"{_to_wsl_path(out_path.parent)}:/opt/khitmee-out:rw"])
		inner_args.extend(["--json-out", f"/opt/khitmee-out/{out_path.name}"])

	if args.oracle_cache_dir:
		import perf_parity

		try:
			host_cache = perf_parity.prepare_sidecar_oracle_cache_dir(args.oracle_cache_dir)
			container_cache = "/tmp/khitmee-oracle-cache"
			extra_mounts.extend(["-v", f"{_to_wsl_path(Path(host_cache))}:{container_cache}"])
			inner_args.extend(["--oracle-cache-dir", container_cache])
			if args.oracle_manifest:
				manifest_dir, manifest_name = perf_parity.prepare_sidecar_oracle_manifest_dir(
					args.oracle_manifest,
					args.oracle_cache_dir,
				)
				container_manifest_dir = "/tmp/khitmee-oracle-manifest"
				extra_mounts.extend(["-v", f"{_to_wsl_path(Path(manifest_dir))}:{container_manifest_dir}"])
				inner_args.extend(["--oracle-manifest", f"{container_manifest_dir}/{manifest_name}"])
			if args.oracle_manifest_sha256:
				inner_args.extend(["--oracle-manifest-sha256", args.oracle_manifest_sha256])
		except perf_parity.OracleCacheDriftError as exc:
			raise SystemExit(str(exc)) from exc

	backend_container = f"{PROJECT}-backend-1"

	sidecar_mem = "2048m" if "fs" in args.sections else "1536m"

	docker_cmd = [
		"docker",
		"run",
		"--rm",
		"-i",
		"--network",
		f"{PROJECT}_default",
		"--volumes-from",
		backend_container,
		"-v",
		tools_mount,
		*extra_mounts,
		"--memory",
		sidecar_mem,
		"--memory-swap",
		sidecar_mem,
		"-w",
		"/home/frappe/frappe-bench/sites",
		"-e",
		"PYTHONDONTWRITEBYTECODE=1",
		"-e",
		"PYTHONPATH=/home/frappe/frappe-bench/apps/khitmee_ops:/opt/khitmee-tools",
		"-e",
		f"KHITMEE_DIFF_ADMIN_PWD={admin_pwd}",
		"-e",
		f"KHITMEE_PARITY_TOKEN={args.parity_token}",
		"--entrypoint",
		"/home/frappe/frappe-bench/env/bin/python",
		"frappe/erpnext:v16.60.0",
		"/opt/khitmee-tools/rust_oracle_diff.py",
		*inner_args,
	]
	if os.name == "nt":
		cmd = ["wsl.exe", "-d", "KhitmeeERPNext", "--", *docker_cmd]
	else:
		cmd = docker_cmd
	proc = subprocess.run(cmd, check=False)
	return int(proc.returncode)


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
	parser = argparse.ArgumentParser(description="Paired Rust khitmee-edge vs ERPNext Oracle differential verifier")
	parser.add_argument("--edge-url", default=os.environ.get("KHITMEE_EDGE_URL") or DEFAULT_EDGE_URL)
	parser.add_argument(
		"--parity-token",
		default=os.environ.get("KHITMEE_PARITY_TOKEN") or DEFAULT_PARITY_TOKEN,
		help="Shared secret sent in X-Khitmee-Parity-Token for /internal/parity/*",
	)
	parser.add_argument("--mode", choices=("rollback", "live-http"), default="rollback")
	parser.add_argument("--allow-writes", action="store_true", help="Required for --mode live-http on disposable fixtures")
	parser.add_argument("--sections", nargs="+", choices=ALL_SECTIONS, default=list(DEFAULT_SECTIONS))
	parser.add_argument("--sizes", default="10,50,200", help="Comma-separated sale line counts (default: 10,50,200)")
	parser.add_argument("--transfer-lines", type=int, default=3, help="Direct transfer line count on the 200-item fixture (default: 3)")
	parser.add_argument("--gp-window", choices=("1d", "30d"), default="1d", help="Gross Profit window (default: 1d for ~10s fast loop)")
	parser.add_argument("--report-session-mode", choices=("reuse", "fresh-per-case"), default="reuse",
		help="Keep the production-like reused session by default. Fresh-per-case is an attribution control, not sustained-session evidence.")
	parser.add_argument("--site", default=DEFAULT_SITE)
	parser.add_argument("--price-list", default="Standard Selling")
	parser.add_argument("--seed", type=int, default=42)
	parser.add_argument("--user", default="Administrator")
	parser.add_argument("--admin-password", default=os.environ.get("KHITMEE_DIFF_ADMIN_PWD", ""))
	parser.add_argument("--timeout", type=float, default=60.0)
	parser.add_argument("--require-rust-handled", action="store_true", help="Require native handling on every requested data case, including reports; permission-denial probes are not native parity claims")
	parser.add_argument("--json-out", default="")
	parser.add_argument(
		"--oracle-cache-dir",
		default=None,
		help="optional hash-pinned in-process GP/Stock Balance oracle cache directory (fails closed on DB/source/precision/manifest drift)",
	)
	parser.add_argument(
		"--oracle-manifest",
		default=None,
		help="optional external trust-root manifest path rooted outside --oracle-cache-dir",
	)
	parser.add_argument("--oracle-manifest-sha256", default=None, help="independently retained SHA-256 of the exact manifest bytes; enables pinned replay")
	parser.add_argument("--inside-container", action="store_true", help=argparse.SUPPRESS)
	args = parser.parse_args(argv)
	if not 1 <= args.transfer_lines <= 200:
		parser.error("--transfer-lines must be between 1 and 200")
	if args.oracle_manifest_sha256 and not args.oracle_manifest:
		parser.error("--oracle-manifest-sha256 requires --oracle-manifest")
	if args.oracle_manifest and not args.oracle_cache_dir:
		parser.error("--oracle-manifest requires --oracle-cache-dir")
	return args


def main(argv: list[str] | None = None) -> int:
	if os.environ.get("COMPOSE_PROJECT_NAME", PROJECT) == FORBIDDEN_PROJECT:
		raise SystemExit(f"Refusing to run against protected live project {FORBIDDEN_PROJECT}")
	args = parse_args(argv)
	assert_safe_url(args.edge_url, "edge")
	assert_safe_site(args.site)
	if args.mode == "live-http" and not args.allow_writes:
		raise SystemExit("--mode live-http requires explicit --allow-writes on a disposable restored fixture")
	if args.mode == "live-http" and args.oracle_cache_dir:
		raise SystemExit("--oracle-cache-dir cannot be combined with --mode live-http because committed writes change the oracle state")
	if args.inside_container:
		return run_inside_container(args)
	return launch_in_sidecar(args)


if __name__ == "__main__":
	sys.exit(main())
