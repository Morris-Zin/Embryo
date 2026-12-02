"""Canary worlds with incomplete ledger observations."""

from decimal import Decimal

from verify.packs.erpnext.world_gap import GapModelWorld


class MissingSaleGLWorld(GapModelWorld):
	"""Sales succeed, but the GL observation omits all rows for those sales."""

	def gl_entries(self):
		sales = {ref for ref, voucher in self._vouchers.items() if voucher.kind == "sale"}
		return tuple(entry for entry in super().gl_entries() if entry.voucher_ref not in sales)


class MissingReceiptStockWorld(GapModelWorld):
	"""Three views share an incomplete stock ledger that omits receipts."""

	def stock_entries(self):
		receipts = {ref for ref, voucher in self._vouchers.items() if voucher.kind == "receipt"}
		return tuple(entry for entry in super().stock_entries() if entry.voucher_ref not in receipts)

	def stock_on_hand(self, item_code: str, warehouse: str) -> Decimal:
		return sum(
			(
				entry.actual_qty
				for entry in self.stock_entries()
				if not entry.is_cancelled and (entry.item_code, entry.warehouse) == (item_code, warehouse)
			),
			Decimal(0),
		)

	def stock_account_balance(self, warehouse: str) -> Decimal:
		return sum(
			(
				entry.stock_value_difference
				for entry in self.stock_entries()
				if not entry.is_cancelled and entry.warehouse == warehouse
			),
			Decimal(0),
		)
