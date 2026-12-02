"""Create and fingerprint the transaction-free live verification template."""

import argparse
from datetime import date
from pathlib import Path

import frappe
from erpnext.setup.setup_wizard.operations.install_fixtures import install as install_fixtures
from frappe.installer import update_site_config

from verify.packs.erpnext.world_bench import RESET_DOCTYPES, BenchWorld

COMPANY = "Test Co"
COUNTRY = "Myanmar"
CURRENCY = "MMK"
CUSTOMER = "Verify Customer"
PRICE_LIST = "Verify Selling"


def ensure(doctype, filters, **values):
	return (
		frappe.db.exists(doctype, filters)
		or frappe.get_doc({"doctype": doctype, **filters, **values}).insert().name
	)


def seed():
	if not frappe.db.exists("Party Type", "Customer"):
		install_fixtures(COUNTRY)

	# The earliest generated 2024 sale can receive stock just before midnight on New Year's Eve.
	opening = date(2023, 1, 1)
	for year in range(opening.year, max(2026, date.today().year) + 1):
		start, end = date(year, 1, 1), date(year, 12, 31)
		if not frappe.db.exists(
			"Fiscal Year", {"year_start_date": ("<=", start), "year_end_date": (">=", end)}
		):
			ensure("Fiscal Year", {"year": str(year)}, year_start_date=start, year_end_date=end)

	frappe.db.set_value("Currency", CURRENCY, "enabled", 1)
	ensure(
		"Company",
		{"company_name": COMPANY},
		abbr="TC",
		default_currency=CURRENCY,
		country=COUNTRY,
		date_of_establishment=opening,
		enable_perpetual_inventory=1,
		valuation_method="Moving Average",
		create_chart_of_accounts_based_on="Standard Template",
		chart_of_accounts="Standard",
	)
	frappe.db.set_value("Company", COMPANY, "date_of_establishment", opening)
	frappe.db.set_single_value(
		"Global Defaults", {"default_company": COMPANY, "default_currency": CURRENCY, "country": COUNTRY}
	)
	frappe.db.set_single_value(
		"Stock Settings",
		{"valuation_method": "Moving Average", "allow_negative_stock": 0, "stock_uom": "Nos"},
	)
	frappe.db.set_single_value("System Settings", "time_zone", "Asia/Yangon")
	frappe.db.set_single_value("Buying Settings", "maintain_same_rate", 0)
	frappe.db.set_single_value("Selling Settings", "maintain_same_sales_rate", 0)
	frappe.db.set_single_value(
		"Stock Reposting Settings", {"enable_parallel_reposting": 0, "limit_reposting_timeslot": 0}
	)

	company = frappe.get_doc("Company", COMPANY)
	parent_stock = frappe.db.get_value("Account", company.default_inventory_account, "parent_account")
	root_warehouse = frappe.db.get_value("Warehouse", {"company": COMPANY, "is_group": 1}, "name")
	for shop in ("SHOP-A", "SHOP-B"):
		account = ensure(
			"Account",
			{"account_name": f"Stock - {shop}", "company": COMPANY},
			parent_account=parent_stock,
			account_type="Stock",
			account_currency=CURRENCY,
		)
		ensure(
			"Warehouse",
			{"warehouse_name": shop, "company": COMPANY},
			parent_warehouse=root_warehouse,
			account=account,
		)

	customer_group = frappe.db.get_value("Customer Group", {"is_group": 0}, "name")
	territory = frappe.db.get_value("Territory", {"is_group": 0}, "name")
	ensure(
		"Customer",
		{"customer_name": CUSTOMER},
		customer_type="Individual",
		customer_group=customer_group,
		territory=territory,
		default_currency=CURRENCY,
	)
	ensure("Price List", {"price_list_name": PRICE_LIST}, currency=CURRENCY, selling=1, enabled=1)

	units = {"Nos": 1, "Pair": 2, "Box": 6, "Pack": 12}
	for uom in units:
		ensure("UOM", {"uom_name": uom}, enabled=1)
		frappe.db.set_value("UOM", uom, "must_be_whole_number", 0)
	item_group = frappe.db.get_value("Item Group", {"is_group": 0}, "name")
	for code in ("ITEM-A", "ITEM-B", "ITEM-C", "ITEM-D"):
		ensure(
			"Item",
			{"item_code": code},
			item_group=item_group,
			stock_uom="Nos",
			is_stock_item=1,
			valuation_method="Moving Average",
			uoms=[{"uom": uom, "conversion_factor": factor} for uom, factor in units.items()],
		)
	frappe.db.commit()


def fingerprint(site):
	template = Path(frappe.local.sites_path) / ".verify" / "template.sql.gz"
	if not template.is_file():
		raise RuntimeError(f"Verification template is missing: {template}")
	verify_triggers = frappe.get_attr("khitmee_ops.setup.indexes.verify_repost_triggers_installed")
	installed, missing = verify_triggers()
	if not installed:
		raise RuntimeError(f"Verification template lacks profit-summary repost triggers: {missing}")
	busy = BenchWorld(site, frappe=frappe)._busy_queues(frappe)
	counts = {name: frappe.db.count(name) for name in RESET_DOCTYPES}
	if busy or any(counts.values()):
		raise RuntimeError(f"Verification template is not empty: counts={counts}, queues={busy}")
	update_site_config("khitmee_background_sales", 1)
	update_site_config(
		"khitmee_verify_bench",
		{
			"database": frappe.conf.db_name,
			"template": str(template),
			"counts": counts,
			"customer": frappe.db.get_value("Customer", {"customer_name": CUSTOMER}, "name"),
			"price_list": PRICE_LIST,
			"counter_sales": True,
		},
	)


def main():
	parser = argparse.ArgumentParser(description=__doc__)
	parser.add_argument("site", choices=("verify-e1.localhost",))
	parser.add_argument("action", choices=("seed", "fingerprint"))
	args = parser.parse_args()
	frappe.init(args.site, sites_path=str(Path.cwd()))
	if (
		frappe.conf.db_name != "verify_e1"
		or frappe.conf.bench_id != "verify-e1"
		or frappe.conf.db_host != "db"
	):
		raise RuntimeError("Seeding requires the private verify-e1 bench database")
	try:
		frappe.connect()
		frappe.set_user("Administrator")
		if args.action == "seed":
			seed()
		else:
			fingerprint(args.site)
	finally:
		frappe.destroy()


if __name__ == "__main__":
	main()
