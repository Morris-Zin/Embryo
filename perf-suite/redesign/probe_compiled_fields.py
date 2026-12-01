"""Run Frappe's pinned field-normalization routine in a compiled HTTP probe."""

import hashlib
import inspect
import os
from textwrap import dedent
from unittest.mock import patch

PINNED_METHOD_SHA256 = (
    "bfc523624bae94645207ac9afa86fdc5290968d9e3c75a1690f798db6c154b2f"
)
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


def create_application():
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

    def application(environ, start_response):
        if request_kind(environ) != "sale":
            return original(environ, start_response)
        counters = {"compiled": 0}
        replacement = normalization_dispatcher(
            native, normalize, verify=verify, counters=counters
        )
        with patch.object(Document, "get_valid_dict", replacement):
            response = original(environ, start_response)
        print("APP_COMPILED_FIELDS", counters, flush=True)
        return response

    return application
