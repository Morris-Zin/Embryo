"""Real-function adapters and defective variants for ERPNext fault-tree gap laws."""

from __future__ import annotations

import hashlib
import importlib
import json
import sys
from decimal import ROUND_FLOOR, ROUND_HALF_EVEN, ROUND_HALF_UP, Decimal
from pathlib import Path

APP_DIR = Path(__file__).resolve().parents[4] / "apps" / "khitmee_ops"
LEGACY_ROUNDING = "Banker's Rounding (legacy)"
BANKERS_ROUNDING = "Banker's Rounding"
COMMERCIAL_ROUNDING = "Commercial Rounding"
_NUMERIC_ITEM_FIELDS = {
	"conversion_factor",
	"discount_amount",
	"discount_percentage",
	"margin_rate_or_amount",
	"price_list_rate",
	"qty",
	"rate",
}


def _load_khitmee(module_name):
	app_dir = str(APP_DIR)
	if app_dir not in sys.path:
		sys.path.insert(0, app_dir)
	return importlib.import_module(module_name)


class _StatelessWorld:
	def reset(self) -> None:
		return None

	def snapshot(self):
		return None


def _decimal_text(value) -> str:
	number = value if isinstance(value, Decimal) else Decimal(str(value))
	if number == 0:
		number = abs(number)
	return format(number.normalize(), "f")


def _canonical_item_exact(item) -> dict:
	canonical = {}
	for key, value in sorted((item or {}).items()):
		if value is None:
			canonical[key] = None
		elif key in _NUMERIC_ITEM_FIELDS:
			canonical[key] = _decimal_text(value)
		elif isinstance(value, str):
			canonical[key] = value.strip()
		else:
			canonical[key] = value
	return canonical


def ideal_sale_fingerprint(**parts) -> str:
	"""Exact canonical sale fingerprint used as the reference for defective variants."""
	canonical = {}
	for key, value in sorted(parts.items()):
		if key == "items":
			canonical[key] = [_canonical_item_exact(item) for item in (value or [])]
		elif value is None:
			canonical[key] = None
		elif isinstance(value, str):
			canonical[key] = value.strip()
		else:
			canonical[key] = value
	serialized = json.dumps(canonical, sort_keys=True, separators=(",", ":"))
	return hashlib.sha256(serialized.encode("utf-8")).hexdigest()


class IdealSaleFingerprintWorld(_StatelessWorld):
	def fingerprint(self, **parts) -> str:
		return ideal_sale_fingerprint(**parts)


class RealSaleFingerprintWorld(_StatelessWorld):
	def fingerprint(self, **parts) -> str:
		payloads = _load_khitmee("khitmee_ops.api.payloads")
		return payloads.request_fingerprint(**parts)


class OverrideRateOmissionFingerprintWorld(_StatelessWorld):
	def fingerprint(self, **parts) -> str:
		parts = dict(parts)
		parts.pop("override_rate", None)
		return ideal_sale_fingerprint(**parts)


class SortedRowFloatQtyFingerprintWorld(_StatelessWorld):
	def fingerprint(self, **parts) -> str:
		parts = dict(parts)
		rows = []
		for item in parts.get("items") or []:
			row = _canonical_item_exact(item)
			row["qty"] = float(row["qty"])
			rows.append(row)
		rows.sort(key=lambda row: (str(row.get("item_code") or ""), str(row.get("uom") or ""), row["qty"]))
		parts["items"] = rows
		return ideal_sale_fingerprint(**parts)


def round_decimal_erpnext(value, precision: int, rounding_method: str = LEGACY_ROUNDING) -> Decimal:
	"""Round an exact Decimal once using ERPNext's rounding-method semantics."""
	precision = int(precision)
	number = value if isinstance(value, Decimal) else Decimal(str(value))
	quantum = Decimal(1).scaleb(-precision)
	if rounding_method == COMMERCIAL_ROUNDING:
		return number.quantize(quantum, rounding=ROUND_HALF_UP)
	if rounding_method == BANKERS_ROUNDING:
		return number.quantize(quantum, rounding=ROUND_HALF_EVEN)
	if rounding_method != LEGACY_ROUNDING:
		raise ValueError(f"unsupported ERPNext rounding method: {rounding_method!r}")

	scaled = number.scaleb(precision)
	floor = scaled.to_integral_value(rounding=ROUND_FLOOR)
	fraction = scaled - floor
	half = Decimal("0.5")
	if fraction < half:
		units = floor
	elif fraction > half:
		units = floor + 1
	elif precision == 0:
		units = floor if int(floor) % 2 == 0 else floor + 1
	else:
		units = floor + 1
	return units.scaleb(-precision)


