"""Batch pinned MariaDB reads used by Frappe's native Item document loader."""

import os
import re
import sys
from collections import defaultdict
from functools import wraps
from unittest.mock import patch

from probe_combined_cashier import ResolverSnapshot

PARENT = "SELECT * FROM `tabItem` WHERE `name` = %s"
CHILD = re.compile(
    r"SELECT \* FROM `tab([A-Za-z][A-Za-z_0-9 -]*)` WHERE `parent`= %\(parent\)s "
    r"AND `parenttype`= %\(parenttype\)s AND `parentfield`= %\(parentfield\)s ORDER BY `idx` ASC"
)
MAX_CHILD_ROWS = 1000


def group_children(rows, keys):
    """Leave aliases and rows tied on native sort order to the native query."""
    groups = defaultdict(list)
    previous = set()
    ambiguous = set()
    for row in rows:
        key = row["parent"]
        if key not in keys:
            return None
        identity = key, row["idx"]
        if identity in previous:
            ambiguous.add(key)
        previous.add(identity)
        groups[key].append(row)
    return {key: None if key in ambiguous else groups[key] for key in keys}


class ItemDocumentReads:
    def __init__(self, sql, codes, children):
        self.sql = sql
        self.codes = codes
        self.child_tables = tuple(
            f"tab{child}" for child in sorted(set(children) | {"Item Barcode"})
        )
        self.parents = None
        self.children = {}
        self.barcodes = None
        self.collations = None

    def read_parents(self):
        if self.parents is None:
            rows = self.sql(
                "SELECT * FROM `tabItem` WHERE `name` IN %s",
                (self.codes,),
                as_dict=True,
            )
            keys = frozenset(self.codes)
            self.parents = {row["name"]: [row] for row in rows if row["name"] in keys}
        return self.parents

    def compatible_parent_column(self, child):
        if self.collations is None:
            self.collations = dict(
                self.sql(
                    "SELECT table_name, collation_name FROM information_schema.columns "
                    "WHERE table_schema = DATABASE() AND "
                    "((table_name = 'tabItem' AND column_name = 'name') OR "
                    "(table_name IN %s AND column_name = 'parent'))",
                    (self.child_tables,),
                )
            )
        parent = self.collations.get("tabItem")
        return parent is not None and parent == self.collations.get(f"tab{child}")

    def read_children(self, child, field, key):
        identity = child, field
        keys = self.read_parents().keys()
        if key not in keys:
            return None
        if identity not in self.children:
            groups = None
            if self.compatible_parent_column(child):
                rows = self.sql(
                    f"SELECT * FROM `tab{child}` WHERE `parent` IN %(parents)s "
                    "AND `parenttype` = 'Item' AND `parentfield` = %(field)s "
                    f"ORDER BY `parent`, `idx` LIMIT {MAX_CHILD_ROWS + 1}",
                    {"parents": tuple(keys), "field": field},
                    as_dict=True,
                )
                if len(rows) <= MAX_CHILD_ROWS:
                    groups = group_children(rows, keys)
            self.children[identity] = groups
        groups = self.children[identity]
        return groups.get(key) if groups is not None else None

    def read_barcodes(self, key):
        keys = self.read_parents().keys()
        if key not in keys or not self.compatible_parent_column("Item Barcode"):
            return None
        if self.barcodes is None:
            rows = self.sql(
                "SELECT `parent`, `barcode` FROM `tabItem Barcode` WHERE `parent` IN %s "
                f"LIMIT {MAX_CHILD_ROWS + 1}",
                (tuple(keys),),
                as_dict=True,
            )
            groups = {name: [] for name in keys}
            if len(rows) <= MAX_CHILD_ROWS and all(
                row.parent in groups for row in rows
            ):
                for row in rows:
                    groups[row.parent].append(row.barcode)
                self.barcodes = {
                    name: values for name, values in groups.items() if len(values) <= 1
                }
            else:
                self.barcodes = {}
        values = self.barcodes.get(key)
        if values is None:
            return None
        return {key: values.copy()} if values else {}


