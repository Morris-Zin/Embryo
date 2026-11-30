"""Check that projected transfers roll back and replay through the app endpoint."""

from copy import deepcopy

from probe_sale_projection import InjectedPostingFailure
from replay_transfer_projection import submit_replay_transfer


def snapshots(frappe, operation):
    items = [row["item_code"] for row in operation["input"]["items"]]
    warehouses = [operation["warehouse"], operation["target_warehouse"]]
    return {
        "bins": frappe.get_all(
            "Bin",
            filters={"item_code": ("in", items), "warehouse": ("in", warehouses)},
            fields=[
                "name",
                "actual_qty",
                "stock_value",
                "valuation_rate",
                "projected_qty",
            ],
            order_by="name",
        ),
        "counts": {
            doctype: frappe.db.count(doctype)
            for doctype in ("Stock Ledger Entry", "Stock Entry", "GL Entry")
        },
    }


def verify_aborted_source(frappe, operation, posting_date, kernel):
    from khitmee_ops.api import vouchers

    key = vouchers.idempotency_key(
        "transfer", operation["client_voucher_id"], user=frappe.session.user
    )
    before = snapshots(frappe, operation)
    try:
        submit_replay_transfer(
            frappe, operation, posting_date, kernel, fail_after_source=True
        )
    except InjectedPostingFailure as error:
        voucher = str(error)
        if not frappe.db.exists(
            "Stock Ledger Entry",
            {
                "voucher_no": voucher,
                "voucher_type": "Stock Entry",
                "warehouse": operation["warehouse"],
            },
        ):
            raise AssertionError(
                "The failure did not follow source publication"
            ) from error
    else:
        raise AssertionError("Expected an injected failure after publishing the source")
    finally:
        frappe.db.rollback()
    if (
        before != snapshots(frappe, operation)
        or frappe.db.exists("Stock Entry", voucher)
        or frappe.db.exists("Khitmee Idempotency Log", {"idempotency_key": key})
    ):
        raise AssertionError("A failed projected transfer left persisted writes")
    frappe.db.rollback()


def verify_committed_retry(frappe, operation, posting_date, kernel, voucher):
    before = snapshots(frappe, operation)
    result = submit_replay_transfer(frappe, operation, posting_date, kernel, retry=True)
    if result.name != voucher:
        raise AssertionError("The committed retry returned a different transfer")
    changed = deepcopy(operation)
    changed["input"]["items"][0]["qty"] += 1
    try:
        submit_replay_transfer(frappe, changed, posting_date, kernel, retry=True)
    except frappe.ValidationError as error:
        if "different" not in str(error).lower():
            raise
    else:
        raise AssertionError("The committed transfer accepted conflicting inputs")
    if snapshots(frappe, operation) != before:
        raise AssertionError("The retry changed ledger rows or Bin balances")
    frappe.db.rollback()
