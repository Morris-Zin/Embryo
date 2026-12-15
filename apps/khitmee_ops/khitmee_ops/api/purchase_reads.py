from contextlib import contextmanager
from contextvars import ContextVar
from dataclasses import dataclass, field

import frappe
from frappe.utils import cint

from khitmee_ops.api.voucher_fastpath import native_status_links_absent, voucher_transaction_read_cache


_active_purchase = ContextVar("khitmee_purchase", default=None)
_CHILD_FIELDS = {
	("barcodes", "Item Barcode"): {"barcode", "barcode_type", "uom"},
	("uoms", "UOM Conversion Detail"): {"uom", "conversion_factor"},
}
_CHILD_COLUMNS = {
	"name", "creation", "modified", "modified_by", "owner", "docstatus", "idx",
	"parent", "parentfield", "parenttype",
}


@dataclass
class PurchaseReads:
	document: object
	codes: frozenset
	connection: object
	item_cache: dict
	writes: int
	empty: dict = field(default_factory=dict)
	children: dict = field(default_factory=dict)

	def still_current(self):
		return (
			frappe.db._conn is self.connection
			and frappe.db.value_cache.get("Item") is self.item_cache
			and frappe.db.transaction_writes == self.writes
		)

	def table_empty(self, fieldname, child_doctype):
		key = fieldname, child_doctype
		if key not in self.empty:
			rows = frappe.db.get_values(
				child_doctype,
				{"parenttype": "Item", "parentfield": fieldname, "parent": ("in", tuple(self.codes))},
				"name",
				limit=1,
				order_by=None,
			)
			self.empty[key] = isinstance(rows, (list, tuple)) and not rows
		return self.empty[key]

	def child_rows(self, parent, fieldname, child_doctype):
		key = fieldname, child_doctype
		if key not in _CHILD_FIELDS:
			return [] if self.table_empty(fieldname, child_doctype) else None
		if key not in self.children:
			self.children[key] = self._single_children(fieldname, child_doctype)
		rows = self.children[key].get(parent)
		if rows is not None:
			return [frappe._dict(row) for row in rows]
		return None

	def _single_children(self, fieldname, child_doctype):
		columns = frappe.db.get_table_columns(child_doctype)
		expected = _CHILD_COLUMNS | _CHILD_FIELDS[fieldname, child_doctype]
		if set(columns) != expected:
			return {}
		rows = frappe.db.get_values(
			child_doctype,
			{"parenttype": "Item", "parentfield": fieldname, "parent": ("in", tuple(self.codes))},
			columns,
			limit=len(self.codes) + 1,
			order_by=None,
			as_dict=True,
		)
		if not isinstance(rows, (list, tuple)) or len(rows) not in (0, len(self.codes)):
			return {}
		if not rows:
			return dict.fromkeys(self.codes, ())
		grouped = {}
		for row in rows:
			if not isinstance(row, dict) or row.keys() != expected:
				return {}
			parent = row["parent"]
			if parent not in self.codes or parent in grouped:
				return {}
			grouped[parent] = (row,)
		return grouped


class ItemChildrenMixin:
	def _load_child_table_from_db(self, fieldname, child_doctype):
		load = super()._load_child_table_from_db
		scope = _active_purchase.get()
		if scope and not self.flags.for_update and self.name in scope.codes:
			from frappe.model.document import Document

			if getattr(load, "__func__", None) is Document._load_child_table_from_db and scope.still_current():
				rows = scope.child_rows(self.name, fieldname, child_doctype)
				if rows is not None and scope.still_current():
					return rows
		return load(fieldname, child_doctype)


def _new_scope(doc):
	if (
		not cint(frappe.conf.get("khitmee_purchase_read_cache"))
		or frappe.conf.get("read_from_replica")
		or frappe.db.db_type != "mariadb"
		or doc.docstatus != 1 or doc.is_return
		or not 5 <= len(doc.items) <= 200
	):
		return None
	codes = frozenset(row.item_code for row in doc.items if isinstance(row.item_code, str) and row.item_code)
	if len(codes) < 5:
		return None
	state = frappe.db.sql("SELECT @@in_transaction, @@tx_isolation")
	if not state or state[0] != (1, "REPEATABLE-READ"):
		return None
	return PurchaseReads(doc, codes, frappe.db._conn, frappe.db.value_cache["Item"], frappe.db.transaction_writes)


@contextmanager
def _purchase_scope(doc):
	scope = _new_scope(doc)
	token = _active_purchase.set(scope)
	try:
		yield scope
	finally:
		_active_purchase.reset(token)


class PurchaseReadsMixin:
	def validate(self):
		with _purchase_scope(self):
			return super().validate()

	def on_submit(self):
		with _purchase_scope(self) as scope:
			with voucher_transaction_read_cache(self, enabled=scope is not None):
				return super().on_submit()

	def make_item_gl_entries(self, *args, **kwargs):
		with _purchase_scope(self):
			return super().make_item_gl_entries(*args, **kwargs)


class PurchaseReceiptMixin(PurchaseReadsMixin):
	def set_landed_cost_voucher_amount(self):
		native = super().set_landed_cost_voucher_amount
		scope = _active_purchase.get()
		if not (scope and scope.document is self and self.name and scope.still_current()):
			return native()

		from erpnext.controllers.stock_controller import StockController

		if getattr(native, "__func__", None) is not StockController.set_landed_cost_voucher_amount:
			return native()
		rows = frappe.db.sql(
			"SELECT 1 FROM `tabLanded Cost Item` WHERE receipt_document = %s AND docstatus = 1 LIMIT 1",
			(self.name,),
		)
		if not isinstance(rows, (list, tuple)) or rows or not scope.still_current():
			return native()
		for row in self.items:
			row.landed_cost_voucher_amount = None

	def update_stock_ledger(self, *args, **kwargs):
		with _purchase_scope(self):
			return super().update_stock_ledger(*args, **kwargs)

	def _update_children(self, args, update_modified):
		update_children = super()._update_children
		scope = _active_purchase.get()
		join = args.get("join_field")
		if (
			scope and scope.document is self
			and args.get("source_dt") == "Purchase Receipt Item"
			and args.get("second_source_dt") == "Purchase Invoice Item"
			and (join, args.get("second_join_field")) in (
				("purchase_order_item", "po_detail"),
				("material_request_item", "material_request_item"),
			)
			and native_status_links_absent(self, update_children, args)
		):
			return
		return update_children(args, update_modified)
