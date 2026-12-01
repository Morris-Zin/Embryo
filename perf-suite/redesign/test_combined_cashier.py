"""Test the lifetime and exact-key boundary of the combined resolver probe."""

import json
import sys
from datetime import datetime, timedelta
from decimal import Decimal
from types import SimpleNamespace
from unittest.mock import Mock, patch

import pytest
from hypothesis import given
from hypothesis import strategies as st
from probe_combined_cashier import ResolverSnapshot, read_bins
from probe_compiled_fields import normalization_dispatcher
from probe_deferred_series import DeferredSeriesUnsupported, measure_series
from probe_incoming_ledger_reads import incoming_read_scope
from probe_item_document_batch import ItemDocumentReads, group_children
from probe_ordered_stock_locks import OrderedReads, batch_input
from probe_packing_bundle_reads import packing_read_scope
from probe_permission_item_reads import permission_read_scope
from probe_projected_bin_reads import (
    create_application,
    fetch_reserved_stock,
    reservation_read_scope,
)
from probe_serial_batch_flags import serial_flag_scope
from probe_sql_read_template import BoundRead, compile_template, lookup_shape


@given(
    shape=st.sampled_from(("unique", "tie", "missing")),
    operation=st.sampled_from(("none", "write", "commit", "actor", "cutoff", "locking", "other-caller")),
    count=st.integers(2, 8),
)
def test_incoming_read_batch_preserves_native_selection(shape, operation, count):
    cutoff = datetime(2026, 6, 30, 10)
    pairs = tuple((f"A{i}", "Warehouse") for i in range(count))
    trace = []

    class Row(dict):
        __getattr__ = dict.__getitem__

    newest = Row(name="new", posting_datetime=cutoff, creation=cutoff, timestamp=cutoff)
    older = Row(
        name="old",
        posting_datetime=cutoff if shape == "tie" else cutoff - timedelta(seconds=1),
        creation=cutoff,
        timestamp=cutoff if shape == "tie" else cutoff - timedelta(seconds=1),
    )
    opening = [] if shape == "missing" else [newest, older]

    def sql(query, values=None, as_dict=False):
        if query.startswith("SELECT @@"):
            return (("REPEATABLE-READ", 0),)
        if query.startswith("(SELECT"):
            assert as_dict == 1
            assert values == tuple(value for i, pair in enumerate(pairs) for value in (i, cutoff, *pair))
            # UNION branch order is immaterial.
            return [Row(__khitmee_lookup=i, **row) for i in range(count) for row in reversed(opening)]
        assert query == "UPDATE x"
        trace.append("write")
        return ()

    def native_previous(args, *positional, **kwargs):
        trace.append("native")
        args["name"] = ""
        return Row(newest) if opening else {}

    def caller(args, **kwargs):
        return ledger.get_previous_sle(args, **kwargs)

    db = SimpleNamespace(
        db_type="mariadb", sql=sql, transaction_writes=0, begin=Mock(), rollback=Mock(), commit=Mock()
    )
    frappe = SimpleNamespace(
        local=SimpleNamespace(db=db), session=SimpleNamespace(user="cashier"), flags={}, _dict=Row
    )
    ledger = SimpleNamespace(get_previous_sle=native_previous)
    counts = {"queries": 0, "rows": 0}
    expected = Row(newest) if opening else {}

    def flow():
        args = {"item_code": pairs[0][0], "warehouse": pairs[0][1], "posting_datetime": cutoff}
        result = caller(args)
        assert result == expected
        assert args["name"] == ""
        result["name"] = "mutated returned copy"
        if operation == "write":
            db.sql("UPDATE x")
        elif operation == "commit":
            db.commit()
        elif operation == "actor":
            frappe.session.user = "other"
        elif operation == "cutoff":
            args["posting_datetime"] = cutoff + timedelta(seconds=1)
        if operation == "other-caller":
            assert ledger.get_previous_sle(args) == expected
        elif operation == "locking":
            assert caller(args, for_update=True) == expected
        else:
            assert caller(args) == expected

    incoming_read_scope(frappe, ledger, caller.__code__, pairs, True, counts, flow)
    assert counts == {
        "queries": 1,
        "rows": (1 + int(operation == "none")) if shape == "unique" else 0,
    }
    assert trace.count("native") == 2


