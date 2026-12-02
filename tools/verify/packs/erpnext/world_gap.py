"""Gap-focused subclasses of the offline ERPNext model world.

The base :class:`ModelWorld` recomputes every stored summary row after every
operation.  That is useful for ledger laws, but it cannot express the fault-tree
failure mode in which a valuation-affecting mutation is not invalidated and a
previously stored row remains trusted.  ``GapModelWorld`` therefore keeps a
small hook-driven summary cache: an operation republishes only days its
invalidation marks dirty, while untouched days keep their previously stored
rows.

The model's dirty-range read is exposed in two forms:

* ``dirty_days()`` returns the day-level expansion of currently active dirty
  ranges.  A day disappears from this set once the model has republished that
  day at the current Oracle state.
* ``dirty_ranges()`` returns those expanded days as stable range-like records
  so laws do not depend on private model fields.

``SaleWithoutStockUpdate`` models an invoice with no linked delivery. When
there is no prior SLE for the pair, ERPNext's Gross Profit reads the current
Item rate (v16.60.0 gross_profit.py:917-943 and stock_ledger.py:2644-2661).
Khitmee replays the whole invoice as Set B, so editing the rate can change
historical report results while leaving the ledger and stored Set A intact.
"""

from __future__ import annotations

from dataclasses import dataclass
from datetime import date
from decimal import Decimal
from typing import Any

from verify.kernel.codec import register_dataclass
from verify.packs.erpnext.protocol import Cancel, Return, Sale
from verify.packs.erpnext.world_model import (
	ZERO,
	ModelWorld,
	_coerce_sale,
	_line_amount,
	_stock_qty,
)


@register_dataclass
@dataclass(frozen=True)
class SaleWithoutStockUpdate(Sale):
	"""A posted invoice that creates no stock entries or delivery links."""


@register_dataclass
@dataclass(frozen=True)
class ValuationMasterDataChange:
	"""Change the current fallback valuation rate for one item."""

	item_code: str
	valuation_rate: Decimal


