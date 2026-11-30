"""Compare direct Stock Ledger Entry row preparation with native ERPNext."""


class LedgerBatch:
    def __init__(self, frappe, verify, voucher_type="Sales Invoice"):
        self.frappe = frappe
        self.verify = verify
        self.rows = []
        if voucher_type not in {"Sales Invoice", "Stock Entry"}:
            raise ValueError("Ledger preparation requires a projected sale or transfer")
        self.voucher_type = voucher_type
        if (
            frappe.local.site != "bench-loadtest.localhost"
            or frappe.conf.db_host != "db"
        ):
            raise ValueError("Ledger preparation requires the isolated fixture")
        if frappe.get_hooks("doc_events").get("Stock Ledger Entry"):
            raise ValueError("Ledger preparation requires no custom SLE hooks")

    def make_entry(
        self, original, args, allow_negative_stock, via_landed_cost_voucher, **kwargs
    ):
        from erpnext.stock.doctype.stock_ledger_entry.stock_ledger_entry import (
            check_stock_frozen_date,
        )
        from frappe.utils import now

        if (
            args.voucher_type != self.voucher_type
            or args.actual_qty == 0
            or (self.voucher_type == "Sales Invoice" and args.actual_qty > 0)
            or args.is_cancelled
            or any(
                args.get(field)
                for field in (
                    "serial_and_batch_bundle",
                    "serial_no",
                    "batch_no",
                    "has_serial_no",
                    "has_batch_no",
                )
            )
            or allow_negative_stock
            or via_landed_cost_voucher
        ):
            raise ValueError("Ledger preparation requires a plain projected movement")

        sle = self.frappe.get_doc(dict(args, doctype="Stock Ledger Entry", docstatus=1))
        sle.set("__islocal", True)
        sle._set_defaults()
        sle.creation = sle.modified = now()
        sle.owner = sle.modified_by = self.frappe.session.user
        sle.set_new_name()
        sle.set_posting_datetime()
        sle.scrub_posting_time()
        sle.validate_and_set_fiscal_year()
        check_stock_frozen_date(sle.posting_date)
        row = self.get_row(sle)
        if self.verify:
            native = original(
                args, allow_negative_stock, via_landed_cost_voucher, **kwargs
            )
            expected = self.get_row(native)
            unordered = {"name", "creation", "modified"}
            difference = {
                field: (row.get(field), expected.get(field))
                for field in row.keys() | expected.keys()
                if field not in unordered and row.get(field) != expected.get(field)
            }
            if difference:
                raise ValueError(
                    f"Prepared and native ledger row differ: {difference!r}"
                )
            return native
        self.rows.append(row)
        return sle

    @staticmethod
    def get_row(sle):
        return sle.get_valid_dict(convert_dates_to_str=True, ignore_virtual=True)

    def flush(self):
        if self.verify:
            return
        if not self.rows:
            raise ValueError("No ledger rows staged")
        columns = tuple(self.rows[0])
        if any(tuple(row) != columns for row in self.rows):
            raise ValueError("Prepared ledger rows have different columns")
        self.frappe.db.bulk_insert(
            "Stock Ledger Entry", columns, (tuple(row.values()) for row in self.rows)
        )
        self.rows.clear()


def verify_aborted_ledger_batch(frappe, operation, posting_date, kernel):
    from khitmee_ops.api import vouchers
    from probe_sale_projection import InjectedPostingFailure
    from replay_sale_projection import submit_replay_sale

    def opening_state():
        return frappe.get_all(
            "Bin",
            filters={
                "warehouse": operation["warehouse"],
                "item_code": (
                    "in",
                    [line["item_code"] for line in operation["input"]["items"]],
                ),
            },
            fields=[
                "name",
                "actual_qty",
                "stock_value",
                "valuation_rate",
                "projected_qty",
            ],
            order_by="name",
        )

    ledger_filter = {"voucher_type": "Sales Invoice"}
    key = vouchers.idempotency_key(
        "sale", operation["client_voucher_id"], user=frappe.session.user
    )
    before = opening_state()
    try:
        submit_replay_sale(
            frappe, operation, posting_date, kernel, "bulk", fail_after_stock=True
        )
    except InjectedPostingFailure as error:
        voucher = str(error)
        ledger_filter["voucher_no"] = voucher
        rows = frappe.db.count("Stock Ledger Entry", ledger_filter)
        if rows != operation["line_count"]:
            raise AssertionError(
                "Expected the failure to occur after every ledger row was written"
            ) from error
    else:
        raise AssertionError("Expected a fault after ledger publication")
    finally:
        frappe.db.rollback()

    if (
        opening_state() != before
        or frappe.db.exists("Sales Invoice", voucher)
        or frappe.db.exists("Stock Ledger Entry", ledger_filter)
        or frappe.db.exists("GL Entry", ledger_filter)
        or frappe.db.exists("Khitmee Idempotency Log", {"idempotency_key": key})
    ):
        raise AssertionError("The failed ledger batch left persisted changes")
    frappe.db.rollback()
