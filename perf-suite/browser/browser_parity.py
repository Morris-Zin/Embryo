"""Verification kernel candidate pack for captured invoice behavior."""

from __future__ import annotations

import json
import os
from dataclasses import dataclass
from decimal import Decimal
from pathlib import Path
from typing import Any

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind
from verify.kernel.registry import Registry


def _unique_object(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
	obj = dict(pairs)
	if len(obj) != len(pairs):
		raise ValueError("duplicate key in invoice receipt")
	return obj


def _populated_string(value: Any) -> bool:
	return isinstance(value, str) and bool(value.strip())


def _finite_number(value: Any) -> bool:
	return type(value) is int or (isinstance(value, Decimal) and value.is_finite())


def _invoice_receipt(env_name: str) -> dict[str, Any]:
	path = Path(os.environ[env_name])
	receipt = json.loads(path.read_bytes(), parse_float=Decimal, object_pairs_hook=_unique_object)
	if not isinstance(receipt, dict) or type(receipt.get("schemaVersion")) is not int or receipt["schemaVersion"] != 1:
		raise ValueError(f"{env_name} must contain a version 1 browser receipt")
	invoice = receipt.get("invoice")
	if not isinstance(invoice, dict) or set(invoice) != {"rowOrder", "totalQty", "subtotal", "items", "displayedTerms"}:
		raise ValueError(f"{env_name} must contain a complete invoice")
	row_order = invoice["rowOrder"]
	if not isinstance(row_order, list) or not row_order or not all(map(_populated_string, row_order)):
		raise ValueError(f"{env_name} must contain a nonempty order of item codes")
	if not all(_populated_string(invoice[field]) for field in ("totalQty", "subtotal")):
		raise ValueError(f"{env_name} must contain the rendered quantity and subtotal")
	items = invoice["items"]
	if not isinstance(items, list) or len(items) != len(row_order):
		raise ValueError(f"{env_name} must contain a posted item for every rendered row")
	for code, item in zip(row_order, items, strict=True):
		if not (
			isinstance(item, dict)
			and set(item) == {"item_code", "qty", "rate", "uom"}
			and item["item_code"] == code
			and _finite_number(item["qty"])
			and _finite_number(item["rate"])
			and _populated_string(item["uom"])
		):
			raise ValueError(f"{env_name} has an invalid posted item at {code!r}")
	terms = invoice["displayedTerms"]
	if not isinstance(terms, dict) or set(terms) != {"rates", "amounts", "total"} or not _populated_string(terms["total"]):
		raise ValueError(f"{env_name} must contain complete posted display terms")
	for field in ("rates", "amounts"):
		values = terms[field]
		if not isinstance(values, list) or len(values) != len(items) or not all(map(_populated_string, values)):
			raise ValueError(f"{env_name} must contain a displayed {field} entry for every posted item")
	return invoice


@dataclass(frozen=True)
class InvoiceWorld:
	baseline: dict[str, Any]
	candidate: dict[str, Any]

	def reset(self) -> None:
		"""The law reads receipts without mutating them."""

	def snapshot(self) -> tuple[dict[str, Any], dict[str, Any]]:
		return self.baseline, self.candidate


def register(registry: Registry) -> None:
	world = InvoiceWorld(_invoice_receipt("WEB_BASE_EVIDENCE"), _invoice_receipt("WEB_CANDIDATE_EVIDENCE"))
	registry.register_world("browser.invoice_receipts", lambda: world)

	@registry.law(
		"browser.invoice_receipt_parity",
		LawKind.DIFFERENTIAL,
		world="browser.invoice_receipts",
		description="rendered invoice and ordered posting payload agree with the baseline browser replay",
	)
	def invoice_receipt_parity(ctx: LawContext) -> None:
		baseline, candidate = ctx.world.snapshot()
		for field in baseline:
			ctx.check_equal(candidate[field], baseline[field], f"invoice receipt changed {field}")