class GapModelWorld(ModelWorld):
	"""``ModelWorld`` plus master-data valuation and hook-driven summary state."""

	def reset(self) -> None:
		super().reset()
		self._stored_summary_rows: tuple[dict[str, Any], ...] = ()
		self._valuation_dirty_days: set[str] = set()
		self._item_valuation_rates: dict[str, Decimal] = {}
		self._non_stock_updating_sales: set[str] = set()

	def snapshot(self) -> dict[str, Any]:
		data = super().snapshot()
		data.update(
			stored_summary_rows=self._stored_summary_rows,
			valuation_master_rates=dict(self._item_valuation_rates),
			active_dirty_days=frozenset(self._dirty_days),
		)
		return data

	def dirty_days(self) -> frozenset[str]:
		"""Return currently dirty days; this is the model's dirty-range read."""
		return frozenset(self._dirty_days)

	def dirty_ranges(self) -> tuple[dict[str, str], ...]:
		"""Return active dirty days as deterministic range-like records."""
		return tuple(
			{
				"company": self.company,
				"from_date": day,
				"to_date": day,
				"source_doctype": "Model Dirty Range",
				"source_docname": day,
			}
			for day in sorted(self._dirty_days)
		)

	def apply(self, op):
		if isinstance(op, ValuationMasterDataChange):
			return self._apply_valuation_master_data_change(op)
		invalidated = self._valuation_invalidations_for_op(op)
		if isinstance(op, SaleWithoutStockUpdate):
			sale = _coerce_sale(op)
			self._ensure_new_ref(sale.ref)
			self._non_stock_updating_sales.add(sale.ref)
			result = self._apply_sale(sale)
		else:
			result = super().apply(op)
		fresh_rows = self._summary_rows
		invalidated.update(self._valuation_dirty_days)
		invalidated.update(self._operation_dirty_days(op))
		self._republish_days(invalidated, fresh_rows)
		self._valuation_dirty_days.difference_update(invalidated)
		self._dirty_days = set(self._valuation_dirty_days)
		return result

	def _mark_valuation_dirty(self, posting) -> None:
		"""Mark known profit days at or after a valuation-changing voucher day."""
		receipt_day = posting.date().isoformat()
		for voucher in self._vouchers.values():
			if voucher.kind not in {"sale", "return"} or voucher.ref in self._cancelled:
				continue
			day = voucher.posting.date().isoformat()
			if day >= receipt_day:
				self._valuation_dirty_days.add(day)
		self._dirty_days = set(self._valuation_dirty_days)

	def _valuation_invalidations_for_op(self, op) -> set[str]:
		"""Conservatively invalidate existing profit days downstream of a stock mutation."""
		if isinstance(op, SaleWithoutStockUpdate):
			return set()
		posting = getattr(op, "posting", None)
		if isinstance(op, Cancel):
			if op.ref in self._non_stock_updating_sales:
				return set()
			voucher = self._vouchers.get(op.ref)
			posting = voucher.posting if voucher is not None else None
		if posting is None:
			return set()
		mutation_day = posting.date().isoformat()
		return {
			voucher.posting.date().isoformat()
			for voucher in self._vouchers.values()
			if voucher.kind in {"sale", "return"}
			and voucher.ref not in self._cancelled
			and voucher.posting.date().isoformat() >= mutation_day
		}

	def _operation_dirty_days(self, op) -> set[str]:
		"""Invoice-hook invalidations for sales, linked returns and cancels."""
		if isinstance(op, Sale):
			return {op.posting.date().isoformat()}
		if isinstance(op, Return):
			days = {op.posting.date().isoformat()}
			original = self._vouchers.get(op.against_ref)
			if original is not None:
				days.add(original.posting.date().isoformat())
			return days
		if isinstance(op, Cancel):
			voucher = self._vouchers.get(op.ref)
			if voucher is None:
				return set()
			days = {voucher.posting.date().isoformat()}
			if voucher.kind == "return" and voucher.against_ref:
				original = self._vouchers.get(voucher.against_ref)
				if original is not None:
					days.add(original.posting.date().isoformat())
			return days
		return set()

	def _republish_days(self, days: set[str], fresh_rows: tuple[dict[str, Any], ...]) -> None:
		"""Publish freshly computed rows only for invalidated days."""
		if not days:
			self._summary_rows = self._stored_summary_rows
			return
		kept = [dict(row) for row in self._stored_summary_rows if row["posting_date"] not in days]
		rebuilt = [dict(row) for row in fresh_rows if row["posting_date"] in days]
		merged = sorted((*kept, *rebuilt), key=lambda row: (row["posting_date"], row["warehouse"]))
		self._stored_summary_rows = tuple(merged)
		self._summary_rows = self._stored_summary_rows

	def _apply_valuation_master_data_change(self, op: ValuationMasterDataChange) -> str:
		if not isinstance(op.item_code, str) or not op.item_code:
			raise ValueError("valuation master-data change needs a non-empty item_code")
		if not isinstance(op.valuation_rate, Decimal) or op.valuation_rate < ZERO:
			raise ValueError("valuation master-data rate must be a non-negative Decimal")
		self._item_valuation_rates[op.item_code] = op.valuation_rate
		return f"valuation-master:{op.item_code}"

	def _process_sale(self, voucher, states, gl_entries, stock_entries, line_costs) -> None:
		if voucher.ref not in self._non_stock_updating_sales:
			super()._process_sale(voucher, states, gl_entries, stock_entries, line_costs)
			return
		# The modeled ledger uses moving average. A missing cost key means
		# there was no prior SLE, so the report can fall back to Item.
		for index, line in enumerate(voucher.lines):
			state = states.get((line.item_code, voucher.warehouse))
			if state is not None:
				line_costs[(voucher.ref, index)] = self._cost_amount(_stock_qty(line), state["rate"])
		amount = sum((_line_amount(line) for line in voucher.lines), ZERO)
		gl_entries.extend(self._sale_gl_entries(voucher, amount, ZERO)[:2])

	def _classify_invoice(self, rows, linked_originals):
		is_set_a, reason = super()._classify_invoice(rows, linked_originals)
		if is_set_a and rows[0]["sales_invoice"] in self._non_stock_updating_sales:
			return False, "non_update_stock"
		return is_set_a, reason

	def _contributions_in_scope(self, filters):
		rows = []
		for row in super()._contributions_in_scope(filters):
			invoice = row["sales_invoice"]
			if invoice in self._non_stock_updating_sales:
				index = int(row["item_row"].rsplit(":", 1)[1])
				if (invoice, index) not in self._line_costs:
					line = self._vouchers[invoice].lines[index]
					rate = self._item_valuation_rates.get(line.item_code, ZERO)
					row = {**row, "buying_amount": self._cost_amount(row["qty"], rate)}
			rows.append(row)
		return tuple(rows)