@given(
    counter=st.integers(0, 100_000),
    concurrent_commits=st.integers(0, 3),
    dependent=st.sampled_from(("write", "read", "locking-read", "insert", "commit")),
)
def test_series_fence_preserves_native_allocation_before_dependent_work(counter, concurrent_commits, dependent):
    events = []

    def getseries(key, digits):
        assert key == "SINV-"
        events.append("allocate")
        return f"{counter + concurrent_commits + 1:0{digits}d}"

    naming = SimpleNamespace(getseries=getseries)

    class Document:
        doctype = "Sales Invoice"

        def __init__(self):
            self.flags = {"khitmee_stock_prelocked": True}

        def set_new_name(self):
            self.name = "SINV-" + naming.getseries("SINV-", 5)

        def db_insert(self):
            events.append("insert")

    db = SimpleNamespace(
        sql=lambda *args: [(counter,)],
        execute_query=lambda query, values: events.append("execute"),
        begin=Mock(),
        commit=lambda: events.append("commit"),
        rollback=lambda: events.append("rollback"),
    )
    frappe = SimpleNamespace(
        local=SimpleNamespace(db=db, site="bench-loadtest.localhost"),
        conf=SimpleNamespace(db_host="db"),
    )
    modules = {
        "frappe.model": SimpleNamespace(naming=naming),
        "frappe.model.document": SimpleNamespace(Document=Document),
    }
    observations = {}
    doc = Document()

    def first_dependent_operation():
        if dependent == "write":
            db.execute_query("DELETE FROM `tabSales Invoice Advance` WHERE parent = %s", (doc.name,))
        elif dependent == "read":
            db.execute_query("SELECT name FROM `tabSales Invoice` WHERE name = %s", (doc.name,))
        elif dependent == "locking-read":
            db.execute_query("SELECT name FROM `tabItem` WHERE name = %s FOR UPDATE", ("item",))
        elif dependent == "insert":
            doc.db_insert()
        else:
            db.commit()

    with patch.dict(sys.modules, modules), measure_series(
        frappe, defer=True, observations=observations, fence_on_first_effect=True
    ):
        doc.set_new_name()
        db.execute_query("SELECT name FROM `tabItem` WHERE name = %s", ("item",))
        assert events == ["execute"]
        if concurrent_commits or dependent == "commit":
            with pytest.raises(DeferredSeriesUnsupported):
                first_dependent_operation()
        else:
            first_dependent_operation()

    assert observations["validation_reads"] == 1
    if dependent == "commit":
        assert events == ["execute"]
    elif concurrent_commits:
        assert events == ["execute", "allocate"]
    else:
        effect = "insert" if dependent == "insert" else "execute"
        assert events == ["execute", "allocate", effect]
    db.rollback()
    assert events[-1] == "rollback"


@given(
    st.dictionaries(
        st.sampled_from(["SKU", "SKU-2"]),
        st.tuples(st.integers(0, 1), st.integers(0, 1)),
    ),
    st.lists(st.sampled_from(["SKU", "sku", "SKU-2", "unlisted"])),
)
def test_serial_flags_match_native_including_aliases_and_missing_rows(flags, requested):
    class DB:
        db_type = "mariadb"
        transaction_writes = 0
        begin = Mock()
        commit = Mock()
        rollback = Mock()

        def sql(self, query, bound=()):
            if query.startswith("SELECT @@"):
                return (("REPEATABLE-READ", 0),)
            if query == "UPDATE tabItem":
                flags["SKU"] = (1, 0)
                return ()
            assert query.startswith("SELECT name, has_serial_no, has_batch_no")
            return [(code, *values) for code, values in flags.items() if code in bound[0]]

        def exists(self, doctype, name):
            return self.get_value(doctype, name, ignore=True, cache=False, order_by=None, debug=False)

        def get_value(self, doctype, filters=None, fields=None, **options):
            if doctype == "Stock Settings":
                assert filters is None
                assert options == {"fieldname": "auto_create_serial_and_batch_bundle_for_outward"}
                return 0
            if doctype == "Item" and fields == "item_code":
                assert options == {"cache": True}
                return filters
            assert doctype == "Item"
            key = next((code for code in flags if code.casefold() == filters.casefold()), None)
            if key is None:
                return None
            if fields is None:
                return key
            return dict(zip(fields, flags[key], strict=True))

    db = DB()
    frappe = SimpleNamespace(local=SimpleNamespace(db=db), session=SimpleNamespace(user="cashier"), _dict=dict)
    counts = {"queries": 0, "existence": 0, "flags": 0}

    def check(code):
        if not db.exists("Item", code):
            return "missing"
        values = db.get_value("Item", code, ["has_serial_no", "has_batch_no"], as_dict=1)
        return any(values.values())

    expected = [check(code) for code in requested]
    exact = sum(code in flags for code in requested)

    def native():
        assert db.get_value("Stock Settings", fieldname="auto_create_serial_and_batch_bundle_for_outward") == 0
        assert db.get_value(doctype="Item", filters="SKU", fields="item_code", cache=True) == "SKU"
        answers = [check(code) for code in requested]
        db.sql("UPDATE tabItem")
        return answers, check("SKU")

    actual, after_write = serial_flag_scope(frappe, check.__code__, ("SKU", "SKU-2"), True, counts, native)
    assert actual == expected
    assert after_write is True
    assert counts["existence"] == counts["flags"] == exact
    assert counts["queries"] <= 1


