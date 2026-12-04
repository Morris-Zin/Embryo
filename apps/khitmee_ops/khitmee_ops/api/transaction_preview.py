"""Run ERPNext's transaction totals calculator on an unsaved Desk form."""

import frappe
from erpnext.accounts.doctype.pricing_rule.pricing_rule import (
	apply_pricing_rule,
	remove_pricing_rule_for_item,
)
from erpnext.accounts.doctype.pricing_rule.utils import get_applied_pricing_rules
from erpnext.stock.get_item_details import apply_price_list, get_item_tax_template
from frappe import _
from frappe.utils import cint, flt


MAPPED_ITEM_FIELDS = {
	"Delivery Note": ("si_detail", "so_detail", "dn_detail"),
	"Sales Invoice": ("dn_detail", "so_detail", "sales_invoice_item"),
	"Purchase Receipt": ("purchase_order_item", "purchase_invoice_item", "purchase_receipt_item"),
	"Purchase Invoice": ("purchase_order_item", "pr_detail", "po_detail"),
	"Sales Order": ("prevdoc_docname", "quotation_item"),
	"Purchase Order": ("supplier_quotation_item",),
	"Quotation": (),
	"Supplier Quotation": (),
}


@frappe.whitelist(methods=["POST"])
def recalculate(document, item_idx: int | None = None, field: str = ""):
	data = frappe.parse_json(document)
	if not isinstance(data, dict) or data.get("doctype") not in MAPPED_ITEM_FIELDS:
		frappe.throw(_("Unsupported transaction type"))
	if field not in ("qty", "rate") and not (field == "items" and data["doctype"] == "Sales Invoice"):
		frappe.throw(_("Unsupported item edit"))

	doc = frappe.get_doc(data)
	if doc.is_new():
		doc.check_permission("create")
	else:
		saved = frappe.get_doc(doc.doctype, doc.name)
		saved.check_permission("write")
		if saved.docstatus != 0:
			frappe.throw(_("Only draft transactions can be recalculated"))
		doc._original_modified = doc.modified
		doc.check_if_latest()
	if doc.docstatus != 0:
		frappe.throw(_("Only draft transactions can be recalculated"))
	if field == "items":
		if doc.items:
			doc.calculate_taxes_and_totals()
		else:
			clear_empty_invoice_totals(doc)
	else:
		item = doc.get_selected_item_row("items", item_idx) if item_idx is not None else None
		if item is None:
			frappe.throw(_("Item row not found"))
		if field == "qty":
			update_quantity(doc, item)
			doc.calculate_taxes_and_totals()
		else:
			update_manual_rate(item)
			doc.calculate_stock_uom_rate(item)
			calculate_manual_rate_totals(doc, item)
	if hasattr(doc, "set_gross_profit"):
		doc.set_gross_profit()

	doc.apply_fieldlevel_read_permissions()
	return doc.as_dict()


def clear_empty_invoice_totals(doc):
	# ERPNext's calculator returns early for an empty items table. Clear the
	# previous preview's amounts while retaining the inputs for the next item.
	for field in (
		"total_qty", "total_net_weight", "total", "base_total", "net_total", "base_net_total",
		"total_taxes_and_charges", "base_total_taxes_and_charges", "grand_total", "base_grand_total",
		"rounded_total", "base_rounded_total", "rounding_adjustment", "base_rounding_adjustment",
		"outstanding_amount",
	):
		doc.set(field, 0)
	for field in ("in_words", "base_in_words", "other_charges_calculation"):
		doc.set(field, "")


def calculate_manual_rate_totals(doc, item):
	# The Desk rate handler previews the entered rate. ERPNext's save-time
	# calculator can otherwise re-apply existing pricing rules to that row.
	pricing_rules = item.get("pricing_rules")
	item.pricing_rules = ""
	try:
		doc.calculate_taxes_and_totals()
		if not (item.item_code and item.rate):
			return
		template = get_item_tax_template(
			{
				"item_code": item.item_code,
				"company": doc.company,
				"base_net_rate": item.base_net_rate,
				"tax_category": doc.get("tax_category"),
				"item_tax_template": item.get("item_tax_template"),
				**{key: doc.get(key) for key in ("posting_date", "bill_date", "transaction_date")},
			}
		)
		if template != item.get("item_tax_template"):
			item.item_tax_template = template
			doc.calculate_taxes_and_totals()
	finally:
		item.pricing_rules = pricing_rules


