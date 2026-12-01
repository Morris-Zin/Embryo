"""Probe reusing compiled SQL for pinned Frappe's simple Database.get_values reads."""

import os
import re
import sys
from functools import lru_cache
from unittest.mock import patch

IDENTIFIER = re.compile(r"[A-Za-z_][A-Za-z_0-9]*")
TABLE = re.compile(r"[A-Za-z][A-Za-z 0-9_-]*")
LOOKUP_OPTIONS = {
    "table",
    "fields",
    "filters",
    "order_by",
    "distinct",
    "limit",
    "for_update",
    "skip_locked",
    "wait",
}


def lookup_shape(query):
    if query.keys() != LOOKUP_OPTIONS:
        return None
    table, fields, filters = query["table"], query["fields"], query["filters"]
    order, limit = query["order_by"], query["limit"]
    if not (
        type(table) is str
        and TABLE.fullmatch(table)
        and order in (None, "creation")
        and (limit is None or type(limit) is int and limit == 1)
        and not (query["distinct"] or query["for_update"] or query["skip_locked"])
        and query["wait"] is True
    ):
        return None
    columns = (fields,) if type(fields) is str else fields
    if not (
        type(columns) is tuple
        and 1 <= len(columns) <= 16
        and all(type(field) is str and IDENTIFIER.fullmatch(field) for field in columns)
    ):
        return None
    if type(filters) is str and filters:
        return (table, columns, None, order, limit), (filters,)
    if type(filters) is not dict or not 1 <= len(filters) <= 4:
        return None
    if any(
        type(key) is not str
        or not IDENTIFIER.fullmatch(key)
        or key in ("_assign", "_liked_by")
        or type(value) is not str
        or not value
        for key, value in filters.items()
    ):
        return None
    return (table, columns, tuple(filters), order, limit), tuple(filters.values())


def compile_template(native, shape):
    table, columns, keys, order, limit = shape
    markers = tuple(
        f"KHM_NATIVE_SQL_VALUE_{i}" for i in range(len(keys) if keys else 1)
    )
    query = native(
        table=table,
        fields=columns,
        filters=dict(zip(keys, markers, strict=True)) if keys else markers[0],
        order_by=order,
        limit=limit,
    )
    sql, bindings = query.walk()
    if len(bindings) != len(markers) or set(bindings.values()) != set(markers):
        return None
    if any(marker in sql for marker in markers):
        return None
    return sql, tuple((key, markers.index(value)) for key, value in bindings.items())


class BoundRead:
    __slots__ = ("bindings", "db", "sql")

    def __init__(self, db, template, values):
        self.db = db
        self.sql, slots = template
        self.bindings = {parameter: values[index] for parameter, index in slots}

    def run(self, **options):
        return self.db.sql(self.sql, self.bindings, **options)


def create_application():
    import frappe
    from frappe.app import application
    from frappe.boot import get_additional_filters_from_hooks
    from frappe.database.database import Database
    from frappe.database.query import CORE_DOCTYPES
    from frappe.model import child_table_fields, default_fields, optional_fields
    from frappe.query_builder.builder import Base, MariaDB
    from probe_combined_cashier import create_application as combined_application
    from probe_projected_http import request_kind

    native = Base.get_query
    caller = Database.get_values.__code__
    combined = combined_application()
    verify = os.environ.get("KHM_SQL_TEMPLATE_VERIFY") == "1"
    standard_fields = frozenset(default_fields + optional_fields + child_table_fields)

    def filters_stay_on_root(shape):
        table, _, filter_fields, _, _ = shape
        if table in CORE_DOCTYPES:
            return True
        try:
            meta = frappe.get_meta(table)
        except frappe.DoesNotExistError:
            return False
        return all(
            name in standard_fields or meta.has_field(name)
            for name in filter_fields or ("name",)
        )

    def resolve(environ, start_response):
        if request_kind(environ) is None:
            return application(environ, start_response)

        compile_once = lru_cache(maxsize=128)(
            lambda shape: compile_template(native, shape)
        )
        reads = 0

        def get_query(*args, **options):
            nonlocal reads
            # Only this known call site immediately runs the returned read.
            if (
                args
                or sys._getframe(1).f_code is not caller
                or frappe.local.qb is not MariaDB
            ):
                return native(*args, **options)
            matched = lookup_shape(options)
            if (
                matched is None
                or frappe.flags.get("in_safe_exec")
                or frappe.flags.get("in_render_safe_exec")
                or "=" in get_additional_filters_from_hooks()
            ):
                return native(**options)
            shape, values = matched
            if not filters_stay_on_root(shape):
                return native(**options)
            template = compile_once(shape)
            if template is None:
                return native(**options)
            read = BoundRead(frappe.local.db, template, values)
            if verify and (read.sql, read.bindings) != native(**options).walk():
                raise AssertionError(f"Native SQL template differs for {shape!r}")
            reads += 1
            return read

        with patch.object(Base, "get_query", staticmethod(get_query)):
            response = combined(environ, start_response)
        if reads:
            print(
                f"APP_SQL_READ_TEMPLATE reads={reads} hits={compile_once.cache_info().hits}",
                flush=True,
            )
        return response

    return resolve