class DoubledSellingWorld(GapModelWorld):
	"""Shared report formatting doubles selling amounts in query and model oracle."""

	def _format_groups(self, groups, filters):
		doubled = {key: {**group, "base_amount": 2 * group["base_amount"]} for key, group in groups.items()}
		return super()._format_groups(doubled, filters)


class DoubledSaleConsiderationWorld(GapModelWorld):
	"""Double sale receivables and income without upsetting journal balance."""

	def _sale_gl_entries(self, voucher, amount, cost):
		return super()._sale_gl_entries(voucher, amount * 2, cost)


class OmitsBreakEvenWarehouseWorld(GapModelWorld):
	"""Shared report formatting hides the activity of break-even warehouses."""

	def _format_groups(self, groups, filters):
		rows = super()._format_groups(groups, filters)
		if filters.group_by != "Warehouse":
			return rows
		return tuple(row for row in rows if row["warehouse"] == "Total" or row["gross_profit"] != 0)


class SwappedWarehouseBuyingWorld(GapModelWorld):
	"""Shared formatting interchanges warehouse costs while retaining their total."""

	def _format_groups(self, groups, filters):
		if filters.group_by == "Warehouse" and len(groups) == 2:
			left, right = groups
			groups = {
				left: {**groups[left], "buying_amount": groups[right]["buying_amount"]},
				right: {**groups[right], "buying_amount": groups[left]["buying_amount"]},
			}
		return super()._format_groups(groups, filters)


class IgnoresValuationDirtyWorld(GapModelWorld):
	"""Defective world: valuation-affecting mutations record no dirty range."""

	def _valuation_invalidations_for_op(self, op) -> set[str]:
		return set()

	def _mark_valuation_dirty(self, posting) -> None:
		return None


@register_dataclass
@dataclass(frozen=True)
class InvoiceSpec:
	"""One invoice family in the offline pagination model."""

	phase: int
	posting_date: date
	posting_time: int
	name: str
	row_count: int