def item_document_patch(frappe, verify, counters):
    from erpnext.controllers.accounts_controller import AccountsController
    from erpnext.stock import get_item_details
    from frappe.boot import get_additional_filters_from_hooks
    from frappe.model.document import Document

    native = AccountsController.set_missing_item_details
    native_barcodes = get_item_details.get_barcode_data
    parent_loader = Document.load_from_db.__code__
    child_loader = Document._load_child_table_from_db.__code__

    @wraps(native)
    def resolve(doc, *args, **kwargs):
        if (
            doc.doctype != "Sales Invoice"
            or not doc.flags.get("khitmee_stock_prelocked")
            or frappe.local.db.db_type != "mariadb"
        ):
            return native(doc, *args, **kwargs)
        codes = tuple(
            dict.fromkeys(row.item_code for row in doc.items if row.item_code)
        )
        if not 2 <= len(codes) <= 200:
            return native(doc, *args, **kwargs)
        db = frappe.local.db
        sql = db.sql
        if sql("SELECT @@tx_isolation, @@autocommit")[0] != ("REPEATABLE-READ", 0):
            return native(doc, *args, **kwargs)
        tables = frappe.get_meta("Item")._table_doctypes
        snapshot = ResolverSnapshot(db)
        reads = ItemDocumentReads(sql, codes, tables.values())
        actor = frappe.session.user

        def read(query, *bound, **options):
            # The known loaders read plain SELECT results and immediately build native documents.
            # Invalidate on session/transaction SQL even if it bypasses the DB boundary methods.
            caller = sys._getframe(1).f_code
            result = None
            kind = None
            if (
                caller in (parent_loader, child_loader)
                and type(query) is str
                and len(bound) == 1
                and options == {"as_dict": True}
                and snapshot.usable()
                and frappe.session.user == actor
            ):
                (values,) = bound
                statement = " ".join(query.split())
                if (
                    caller is parent_loader
                    and statement == PARENT
                    and type(values) is str
                ):
                    if values in codes:
                        kind = "parents"
                        result = reads.read_parents().get(values)
                elif (
                    caller is child_loader
                    and (match := CHILD.fullmatch(statement))
                    and type(values) is dict
                    and values.keys() == {"parent", "parenttype", "parentfield"}
                    and values["parenttype"] == "Item"
                    and tables.get(values["parentfield"]) == match[1]
                ):
                    kind = "children"
                    result = reads.read_children(
                        match[1], values["parentfield"], values["parent"]
                    )
            if result is None:
                if (
                    type(query) is not str
                    or query.lstrip().partition(" ")[0].upper() != "SELECT"
                ):
                    snapshot.invalidate()
                return sql(query, *bound, **options)
            if verify and result != sql(query, *bound, **options):
                raise AssertionError(
                    f"Native Item document {kind} differ from the batch"
                )
            counters[kind] += 1
            return [row.copy() for row in result]

        def barcodes(items_list=None, item_code=None):
            if (
                type(items_list) is list
                and len(items_list) == 1
                and item_code is None
                and snapshot.usable()
                and frappe.session.user == actor
                and not frappe.flags.get("in_safe_exec")
                and not frappe.flags.get("in_render_safe_exec")
                and "=" not in get_additional_filters_from_hooks()
            ):
                result = reads.read_barcodes(items_list[0].item_code)
                if result is not None:
                    if verify and result != native_barcodes(items_list, item_code):
                        raise AssertionError(
                            "Native Item barcode result differs from the batch"
                        )
                    counters["barcodes"] += 1
                    return result
            return native_barcodes(items_list, item_code)

        with (
            snapshot.watch_boundaries(),
            patch.object(db, "sql", read),
            patch.object(get_item_details, "get_barcode_data", barcodes),
        ):
            return native(doc, *args, **kwargs)

    return patch.object(AccountsController, "set_missing_item_details", resolve)


def create_application():
    import frappe
    from probe_projected_http import request_kind
    from probe_sql_read_template import create_application as create_template

    application = create_template()
    verify = os.environ.get("KHM_ITEM_DOCUMENT_BATCH_VERIFY") == "1"

    def instrument(environ, start_response):
        if request_kind(environ) != "sale":
            return application(environ, start_response)
        counters = dict.fromkeys(("parents", "children", "barcodes"), 0)
        with item_document_patch(frappe, verify, counters):
            response = application(environ, start_response)
        if any(counters.values()):
            print("APP_ITEM_DOCUMENT_BATCH", counters, flush=True)
        return response

    return instrument
