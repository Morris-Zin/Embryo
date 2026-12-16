import hashlib
import hmac
import sys

COMPANY = "Khit Me Distribution"
SITE = "bench-loadtest.localhost"
ROLES = {
    "cashier": (24, ["Sales User", "Accounts User"]),
    "warehouse": (12, ["Stock User"]),
    "purchasing": (6, ["Purchase User", "Stock User", "Accounts User"]),
    "accountant": (5, ["Accounts Manager", "Accounts User"]),
    "manager": (
        3,
        ["Sales Manager", "Stock Manager", "Accounts Manager", "Purchase Manager"],
    ),
}


def password(key, employee):
    return hmac.new(key, employee.encode(), hashlib.sha256).hexdigest()


def prepare():
    import frappe
    from frappe.utils.password import update_password

    frappe.init(site=SITE)
    frappe.connect()
    if frappe.get_installed_apps() != ["frappe", "erpnext"]:
        raise RuntimeError("Expected fresh stock ERPNext")
    key = sys.stdin.buffer.read()
    if len(key) != 32:
        raise ValueError("Expected a 32-byte fixture key")
    settings = frappe.get_doc("System Settings")
    settings.time_zone = "Asia/Yangon"
    settings.save()
    for role, (count, grants) in ROLES.items():
        for index in range(count):
            employee = f"{role}{index}@example.com"
            if not frappe.db.exists("User", employee):
                frappe.get_doc(
                    {
                        "doctype": "User",
                        "email": employee,
                        "first_name": f"{role}{index}",
                        "send_welcome_email": 0,
                        "roles": [{"role": grant} for grant in grants],
                    }
                ).insert()
            update_password(employee, password(key, employee))
        frappe.db.commit()
        print(role, count, flush=True)

    for number in (5, 6):
        warehouse = f"Shop {number} - KMD"
        if frappe.db.exists("Warehouse", warehouse):
            continue
        frappe.get_doc(
            {
                "doctype": "Warehouse",
                "company": COMPANY,
                "warehouse_name": f"Shop {number}",
                "parent_warehouse": frappe.db.get_value(
                    "Warehouse", "Shop 1 - KMD", "parent_warehouse"
                ),
                "account": frappe.db.get_value(
                    "Company", COMPANY, "default_inventory_account"
                ),
            }
        ).insert()
        items = frappe.db.sql("""select item_code, valuation_rate from tabBin
            where warehouse='Shop 1 - KMD' and valuation_rate > 0
            order by actual_qty desc, item_code limit 250""")
        if len(items) != 250:
            raise RuntimeError("Month fixture missing")
        frappe.get_doc(
            {
                "doctype": "Stock Entry",
                "company": COMPANY,
                "stock_entry_type": "Material Receipt",
                "purpose": "Material Receipt",
                "to_warehouse": warehouse,
                "items": [
                    {
                        "item_code": item,
                        "qty": 2000,
                        "basic_rate": rate,
                        "t_warehouse": warehouse,
                    }
                    for item, rate in items
                ],
            }
        ).insert().submit()
        frappe.db.commit()
        print(warehouse, flush=True)


if __name__ == "__main__":
    prepare()