@given(
    st.dictionaries(st.sampled_from(["SKU", "SKU-2", "SKU-3"]), st.sampled_from(["cashier", "manager"])),
    st.lists(st.sampled_from(["SKU", "sku", "SKU-2", "SKU-3", "other"])),
)
def test_permission_batch_keeps_each_native_permission_decision(owners, requested):
    codes = ("SKU", "SKU-2", "SKU-3")
    comparisons = []

    def sql(query, args=(), **options):
        if query.startswith("SELECT @@"):
            return (("REPEATABLE-READ", 0),)
        assert options == {"as_dict": True}
        if query.endswith("IN %s"):
            return [{"name": code, "owner": owners[code]} for code in args[0] if code in owners]
        key = next((code for code in owners if code.casefold() == args.casefold()), None)
        return [{"name": key, "owner": owners[key]}] if key else []

    db = SimpleNamespace(db_type="mariadb", sql=sql, transaction_writes=0, begin=Mock(), commit=Mock(), rollback=Mock())
    frappe = SimpleNamespace(local=SimpleNamespace(db=db), session=SimpleNamespace(user="cashier"), flags={})
    counts = {"parents": 0}

    def native_permission(item_code):
        rows = db.sql("SELECT * FROM `tabItem` WHERE `name` = %s", item_code, as_dict=True)
        comparisons.append((item_code, bool(rows and rows[0]["owner"] == frappe.session.user)))

    def validate():
        for code in requested:
            native_permission(code)
        frappe.session.user = "manager"
        native_permission("SKU")
        return comparisons.copy()

    expected = validate()
    comparisons.clear()
    frappe.session.user = "cashier"
    result = permission_read_scope(frappe, native_permission.__code__, codes, True, counts, validate)
    assert result == expected
    assert counts["parents"] == sum(code in owners and code in codes for code in requested)
    assert db.sql is sql


@given(
    st.sets(st.sampled_from(["SKU", "sku", "SKU-2", "SKU-3"])),
    st.lists(st.sampled_from(["SKU", "sku", "SKU-2", "SKU-3", "other"])),
)
def test_packing_reads_match_native_and_stop_after_transaction_writes(active, requested):
    codes = frozenset(("SKU", "SKU-2", "SKU-3"))
    calls = []

    def sql(query, values=()):
        if query.startswith("SELECT @@"):
            return (("REPEATABLE-READ", 0),)
        if query.startswith("UPDATE"):
            db.transaction_writes += 1
            return ()
        assert query.count("WHERE new_item_code = %s") == len(codes)
        calls.append(values)
        assert values[::2] == values[1::2]
        return tuple((code,) for code in values[::2] if native_check(code))

    def native_check(code):
        return any(candidate.casefold() == code.casefold() for candidate in active)

    def native_items(code):
        return [{"item_code": code + "-component"}] if native_check(code) else []

    db = SimpleNamespace(db_type="mariadb", sql=sql, transaction_writes=0, begin=Mock(), commit=Mock(), rollback=Mock())
    frappe = SimpleNamespace(local=SimpleNamespace(db=db), session=SimpleNamespace(user="cashier"), flags={})
    packed = SimpleNamespace(is_product_bundle=native_check, get_product_bundle_items=native_items)
    counts = {"queries": 0, "checks": 0, "items": 0}

    def pack():
        for code in requested:
            assert packed.is_product_bundle(code) is native_check(code)
            assert packed.get_product_bundle_items(code) == native_items(code)
        hits = counts.copy()
        db.sql("UPDATE `tabProduct Bundle` SET disabled = 0")
        active.add("SKU")
        assert packed.is_product_bundle("SKU")
        assert packed.get_product_bundle_items("SKU") == [{"item_code": "SKU-component"}]
        assert counts == hits

    packing_read_scope(frappe, packed, codes, True, counts, pack)
    assert len(calls) <= 1
    assert packed.is_product_bundle is native_check
    assert db.sql is sql