def update_manual_rate(item):
	"""Carry a manual rate through ERPNext's price-list based total calculation."""
	price = flt(item.get("price_list_rate"))
	rate = flt(item.rate, item.precision("rate"))
	if not price or item.get("blanket_order_rate"):
		item.update(
			dict(
				margin_type="",
				margin_rate_or_amount=0,
				rate_with_margin=0,
				discount_percentage=0,
				discount_amount=0,
			)
		)
		return

	margin = flt(item.get("margin_rate_or_amount"))
	with_margin = price + (price * margin / 100 if item.get("margin_type") == "Percentage" else margin)
	discount = flt(item.get("discount_amount"))
	if item.get("discount_percentage"):
		discount = flt(with_margin * item.discount_percentage / 100, item.precision("discount_amount"))
		item.discount_amount = discount
	if flt(with_margin - discount, item.precision("rate")) == rate:
		return
	item.discount_percentage = 0
	if rate > price:
		item.margin_type = "Amount"
		item.margin_rate_or_amount = flt(rate - price, item.precision("margin_rate_or_amount"))
		item.rate_with_margin = rate
		item.discount_amount = 0
	else:
		item.margin_type = ""
		item.margin_rate_or_amount = 0
		item.rate_with_margin = price
		item.discount_amount = flt(price - rate, item.precision("discount_amount"))


def update_quantity(doc, item):
	if frappe.get_meta(item.doctype).has_field("stock_qty"):
		doc.round_floats_in(item, ["qty", "conversion_factor"])
		item.stock_qty = flt(item.qty * flt(item.conversion_factor), item.precision("stock_qty"))
		item.total_weight = flt(item.stock_qty * flt(item.get("weight_per_unit")))
		doc.calculate_net_weight()

	if item.item_code and not any(item.get(key) for key in MAPPED_ITEM_FIELDS[doc.doctype]):
		reprice_quantity(doc, item)
	doc.calculate_stock_uom_rate(item)


def pricing_context(doc, item):
	context = {
		key: doc.get(key)
		for key in (
			"doctype",
			"name",
			"quotation_to",
			"customer_group",
			"territory",
			"supplier",
			"supplier_group",
			"currency",
			"conversion_rate",
			"price_list_currency",
			"plc_conversion_rate",
			"company",
			"sales_partner",
			"ignore_pricing_rule",
			"return_against",
			"conversion_factor",
			"coupon_code",
			"is_internal_supplier",
			"is_internal_customer",
		)
	}
	row = item.as_dict()
	row["child_docname"] = item.name
	row["conversion_factor"] = flt(item.get("conversion_factor")) or 1
	return {
		**context,
		"items": [row],
		"customer": doc.get("customer") or doc.get("party_name"),
		"price_list": doc.get("selling_price_list") or doc.get("buying_price_list"),
		"transaction_date": doc.get("transaction_date") or doc.get("posting_date"),
		"campaign": doc.get("utm_campaign"),
		"is_return": cint(doc.get("is_return")),
		"update_stock": cint(doc.get("update_stock")),
		"pos_profile": doc.get("pos_profile") if doc.doctype == "Sales Invoice" else "",
	}


def reprice_quantity(doc, item):
	if item.get("pricing_rules"):
		removed_rules = get_applied_pricing_rules(item.pricing_rules)
		reset = remove_pricing_rule_for_item(
			item.pricing_rules, item.as_dict(), item.item_code, item.get("price_list_rate")
		)
		doc.set_fetched_values(item, reset)
		if reset.get("remove_free_item"):
			for row in list(doc.items):
				if (
					row.get("is_free_item")
					and row.item_code == reset.remove_free_item
					and any(
						rule in removed_rules for rule in get_applied_pricing_rules(row.get("pricing_rules"))
					)
				):
					doc.remove(row)

	prices = apply_price_list(pricing_context(doc, item), doc=doc.as_dict())
	for key in ("price_list_currency", "plc_conversion_rate"):
		if prices["parent"].get(key):
			doc.set(key, prices["parent"][key])
	apply_pricing_values(doc, item, prices["children"])
	if not (doc.get("__onload") or {}).get("load_after_mapping"):
		rules = apply_pricing_rule(pricing_context(doc, item), doc=doc.as_dict())
		apply_pricing_values(doc, item, rules)


def apply_pricing_values(doc, item, values):
	for details in values:
		# These keys identify the edited row and its parent. Keep them even when
		# a pricing response carries the context used to look up the price.
		fields = {
			key: value
			for key, value in details.items()
			if key
			not in (
				"doctype",
				"name",
				"parent",
				"parenttype",
				"parentfield",
				"idx",
				"free_item_data",
			)
		}
		if "price_list_rate" in fields and "rate" not in fields:
			item.rate = fields["price_list_rate"]
		doc.set_fetched_values(item, fields)
		doc.add_free_item(item, details)
