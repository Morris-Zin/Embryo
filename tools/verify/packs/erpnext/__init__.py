"""ERPNext/Khitmee domain pack (ADR 0011 increment 3). See CONTRACT.md."""

import os
from importlib.util import find_spec

from verify.kernel.registry import Registry
from verify.packs.erpnext import laws as _laws
from verify.packs.erpnext.world_gap import (
	DoubledSaleConsiderationWorld,
	DoubledSellingWorld,
	GapModelWorld,
	IgnoresValuationDirtyWorld,
	InvoicePaginationWorld,
	OffsetSkipsTiesPaginationWorld,
	OmitsBreakEvenWarehouseWorld,
	SwappedWarehouseBuyingWorld,
)
from verify.packs.erpnext.world_ledger_faults import MissingReceiptStockWorld, MissingSaleGLWorld
from verify.packs.erpnext.world_model import (
	FloatValuationWorld,
	StockLeakOnReturnWorld,
	SummaryCountsSetBWorld,
	UnbalancedGLWorld,
)


def register(registry: Registry) -> None:
	"""Register the ERPNext worlds and discover the pack's laws."""
	registry.register_world("erpnext.model", GapModelWorld)
	registry.register_world("erpnext.model.doubles_sale_consideration", DoubledSaleConsiderationWorld)
	registry.register_world("erpnext.model.doubles_selling", DoubledSellingWorld)
	registry.register_world("erpnext.model.omits_break_even_warehouse", OmitsBreakEvenWarehouseWorld)
	registry.register_world("erpnext.model.swapped_warehouse_buying", SwappedWarehouseBuyingWorld)
	registry.register_world("erpnext.model.ignores_valuation_dirty", IgnoresValuationDirtyWorld)
	registry.register_world("erpnext.model.invoice_pagination", InvoicePaginationWorld)
	registry.register_world("erpnext.model.offset_pagination_skips_ties", OffsetSkipsTiesPaginationWorld)
	registry.register_world("erpnext.model.unbalanced_gl", UnbalancedGLWorld)
	registry.register_world("erpnext.model.stock_leak_on_return", StockLeakOnReturnWorld)
	registry.register_world("erpnext.model.summary_counts_set_b", SummaryCountsSetBWorld)
	registry.register_world("erpnext.model.float_valuation", FloatValuationWorld)
	registry.register_world("erpnext.model.missing_sale_gl", MissingSaleGLWorld)
	registry.register_world("erpnext.model.missing_receipt_stock", MissingReceiptStockWorld)
	if os.environ.get("KHITMEE_VERIFY_BENCH_SITE") and find_spec("frappe") is not None:
		from verify.packs.erpnext.world_bench import BenchWorld

		registry.register_world("erpnext.bench", BenchWorld)
	_laws.register(registry)
