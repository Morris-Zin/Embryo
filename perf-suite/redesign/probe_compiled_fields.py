"""Run Frappe's pinned field-normalization routine in a compiled HTTP probe."""

import hashlib
import inspect
import os
from textwrap import dedent
from unittest.mock import patch

PINNED_METHOD_SHA256 = (
    "bfc523624bae94645207ac9afa86fdc5290968d9e3c75a1690f798db6c154b2f"
)
PINNED_GET_SHA256 = "f48a938496f4e5670228634948b40f0747a511ccbf0cbeefa0efd177082c46a2"
CASHIER_DOCTYPES = frozenset(
    {
        "Sales Invoice",
        "Sales Invoice Item",
        "Sales Invoice Payment",
        "Stock Ledger Entry",
        "GL Entry",
        "Payment Ledger Entry",
        "Item",
    }
)


def method_digest(source):
    return hashlib.sha256(dedent(source).strip().encode()).hexdigest()


def same_fields(left, right):
    return (
        type(left) is type(right)
        and tuple(left) == tuple(right)
        and all(
            type(left[key]) is type(right[key])
            and (left[key] is right[key] or left[key] == right[key])
            for key in left
        )
    )


def normalization_dispatcher(native, compiled, *, verify, counters):
    bindings = native.__globals__

    def normalize(
        doc,
        sanitize=True,
        convert_dates_to_str=False,
        ignore_nulls=False,
        ignore_virtual=False,
    ):
        flags = sanitize, convert_dates_to_str, ignore_nulls, ignore_virtual
        if doc.doctype not in CASHIER_DOCTYPES or any(
            type(flag) is not bool for flag in flags
        ):
            return native(doc, *flags)
        if (
            verify
            and not ignore_virtual
            and any(
                getattr(field, "is_virtual", False)
                for field in doc.meta._fields.values()
            )
        ):
            return native(doc, *flags)
        # Both paths read the current document and metadata for every call.
        result = compiled(doc, bindings, *flags)
        counters["compiled"] += 1
        if verify and not same_fields(result, native(doc, *flags)):
            raise AssertionError(f"Compiled document fields differ for {doc.doctype}")
        return result

    return normalize


def verify_document_get(native, compiled, counters):
    def get(doc, key, filters=None, limit=None, default=None):
        if type(key) is not str or filters is not None or limit is not None:
            return native(doc, key, filters=filters, limit=limit, default=default)
        if type(doc.__dict__) is not dict:
            return native(doc, key, default=default)
        result = compiled(doc, key, default=default)
        if result is not native(doc, key, default=default):
            raise AssertionError(f"Compiled document get differs for {key}")
        counters["get"] += 1
        return result

    return get


def create_application(*, enable_get=False):
    from frappe.model.document import Document
    from probe_projected_http import request_kind

    from probe_sql_read_template import create_application as template_application

    original = template_application()
    native = Document.get_valid_dict
    if method_digest(inspect.getsource(native)) != PINNED_METHOD_SHA256:
        raise RuntimeError(
            "Installed Frappe field normalization differs from the probe source"
        )
    from khm_compiled_fields import SOURCE_SHA256, normalize

    if SOURCE_SHA256 != PINNED_METHOD_SHA256:
        raise RuntimeError("Compiled extension has the wrong Frappe source digest")
    verify = os.environ.get("KHM_COMPILED_FIELDS_VERIFY") == "1"
    if enable_get:
        from khm_compiled_fields import GET_SOURCE_SHA256, document_get, install_get

        native_get = Document.get
        if (
            method_digest(inspect.getsource(native_get)) != GET_SOURCE_SHA256
            or GET_SOURCE_SHA256 != PINNED_GET_SHA256
        ):
            raise RuntimeError(
                "Installed Frappe Document.get differs from the probe source"
            )
        install_get(native_get)

    def application(environ, start_response):
        if request_kind(environ) != "sale":
            return original(environ, start_response)
        counters = {"compiled": 0, "get": 0}
        replacement = normalization_dispatcher(
            native, normalize, verify=verify, counters=counters
        )
        with patch.object(Document, "get_valid_dict", replacement):
            if enable_get:
                get = (
                    verify_document_get(native_get, document_get, counters)
                    if verify
                    else document_get
                )
                with patch.object(Document, "get", get):
                    response = original(environ, start_response)
            else:
                response = original(environ, start_response)
        print("APP_COMPILED_FIELDS", counters, flush=True)
        return response

    return application