def test_bin_probe_factory_and_transfer_leave_erpnext_imports_to_the_application(monkeypatch):
    template = Mock(return_value="transfer result")
    monkeypatch.setitem(sys.modules, "erpnext.stock", None)
    monkeypatch.setitem(sys.modules, "probe_sale_projection", SimpleNamespace(post_projected_stock=Mock()))
    monkeypatch.setitem(
        sys.modules,
        "probe_projected_http",
        SimpleNamespace(request_kind=lambda _: "transfer", projected_sale_writer=Mock()),
    )
    monkeypatch.setattr("probe_sql_read_template.create_application", lambda: template)
    run = create_application()
    assert run({}, None) == "transfer result"
    template.assert_called_once_with({}, None)


def test_bin_probe_only_binds_the_callback_to_the_sale_writer(monkeypatch):
    original = Mock(return_value="transfer posts")
    projection = SimpleNamespace(post_projected_stock=original)
    http = SimpleNamespace(
        request_kind=lambda env: env["kind"],
        projected_sale_writer=lambda *_: projection.post_projected_stock,
    )
    monkeypatch.setitem(sys.modules, "probe_sale_projection", projection)
    monkeypatch.setitem(sys.modules, "probe_projected_http", http)
    transfer_writer = None

    def template(env, _):
        nonlocal transfer_writer
        if transfer_writer is None:
            # A worker may import the transfer module during its first sale.
            transfer_writer = projection.post_projected_stock
        if env["kind"] == "sale":
            sale_writer = http.projected_sale_writer(None, None)
            assert sale_writer is not original
            assert projection.post_projected_stock is original
            return "sale binds probe"
        return transfer_writer(None, SimpleNamespace(doctype="Stock Entry"), [], {}, None)

    monkeypatch.setattr("probe_sql_read_template.create_application", lambda: template)
    run = create_application()
    assert run({"kind": "sale"}, None) == "sale binds probe"
    assert run({"kind": "transfer"}, None) == "transfer posts"
    assert transfer_writer is original


@given(st.lists(st.one_of(st.none(), st.decimals(allow_nan=False, allow_infinity=False)), min_size=2, max_size=12))
def test_bin_batch_keeps_native_values_and_falls_back_on_ambiguous_coordinates(values):
    codes = frozenset(f"item-{i}" for i in range(len(values)))
    rows = [(f"bin-{i}", f"item-{i}", "Store", value) for i, value in enumerate(values)]
    cursor = Mock(return_value=tuple(reversed(rows)))
    result = fetch_reserved_stock(cursor, codes, "Store")
    assert result == {f"bin-{i}": value for i, value in enumerate(values)}
    assert all(result[f"bin-{i}"] is value for i, value in enumerate(values))
    assert cursor.call_args.args[1] == (tuple(sorted(codes)), "Store", len(codes) + 1)

    for invalid in (
        ("bin-0", "Item-0", "Store", values[0]),
        ("bin-0", "item-0", "Store ", values[0]),
        ("bin-1", "item-0", "Store", values[0]),
    ):
        cursor.return_value = rows[1:] + [invalid]
        assert fetch_reserved_stock(cursor, codes, "Store") == {}


def test_bin_batch_is_scoped_to_the_writer_and_invalidated_by_sql_changes():
    sql = Mock(side_effect=[
        (("REPEATABLE-READ", 0),),
        (("bin-A", "A", "Store", Decimal(0)),),
        (),
    ])
    get_value = Mock(return_value=Decimal(0))
    db = SimpleNamespace(
        db_type="mariadb", sql=sql, get_value=get_value, transaction_writes=0,
        begin=Mock(), commit=Mock(), rollback=Mock(),
    )
    frappe = SimpleNamespace(
        local=SimpleNamespace(db=db), session=SimpleNamespace(user="cashier"), flags={},
    )
    counts = {"queries": 0, "reads": 0}

    def unrelated():
        return db.get_value("Bin", "bin-A", "reserved_stock")

    def native():
        assert unrelated() == Decimal(0)
        assert db.get_value("Bin", "bin-A", "reserved_stock") == Decimal(0)
        assert counts == {"queries": 1, "reads": 1}
        db.sql("SET @probe = 1")
        get_value.return_value = Decimal(1)
        return db.get_value("Bin", "bin-A", "reserved_stock")

    assert reservation_read_scope(
        frappe, native.__code__, {"A", "B"}, "Store", True, counts, native
    ) == Decimal(1)
    assert counts == {"queries": 1, "reads": 1}
    assert get_value.call_count == 3
    assert db.get_value is get_value
    assert db.sql is sql


