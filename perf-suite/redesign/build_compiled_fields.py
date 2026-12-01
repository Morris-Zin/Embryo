"""Generate a Cython probe from the exact pinned Frappe method body."""

import argparse
import ast
from pathlib import Path
from textwrap import dedent

from probe_compiled_fields import PINNED_GET_SHA256, PINNED_METHOD_SHA256, method_digest

BINDINGS = (
    "_dict",
    "frappe",
    "table_fields",
    "cint",
    "json",
    "float_like_fields",
    "flt",
    "cstr",
    "datetime_fields",
    "DatetimeTypes",
    "get_not_null_defaults",
    "_",
    "is_a_property",
)


def render(source):
    (controller,) = (
        node
        for node in ast.parse(source).body
        if isinstance(node, ast.ClassDef) and node.name == "Document"
    )
    methods = {
        node.name: node for node in controller.body if isinstance(node, ast.FunctionDef)
    }
    lines = source.splitlines()
    for name, digest in (
        ("get_valid_dict", PINNED_METHOD_SHA256),
        ("get", PINNED_GET_SHA256),
    ):
        method = methods[name]
        original = "\n".join(lines[method.lineno - 1 : method.end_lineno])
        if method_digest(original) != digest:
            raise ValueError(f"Unrecognized Frappe Document.{name} source")
    method = methods["get_valid_dict"]
    method_body = dedent(
        "\n".join(lines[method.body[0].lineno - 1 : method.end_lineno])
    ).expandtabs(4)
    return "\n".join(
        (
            f"SOURCE_SHA256 = {PINNED_METHOD_SHA256!r}",
            "",
            "def normalize(self, dict bindings, sanitize, convert_dates_to_str, ignore_nulls, ignore_virtual):",
            *(f"    {name} = bindings[{name!r}]" for name in BINDINGS),
            *("    " + line if line else "" for line in method_body.splitlines()),
            "",
            f"GET_SOURCE_SHA256 = {PINNED_GET_SHA256!r}",
            "cdef object native_get",
            "",
            "def install_get(native):",
            "    global native_get",
            "    native_get = native",
            "",
            "def document_get(self, key, filters=None, limit=None, default=None):",
            "    cdef dict fields",
            "    if type(key) is str and filters is None and limit is None:",
            "        current = self.__dict__",
            "        if type(current) is dict:",
            "            fields = current",
            "            return fields.get(key, default)",
            "        return current.get(key, default)",
            "    return native_get(self, key, filters=filters, limit=limit, default=default)",
            "",
        )
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("frappe_document", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    args.output.write_text(render(args.frappe_document.read_text()), encoding="utf-8")


if __name__ == "__main__":
    main()
