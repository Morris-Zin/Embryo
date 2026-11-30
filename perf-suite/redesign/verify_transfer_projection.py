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


def verify_aborted_source(frappe, operation, posting_date, kernel, *, ledger_mode=""):
    from khitmee_ops.api import vouchers

    key = vouchers.idempotency_key(
        "transfer", operation["client_voucher_id"], user=frappe.session.user
    )
    before = snapshots(frappe, operation)
    try:
        submit_replay_transfer(
            frappe,
            operation,
            posting_date,
            kernel,
            fail_after_source=True,
            ledger_mode=ledger_mode,
        )
    except InjectedPostingFailure as error:
        voucher = str(error)
        if frappe.db.count(
            "Stock Ledger Entry",
            {
                "voucher_no": voucher,
                "voucher_type": "Stock Entry",
                "warehouse": operation["warehouse"],
            },
        ) != len(operation["input"]["items"]) or frappe.db.exists(
            "Stock Ledger Entry",
            {
                "voucher_no": voucher,
                "voucher_type": "Stock Entry",
                "warehouse": operation["target_warehouse"],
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


def verify_committed_retry(
    frappe, operation, posting_date, kernel, voucher, *, ledger_mode=""
):
    before = snapshots(frappe, operation)
    result = submit_replay_transfer(
        frappe, operation, posting_date, kernel, retry=True, ledger_mode=ledger_mode
    )
    if result.name != voucher:
        raise AssertionError("The committed retry returned a different transfer")
    changed = deepcopy(operation)
    changed["input"]["items"][0]["qty"] += 1
    try:
        submit_replay_transfer(
            frappe, changed, posting_date, kernel, retry=True, ledger_mode=ledger_mode
        )
    except frappe.ValidationError as error:
        if "different" not in str(error).lower():
            raise
    else:
        raise AssertionError("The committed transfer accepted conflicting inputs")
    if snapshots(frappe, operation) != before:
        raise AssertionError("The retry changed ledger rows or Bin balances")
    frappe.db.rollback()