class InvoicePaginationWorld:
	"""Offline model of the invoice keyset scan and page slicer.

	The ordering mirrors ``invoice_batches._invoice_keys``: return phase 1
	before phase 0, posting day descending, posting time descending inside one
	day, and binary invoice name ascending as the tie-break.  Rows are stable
	identifiers derived from the invoice name and family row number; ``Total``
	is the terminal pseudo-row emitted by the real page reader.
	"""

	def reset(self) -> None:
		return None

	def snapshot(self) -> None:
		return None

	def expected_rows(self, invoices: tuple[InvoiceSpec, ...]) -> tuple[str, ...]:
		"""Flatten the stated order directly, independently of key batching."""
		rows = []
		for invoice in self._ordered_invoices(invoices):
			rows.extend(self._family_rows(invoice))
		rows.append("Total")
		return tuple(rows)

	def read_invoice_pages(
		self,
		invoices: tuple[InvoiceSpec, ...],
		*,
		page_size: int,
		key_batch_size: int,
	) -> tuple[tuple[str, ...], ...]:
		"""Read every page needed through the terminal Total row."""
		if page_size < 1 or key_batch_size < 1:
			raise ValueError("page and key batch sizes must be positive")
		keys = self._invoice_keys(invoices, key_batch_size)
		total_rows = sum(invoice.row_count for invoice in keys)
		last_page = total_rows // page_size + 1
		return tuple(self._read_invoice_page(keys, page, page_size) for page in range(1, last_page + 1))

	def _ordered_invoices(self, invoices: tuple[InvoiceSpec, ...]) -> tuple[InvoiceSpec, ...]:
		validated = self._validate_invoices(invoices)
		return tuple(sorted(validated, key=self._sort_key))

	def _validate_invoices(self, invoices: tuple[InvoiceSpec, ...]) -> tuple[InvoiceSpec, ...]:
		items = tuple(invoices)
		names = [invoice.name for invoice in items]
		if len(names) != len(set(names)):
			raise ValueError("invoice names must be unique in the pagination model")
		for invoice in items:
			if invoice.phase not in (0, 1):
				raise ValueError("invoice phase must be 0 or 1")
			if not isinstance(invoice.posting_date, date):
				raise ValueError("invoice posting_date must be a date")
			if not 0 <= invoice.posting_time < 24 * 60 * 60:
				raise ValueError("invoice posting_time must be seconds after midnight")
			if not invoice.name:
				raise ValueError("invoice name must be non-empty")
			if invoice.row_count < 1:
				raise ValueError("invoice families must contain at least one row")
		return items

	def _sort_key(self, invoice: InvoiceSpec):
		phase_order = 0 if invoice.phase == 1 else 1
		return (phase_order, -invoice.posting_date.toordinal(), -invoice.posting_time, invoice.name)

	def _daily_sort_key(self, invoice: InvoiceSpec):
		return (-invoice.posting_time, invoice.name)

	def _after_cursor(self, invoice: InvoiceSpec, cursor: InvoiceSpec) -> bool:
		return invoice.posting_time < cursor.posting_time or (
			invoice.posting_time == cursor.posting_time and invoice.name > cursor.name
		)

	def _invoice_keys(self, invoices: tuple[InvoiceSpec, ...], batch_size: int) -> tuple[InvoiceSpec, ...]:
		"""Read keys in bounded keyset batches for one static invoice set."""
		validated = self._validate_invoices(invoices)
		ordered = []
		for phase in (1, 0):
			days = sorted({invoice.posting_date for invoice in validated if invoice.phase == phase}, reverse=True)
			for day in days:
				daily = sorted(
					(invoice for invoice in validated if invoice.phase == phase and invoice.posting_date == day),
					key=self._daily_sort_key,
				)
				cursor = None
				while True:
					candidates = [
						invoice for invoice in daily if cursor is None or self._after_cursor(invoice, cursor)
					]
					batch = candidates[:batch_size]
					if not batch:
						break
					ordered.extend(batch)
					if len(batch) < batch_size:
						break
					cursor = batch[-1]
		return tuple(ordered)

	def _family_rows(self, invoice: InvoiceSpec) -> tuple[str, ...]:
		return tuple(f"{invoice.name}#{row}" for row in range(invoice.row_count))

	def _read_invoice_page(
		self,
		keys: tuple[InvoiceSpec, ...],
		page: int,
		page_size: int,
	) -> tuple[str, ...]:
		"""Slice family rows with the same skip/front-trim shape as the real reader."""
		skip = (page - 1) * page_size
		selected = []
		remaining = page_size
		front_trim = 0
		for invoice in keys:
			row_count = invoice.row_count
			if skip >= row_count:
				skip -= row_count
				continue
			if not selected:
				front_trim = skip
			selected.append(invoice)
			remaining -= row_count - skip
			skip = 0
			if remaining <= 0:
				break

		flattened = []
		for invoice in selected:
			flattened.extend(self._family_rows(invoice))
		front = min(front_trim, len(flattened))
		rows = tuple(flattened[front : front + page_size])
		if remaining > 0 and skip == 0:
			rows = (*rows, "Total")
		return rows


class OffsetSkipsTiesPaginationWorld(InvoicePaginationWorld):
	"""Defective world: offset-style cursor advancement skips same-time ties."""

	def _after_cursor(self, invoice: InvoiceSpec, cursor: InvoiceSpec) -> bool:
		return invoice.posting_time < cursor.posting_time


__all__ = [
	"GapModelWorld",
	"IgnoresValuationDirtyWorld",
	"InvoicePaginationWorld",
	"InvoiceSpec",
	"OffsetSkipsTiesPaginationWorld",
	"SaleWithoutStockUpdate",
	"ValuationMasterDataChange",
]
