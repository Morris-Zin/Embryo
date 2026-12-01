"""Rollback-only diagnostic for moving the native series lock after validation."""

from contextlib import ExitStack, contextmanager
from functools import wraps
from time import perf_counter_ns
from traceback import extract_stack
from unittest.mock import patch


class DeferredSeriesUnsupported(RuntimeError):
    """The proposed validation window has an effect or a stale prediction."""


@contextmanager
def measure_series(frappe, *, defer, observations, fence_on_first_effect=False):
    from frappe.model import naming
    from frappe.model.document import Document

    db = frappe.local.db
    native_series = naming.getseries
    native_name = Document.set_new_name
    native_insert = Document.db_insert
    native_execute = db.execute_query
    document = None
    predicted = None
    allocating = False

    if frappe.local.site != "bench-loadtest.localhost" or frappe.conf.db_host != "db":
        raise ValueError("Series measurement requires the isolated fixture")

    @wraps(native_name)
    def name(doc, *args, **kwargs):
        nonlocal document
        if document is None and doc.doctype == "Sales Invoice" and doc.flags.get("khitmee_stock_prelocked"):
            document = doc
        return native_name(doc, *args, **kwargs)

    def allocate(key, digits):
        started = perf_counter_ns()
        counter = native_series(key, digits)
        observations["allocator_ms"] = (perf_counter_ns() - started) / 1e6
        observations["allocated_at"] = perf_counter_ns()
        return counter

    @wraps(native_series)
    def search(key, digits):
        nonlocal predicted
        if document is None:
            return native_series(key, digits)
        if observations.get("allocated_at") or predicted is not None:
            raise DeferredSeriesUnsupported("multiple series allocations")
        if not defer:
            return allocate(key, digits)

        existing = db.sql("SELECT current FROM `tabSeries` WHERE name = %s", (key,))
        if len(existing) != 1 or type(existing[0][0]) is not int:
            raise DeferredSeriesUnsupported("unexpected series counter")
        number = f"{existing[0][0] + 1:0{digits}d}"
        predicted = key, digits, number
        observations["predicted_at"] = perf_counter_ns()
        return number

    def execute(query, values=None):
        if predicted is not None and not allocating:
            normalized = query.upper().lstrip()
            name = document.name
            if (
                not normalized.startswith("SELECT ")
                or "FOR UPDATE" in normalized
                or "LOCK IN SHARE MODE" in normalized
                or "`TABSERIES`" in normalized
                or (name and (name in query or name in repr(values)))
            ):
                kind = normalized.split(maxsplit=1)[0]
                observations["first_dependent_query_callers"] = [
                    f"{frame.filename.rsplit('/', 1)[-1]}:{frame.name}"
                    for frame in extract_stack(limit=12)[:-1]
                ]
                if not fence_on_first_effect:
                    raise DeferredSeriesUnsupported(f"{kind} or dependent read before invoice persistence")
                observations["fence_before"] = kind
                fence()
            else:
                observations["validation_reads"] = observations.get("validation_reads", 0) + 1
        return native_execute(query, values)

    def fence():
        nonlocal predicted, allocating
        key, digits, expected = predicted
        allocating = True
        try:
            actual = allocate(key, digits)
        finally:
            allocating = False
        if actual != expected:
            raise DeferredSeriesUnsupported("series changed during validation")
        predicted = None

    @wraps(native_insert)
    def insert(doc, *args, **kwargs):
        if doc is document and predicted is not None:
            observations["fence_before"] = "document_insert"
            fence()
        return native_insert(doc, *args, **kwargs)

    def boundary(native):
        @wraps(native)
        def guarded(*args, **kwargs):
            if predicted is not None:
                raise DeferredSeriesUnsupported("transaction boundary before series allocation")
            return native(*args, **kwargs)

        return guarded

    with ExitStack() as stack:
        stack.enter_context(patch.object(Document, "set_new_name", name))
        stack.enter_context(patch.object(Document, "db_insert", insert))
        stack.enter_context(patch.object(naming, "getseries", search))
        stack.enter_context(patch.object(db, "execute_query", execute))
        for method in ("begin", "commit", "rollback"):
            stack.enter_context(patch.object(db, method, boundary(getattr(db, method))))
        yield
