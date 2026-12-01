"""World protocol for the ERPNext/Khitmee pack (ADR 0011 increment 3).

Laws talk to the system only through `ErpWorld`. `ModelWorld` (offline reference)
and `BenchWorld` (live Frappe site) both implement it. Stdlib only; never import
Frappe here. Money and quantities are `Decimal`.
"""

from __future__ import annotations

from dataclasses import dataclass, field
from datetime import datetime
from decimal import Decimal
from typing import Any, Protocol, runtime_checkable

from verify.kernel.codec import register_dataclass


@register_dataclass
@register_dataclass
@dataclass(frozen=True)
class SaleLine:
	item_code: str
	qty: Decimal
	rate: Decimal
	uom: str = "Nos"
	conversion_factor: Decimal = Decimal(1)
	discount_amount: Decimal = Decimal(0)


@dataclass(frozen=True)
class Sale:
	ref: str
	warehouse: str
	posting: datetime
	lines: tuple[SaleLine, ...]


@register_dataclass
@dataclass(frozen=True)
class Return:
	ref: str
	against_ref: str
	posting: datetime
	lines: tuple[SaleLine, ...]  # positive quantities being returned


@register_dataclass
@dataclass(frozen=True)
class Cancel:
	ref: str


@register_dataclass
@dataclass(frozen=True)
class Receipt:
	"""Stock receipt at a (possibly new) valuation rate; changes moving average."""

	ref: str
	warehouse: str
	posting: datetime
	item_code: str
	qty: Decimal
	rate: Decimal


Operation = Sale | Return | Cancel | Receipt


@register_dataclass
@dataclass(frozen=True)
class GLEntry:
	voucher_ref: str
	account: str
	debit: Decimal
	credit: Decimal
	posting: datetime
	is_cancelled: bool = False


@register_dataclass
@dataclass(frozen=True)
class StockEntry:
	voucher_ref: str
	item_code: str
	warehouse: str
	actual_qty: Decimal
	stock_value_difference: Decimal
	posting: datetime
	is_cancelled: bool = False


@register_dataclass
@dataclass(frozen=True)
class ProfitFilters:
	company: str
	from_date: str
	to_date: str
	warehouse: str | None = None
	group_by: str = "Invoice"
	user: str = "Administrator"
	extra: tuple[tuple[str, Any], ...] = field(default_factory=tuple)


@runtime_checkable
class ErpWorld(Protocol):
	company: str

	def reset(self) -> None: ...

	def snapshot(self) -> Any: ...

	def apply(self, op: Operation) -> str:
		"""Apply one operation; returns the system's document name for it."""
		...

	def gl_entries(self) -> tuple[GLEntry, ...]: ...

	def stock_entries(self) -> tuple[StockEntry, ...]: ...

	def stock_on_hand(self, item_code: str, warehouse: str) -> Decimal: ...

	def stock_account_balance(self, warehouse: str) -> Decimal: ...

	def summary_rows(self, from_date: str, to_date: str) -> tuple[dict[str, Any], ...]:
		"""Stored Daily Profit Summary rows (Clean Set A contributions only)."""
		...

	def clean_set_a_contributions(self, from_date: str, to_date: str) -> tuple[dict[str, Any], ...]:
		"""The same Clean Set A contributions computed directly from invoices."""
		...

	def profit_query(self, filters: ProfitFilters) -> tuple[dict[str, Any], ...]:
		"""The complete Khitmee profit query (summary + Set B replay + dirty days)."""
		...

	def oracle_profit(self, filters: ProfitFilters) -> tuple[dict[str, Any], ...]:
		"""Unmodified ERPNext Gross Profit for the same filters, user and precision."""
		...
