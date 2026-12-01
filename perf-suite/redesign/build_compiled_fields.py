"""Generate a Cython probe from the exact pinned Frappe method body."""

import argparse
import ast
from pathlib import Path
from textwrap import dedent

from probe_compiled_fields import PINNED_METHOD_SHA256, method_digest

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
    (method,) = (
        node
        for node in controller.body
        if isinstance(node, ast.FunctionDef) and node.name == "get_valid_dict"
    )
    lines = source.splitlines()
    original = "\n".join(lines[method.lineno - 1 : method.end_lineno])
    if method_digest(original) != PINNED_METHOD_SHA256:
        raise ValueError("Unrecognized Frappe field-normalization source")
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