def _ordered_groups(groups):
	return sorted(
		(groups or {}).values(),
		key=lambda group: (group.get("first_seen_key") or "9|9999-12-31|999999999999", str(group.get("group_id") or "")),
	)


def _gross_profit(base_amount, buying_amount):
	return base_amount + abs(buying_amount) if buying_amount < 0 else base_amount - buying_amount


def _format_exact_groups(groups, filters, *, currency_precision: int, rounding_method: str = LEGACY_ROUNDING) -> list[dict]:
	filters = filters or {}
	group_field = "warehouse" if filters.get("group_by") == "Warehouse" else "monthly"
	rows = []
	total_base = Decimal(0)
	total_buying = Decimal(0)
	for group in _ordered_groups(groups):
		base_amount = group["base_amount"]
		buying_amount = group["buying_amount"]
		selling = round_decimal_erpnext(base_amount, currency_precision, rounding_method)
		buying = round_decimal_erpnext(buying_amount, currency_precision, rounding_method)
		gross = round_decimal_erpnext(_gross_profit(base_amount, buying_amount), currency_precision, rounding_method)
		rows.append(
			{
				group_field: group["group_id"],
				"selling_amount": selling,
				"buying_amount": buying,
				"gross_profit": gross,
				"currency": filters.get("currency"),
			}
		)
		total_base += selling
		total_buying += buying
	total_gross = round_decimal_erpnext(
		_gross_profit(total_base, total_buying), currency_precision, rounding_method
	)
	rows.append(
		{
			group_field: "Total",
			"selling_amount": total_base,
			"buying_amount": total_buying,
			"gross_profit": total_gross,
			"currency": filters.get("currency"),
		}
	)
	return rows


class ExactProfitRoundingWorld(_StatelessWorld):
	def format_profit_groups(self, groups, filters, *, currency_precision: int, float_precision: int):
		return _format_exact_groups(groups, filters, currency_precision=currency_precision)


class RealProfitRoundingWorld(_StatelessWorld):
	def format_profit_groups(self, groups, filters, *, currency_precision: int, float_precision: int):
		query = _load_khitmee("khitmee_ops.profit_summary.query")
		return query.format_summary_groups(
			groups,
			filters,
			currency_precision=currency_precision,
			float_precision=float_precision,
		)


class FloatProfitRoundingWorld(_StatelessWorld):
	def format_profit_groups(self, groups, filters, *, currency_precision: int, float_precision: int):
		filters = filters or {}
		group_field = "warehouse" if filters.get("group_by") == "Warehouse" else "monthly"
		rows = []
		total_base = 0.0
		total_buying = 0.0
		for group in _ordered_groups(groups):
			base_amount = float(group["base_amount"])
			buying_amount = float(group["buying_amount"])
			gross_amount = float(_gross_profit(base_amount, buying_amount))
			selling = round(base_amount, currency_precision)
			buying = round(buying_amount, currency_precision)
			gross = round(gross_amount, currency_precision)
			rows.append(
				{
					group_field: group["group_id"],
					"selling_amount": selling,
					"buying_amount": buying,
					"gross_profit": gross,
					"currency": filters.get("currency"),
				}
			)
			total_base += selling
			total_buying += buying
		rows.append(
			{
				group_field: "Total",
				"selling_amount": total_base,
				"buying_amount": total_buying,
				"gross_profit": round(float(_gross_profit(total_base, total_buying)), currency_precision),
				"currency": filters.get("currency"),
			}
		)
		return rows
