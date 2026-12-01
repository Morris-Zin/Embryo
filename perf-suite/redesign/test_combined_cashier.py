"""Test the lifetime and exact-key boundary of the combined resolver probe."""

from decimal import Decimal
from types import SimpleNamespace
from unittest.mock import Mock

from hypothesis import given
from hypothesis import strategies as st
from probe_combined_cashier import ResolverSnapshot, read_bins


@given(st.lists(st.sampled_from(("write", "begin", "commit", "rollback", "savepoint", "read"))))
def test_snapshot_stays_invalid_after_writes_and_transaction_boundaries(operations):
    db = SimpleNamespace(transaction_writes=2)
    db.begin = Mock()
    db.commit = Mock(side_effect=lambda: setattr(db, "transaction_writes", 0))
    db.rollback = Mock(side_effect=lambda **_: setattr(db, "transaction_writes", 2))
    native = db.begin, db.commit, db.rollback
    snapshot = ResolverSnapshot(db)
    valid = True

    with snapshot.watch_boundaries():
        for op in operations:
            if op == "write":
                db.transaction_writes += 1
            elif op == "savepoint":
                db.rollback(save_point="voucher")
            elif op != "read":
                getattr(db, op)()
            valid = valid and op == "read"
            assert snapshot.usable() == valid
    assert (db.begin, db.commit, db.rollback) == native
    assert ResolverSnapshot(db).usable()


@given(st.decimals(min_value=-1000, max_value=1000, places=9), st.booleans())
def test_batched_bins_require_exact_keys_and_keep_native_numeric_values(value, include_warehouse):
    warehouses = ("Shop",) if include_warehouse else ()
    locality = [("ABC", value, value, Decimal(0)), ("Mixed", value, value, Decimal(0))]
    totals = [("ABC", value), ("mixed", value)]
    db = Mock()
    db.sql.side_effect = [locality, totals] if include_warehouse else [totals]

    result = read_bins(db, "Company", ("ABC", "Mixed"), warehouses)

    if include_warehouse:
        assert result == {
            "ABC": {
                "projected_qty": value,
                "actual_qty": value,
                "reserved_qty": Decimal(0),
                "company_total_stock": value,
            }
        }
        assert all(isinstance(qty, Decimal) for qty in result["ABC"].values())
    else:
        assert result == {}
