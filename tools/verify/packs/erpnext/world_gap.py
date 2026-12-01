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

``ValuationMasterDataChange`` models the mutable item valuation/standard-rate
metadata that ERPNext uses when stock-ledger valuation detail is unavailable.
In this model that fallback is used for an issue whose moving-average rate is
zero; because the Oracle is recomputed under current master data, mutating the
rate can change historical profit rows.
"""

from __future__ import annotations

from dataclasses import dataclass
from decimal import Decimal
from typing import Any

from verify.kernel.codec import register_dataclass
from verify.packs.erpnext.protocol import Cancel, Return, Sale, SaleLine
from verify.packs.erpnext.world_model import ModelWorld, ZERO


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
		self._master_dirty_days: set[str] = set()
		self._item_valuation_rates: dict[str, Decimal] = {}
		self._sync_dirty_days()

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
		result = super().apply(op)
		fresh_rows = self._summary_rows
		invalidated.update(self._valuation_dirty_days)
		invalidated.update(self._operation_dirty_days(op))
		self._republish_days(invalidated, fresh_rows)
		self._valuation_dirty_days.difference_update(invalidated)
		self._master_dirty_days.difference_update(invalidated)
		self._sync_dirty_days()
		return result

	def _sync_dirty_days(self) -> None:
		self._dirty_days = set(self._valuation_dirty_days) | set(self._master_dirty_days)

	def _mark_valuation_dirty(self, posting) -> None:
		"""Mark known profit days at or after a valuation-changing voucher day."""
		receipt_day = posting.date().isoformat()
		for voucher in self._vouchers.values():
			if voucher.kind not in {"sale", "return"} or voucher.ref in self._cancelled:
				continue
			day = voucher.posting.date().isoformat()
			if day >= receipt_day:
				self._valuation_dirty_days.add(day)
		self._sync_dirty_days()

	def _mark_master_dirty(self, days: set[str]) -> None:
		"""Invalidate days affected by mutable valuation master data."""
		self._master_dirty_days.update(days)
		self._sync_dirty_days()

	def _valuation_invalidations_for_op(self, op) -> set[str]:
		"""Conservatively invalidate existing profit days downstream of a stock mutation."""
		posting = getattr(op, "posting", None)
		if isinstance(op, Cancel):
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
		self._rebuild()
		affected = {
			voucher.posting.date().isoformat()
			for voucher in self._vouchers.values()
			if voucher.kind in {"sale", "return"}
			and voucher.ref not in self._cancelled
			and any(line.item_code == op.item_code for line in voucher.lines)
		}
		self._mark_master_dirty(affected)
		# Master-data invalidation is asynchronous in the real design.  Until the
		# dirty range is processed, the stored cache keeps its pre-mutation rows.
		self._summary_rows = self._stored_summary_rows
		return f"valuation-master:{op.item_code}"

	def _process_sale(self, voucher, states, gl_entries, stock_entries, line_costs) -> None:
		"""Process a sale, using current item master data as the zero-rate fallback."""
		total_amount = ZERO
		total_stock_cost = ZERO
		total_gl_cost = ZERO
		for index, line in enumerate(voucher.lines):
			state = self._state_for(states, line.item_code, voucher.warehouse)
			qty = line.qty * line.conversion_factor
			if state["rate"] == ZERO:
				cost = self._cost_amount(qty, self._item_valuation_rates.get(line.item_code, ZERO))
			else:
				cost = self._issue_cost(state, qty)
			state["qty"] -= qty
			state["value"] -= cost
			line_costs[(voucher.ref, index)] = cost
			total_amount += line.qty * line.rate - line.discount_amount
			total_stock_cost += cost
			total_gl_cost += self._gl_cost_amount(cost)
			stock_entries.append(self._make_stock_entry(voucher, line.item_code, -qty, -cost))
		gl_entries.extend(self._sale_gl_entries(voucher, total_amount, total_gl_cost))


class IgnoresValuationDirtyWorld(GapModelWorld):
	"""Defective world: valuation-affecting mutations record no dirty range."""

	def _valuation_invalidations_for_op(self, op) -> set[str]:
		return set()

	def _mark_valuation_dirty(self, posting) -> None:
		return None

	def _mark_master_dirty(self, days: set[str]) -> None:
		return None


__all__ = [
	"GapModelWorld",
	"IgnoresValuationDirtyWorld",
	"ValuationMasterDataChange",
]