def test_compiled_fields_routes_ineligible_docs_without_repeating_failures():
    calls = []

    def native(doc, *flags):
        calls.append(("native", flags))
        return doc.fields.copy()

    def compiled(doc, bindings, *flags):
        calls.append(("compiled", flags))
        assert bindings is native.__globals__
        if "error" in doc.fields:
            raise ValueError("invalid field")
        return doc.fields.copy()

    counters = {"compiled": 0}
    run = normalization_dispatcher(native, compiled, verify=False, counters=counters)
    doc = SimpleNamespace(doctype="Purchase Invoice", fields={"qty": 1})
    assert run(doc) == {"qty": 1}
    doc.doctype = "Sales Invoice"
    doc.fields["qty"] = 2
    assert run(doc) == {"qty": 2}
    assert run(doc, sanitize=1) == {"qty": 2}
    doc.fields["error"] = True
    with pytest.raises(ValueError, match="invalid field"):
        run(doc)
    assert [kind for kind, _ in calls] == ["native", "compiled", "native", "compiled"]
    assert counters == {"compiled": 1}


@given(st.integers(min_value=2, max_value=200), st.data())
def test_ordered_lock_reads_preserve_types_and_bindings(size, data):
    codes = tuple(f"item-{i:03d}" for i in range(size))
    pairs = tuple((code, "Warehouse") for code in codes)
    plan = SimpleNamespace(
        items=codes, pairs=pairs, shared=dict.fromkeys(codes, "FIFO")
    )
    payload = batch_input(plan, fresh_snapshot=True)
    assert json.loads(payload)["items"] == [[code, "FIFO"] for code in codes]
    assert batch_input(plan, fresh_snapshot=False) is None
    mismatch = data.draw(st.integers(min_value=0, max_value=size))
    read_codes = codes[: mismatch + 1]
    returned = [[code, "1", "0", None, "0", "FIFO"] for code in read_codes]
    if mismatch < size:
        returned[-1] = []
    cursor = Mock(return_value=[(json.dumps(returned), "[]")])
    reads = OrderedReads(cursor, plan, payload)

    for i, code in enumerate(read_codes):
        assert reads(
            "SELECT item.name FROM `tabItem` AS item WHERE item.name = %s LOCK IN SHARE MODE",
            (code,),
        ) == (((code, 1, 0, None, 0, "FIFO"),) if i != mismatch else ())
    assert not reads.pending
    cursor.assert_called_once_with(
        "CALL khitmee_probe_ordered_stock_locks(%s)", (payload,)
    )

    del plan.shared[codes[-1]]
    assert batch_input(plan, fresh_snapshot=True) is None


@given(
    st.lists(
        st.sampled_from(("write", "begin", "commit", "rollback", "savepoint", "read"))
    )
)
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
def test_batched_bins_require_exact_keys_and_keep_native_numeric_values(
    value, include_warehouse
):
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


def lookup(filters, **options):
    return {
        "table": "Item Default",
        "fields": ("expense_account", "warehouse"),
        "filters": filters,
        "order_by": "creation",
        "distinct": False,
        "limit": 1,
        "for_update": False,
        "skip_locked": False,
        "wait": True,
        **options,
    }


@given(st.tuples(st.text(min_size=1), st.text(min_size=1)))
def test_templates_rebind_all_values_and_execute_again(values):
    # The compiler's placeholder order need not be the dict insertion order.
    def native(**query):
        filters = query["filters"]
        return SimpleNamespace(
            walk=lambda: (
                "SELECT ...",
                {"p1": filters["company"], "p2": filters["parent"]},
            )
        )

    first = lookup({"parent": "item", "company": "company"})
    next_read = lookup(dict(zip(first["filters"], values, strict=True)))
    shape, old = lookup_shape(first)
    assert lookup_shape(next_read) == (shape, values)
    template = compile_template(native, shape)
    db = Mock()
    db.sql.side_effect = ["value before write", "value after write"]

    assert BoundRead(db, template, old).run(as_dict=True) == "value before write"
    assert BoundRead(db, template, values).run(as_dict=True) == "value after write"
    db.sql.assert_called_with(
        "SELECT ...", {"p1": values[1], "p2": values[0]}, as_dict=True
    )


