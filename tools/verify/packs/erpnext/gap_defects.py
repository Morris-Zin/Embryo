"""Real-function adapters and defective variants for ERPNext fault-tree gap laws."""

from __future__ import annotations

import hashlib
import importlib
import json
import math
import sys
from decimal import MAX_PREC, ROUND_HALF_UP, Decimal, localcontext
from functools import partial
from pathlib import Path
from types import ModuleType
from unittest.mock import patch

APP_DIR = Path(__file__).resolve().parents[4] / "apps" / "khitmee_ops"
LEGACY_ROUNDING = "Banker's Rounding (legacy)"
BANKERS_ROUNDING = "Banker's Rounding"
COMMERCIAL_ROUNDING = "Commercial Rounding"
ROUNDING_METHODS = (LEGACY_ROUNDING, BANKERS_ROUNDING, COMMERCIAL_ROUNDING)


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


def _reference_sale_item(item, override_rate):
	row = {key: item[key] for key in ("item_code", "uom")}
	row["qty"] = _decimal_text(item["qty"])
	if override_rate:
		row["rate"] = _decimal_text(item["rate"]) if item.get("rate") is not None else None
	return row


def ideal_sale_fingerprint(**parts) -> str:
	"""Exact canonical sale fingerprint used as the reference for defective variants."""
	canonical = {}
	for key, value in sorted(parts.items()):
		if key == "items":
			canonical[key] = [_reference_sale_item(item, parts["override_rate"]) for item in (value or [])]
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
		return payloads.sale_fingerprint(**parts)


class TruncatedSaleFingerprintWorld(RealSaleFingerprintWorld):
	"""Defect: only the first two sale lines contribute to the fingerprint."""

	def fingerprint(self, **parts) -> str:
		parts["items"] = parts["items"][:2]
		return super().fingerprint(**parts)


class TailSortedSaleFingerprintWorld(RealSaleFingerprintWorld):
	"""Defect: preserve the first two lines and sort the remainder."""

	def fingerprint(self, **parts) -> str:
		items = parts["items"]
		tail = sorted(items[2:], key=lambda item: (item["item_code"], Decimal(item["qty"]), item["uom"]))
		parts["items"] = [*items[:2], *tail]
		return super().fingerprint(**parts)


class TwoLineSortedSaleFingerprintWorld(RealSaleFingerprintWorld):
	"""Defect: sort the items only in two-line baskets."""

	def fingerprint(self, **parts) -> str:
		items = parts["items"]
		if len(items) == 2:
			parts["items"] = sorted(items, key=lambda item: (item["item_code"], Decimal(item["qty"]), item["uom"]))
		return super().fingerprint(**parts)


class OverrideRateOmissionFingerprintWorld(_StatelessWorld):
	def fingerprint(self, **parts) -> str:
		parts = dict(parts)
		parts["override_rate"] = False
		return ideal_sale_fingerprint(**parts)


class SortedRowFloatQtyFingerprintWorld(_StatelessWorld):
	def fingerprint(self, **parts) -> str:
		parts = dict(parts)
		rows = []
		for item in parts.get("items") or []:
			row = _reference_sale_item(item, parts["override_rate"])
			row["qty"] = float(row["qty"])
			rows.append(row)
		rows.sort(key=lambda row: (str(row.get("item_code") or ""), str(row.get("uom") or ""), row["qty"]))
		parts["items"] = rows
		return ideal_sale_fingerprint(**parts)


def pinned_flt(value, precision: int | None = None, *, rounding_method: str | None = None) -> float:
	"""Numeric subset of Frappe v16.60.2 flt, for the offline report adapter."""
	number = float(value)
	if precision is None:
		return number
	method = rounding_method or LEGACY_ROUNDING
	if method == COMMERCIAL_ROUNDING:
		if not number:
			return 0.0
		ulp = math.ulp(number)
		if ulp >= 10.0**-precision / 4:
			with localcontext() as ctx:
				ctx.prec = MAX_PREC
				return float(Decimal(number).quantize(Decimal(1).scaleb(-precision), rounding=ROUND_HALF_UP))
		return round(number + math.copysign(ulp, number), precision)

	scale = 10**precision
	if method == LEGACY_ROUNDING:
		units = round(number * scale, 8)
		lower = math.floor(units)
		if precision and units - lower == 0.5:
			return (lower + 1) / scale
		return round(units) / scale
	if method == BANKERS_ROUNDING:
		units = round(abs(number) * scale, 12)
		if not units:
			return 0.0
		lower = math.floor(units)
		epsilon = 2 ** (math.log(units, 2) - 52)
		if epsilon < 0.5 and abs(units - (lower + 0.5)) < epsilon:
			units = lower + lower % 2
		return math.copysign(round(units) / scale, number)
	raise ValueError(f"unsupported ERPNext rounding method: {method!r}")


class RealProfitRoundingWorld(_StatelessWorld):
	_site_flt = staticmethod(pinned_flt)

	def format_profit_groups(self, groups, filters, *, currency_precision: int, float_precision: int, rounding_method: str):
		query = _load_khitmee("khitmee_ops.profit_summary.query")
		utils = ModuleType("frappe.utils")
		utils.flt = partial(self._site_flt, rounding_method=rounding_method)
		# The production formatter imports flt on demand from the active site.
		with patch.object(query, "frappe", ModuleType("frappe")), patch.dict(sys.modules, {"frappe.utils": utils}):
			return query.format_summary_groups(
				groups,
				filters,
				currency_precision=currency_precision,
				float_precision=float_precision,
			)


class FloatProfitRoundingWorld(RealProfitRoundingWorld):
	@staticmethod
	def _site_flt(value, precision=None, *, rounding_method=None):
		return float(value) if precision is None else round(float(value), precision)