@given(st.text(min_size=1))
def test_templates_do_not_share_shapes_with_nontrivial_filters_or_query_options(text):
    eligible = lookup({"parent": text})
    shape, _ = lookup_shape(eligible)
    assert lookup_shape(lookup(text))[0] != shape
    assert (
        lookup_shape(lookup({"company": text, "parent": text}))[0]
        != lookup_shape(lookup({"parent": text, "company": text}))[0]
    )
    for filters in (
        {"parent": None},
        {"parent": ""},
        {"parent": ["!=", text]},
        {"parent": 0},
        {"_assign": text},
        {"parent.company": text},
    ):
        assert lookup_shape(lookup(filters)) is None
    for overrides in (
        {"for_update": True},
        {"skip_locked": True},
        {"wait": False},
        {"distinct": True},
        {"fields": "*"},
        {"fields": ("parent.name",)},
        {"order_by": "modified"},
        {"limit": 2},
        {"ignore_permissions": False},
    ):
        assert lookup_shape(lookup(eligible["filters"], **overrides)) is None


def test_template_compiler_rejects_nontrivial_binding_transforms():
    shape, _ = lookup_shape(lookup("item"))
    native = Mock()
    native.return_value.walk.return_value = (
        "SELECT ...",
        {"p1": "'KHM_NATIVE_SQL_VALUE_0'"},
    )
    assert compile_template(native, shape) is None
    native.return_value.walk.return_value = (
        "SELECT 'KHM_NATIVE_SQL_VALUE_0'",
        {"p1": "KHM_NATIVE_SQL_VALUE_0"},
    )
    assert compile_template(native, shape) is None


@given(st.dictionaries(st.text(min_size=1), st.lists(st.integers(0, 20)), min_size=2))
def test_child_batches_follow_native_order_and_handle_ties(indices):
    rows = [
        {"parent": parent, "idx": idx}
        for parent, positions in indices.items()
        for idx in sorted(positions)
    ]
    grouped = group_children(rows, indices.keys())
    for parent, positions in indices.items():
        expected = [row for row in rows if row["parent"] == parent]
        assert grouped[parent] == (
            None if len(set(positions)) < len(positions) else expected
        )
    assert group_children([{"parent": "", "idx": 1}, *rows], indices.keys()) is None


def test_item_rows_require_exact_keys_and_matching_child_collation():
    sql = Mock(
        side_effect=[
            [{"name": "aa"}, {"name": "bb"}, {"name": "CANONICAL"}],
            [
                ("tabItem", "utf8mb4_unicode_ci"),
                ("tabItem Default", "utf8mb4_unicode_ci"),
                ("tabItem Barcode", "utf8mb4_bin"),
            ],
            [{"parent": "AA", "idx": 1}],
        ]
    )
    reads = ItemDocumentReads(sql, ("aa", "bb", "canonical"), ["Item Default"])
    assert reads.read_parents() == {"aa": [{"name": "aa"}], "bb": [{"name": "bb"}]}
    assert reads.read_children("Item Barcode", "barcodes", "aa") is None
    assert reads.read_children("Item Default", "item_defaults", "aa") is None
    assert reads.read_children("Item Default", "item_defaults", "bb") is None
    assert sql.call_count == 3


def test_barcode_batch_has_native_zero_and_singleton_results():
    sql = Mock(
        side_effect=[
            [{"name": name} for name in ("empty", "single", "multi")],
            [
                ("tabItem", "utf8mb4_unicode_ci"),
                ("tabItem Barcode", "utf8mb4_unicode_ci"),
            ],
            [
                SimpleNamespace(parent="single", barcode="é"),
                SimpleNamespace(parent="multi", barcode="1"),
                SimpleNamespace(parent="multi", barcode="2"),
            ],
        ]
    )
    reads = ItemDocumentReads(sql, ("empty", "single", "multi"), [])
    assert reads.read_barcodes("empty") == {}
    assert reads.read_barcodes("single") == {"single": ["é"]}
    assert reads.read_barcodes("multi") is None
    assert reads.read_barcodes("missing") is None
    assert sql.call_count == 3
