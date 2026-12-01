"""Compare the compiled method with native Frappe in the pinned ERPNext image."""

import datetime as dt
import inspect
import itertools
import random
from collections import Counter
from time import process_time
from types import SimpleNamespace

from frappe.model.document import Document
from khm_compiled_fields import SOURCE_SHA256, normalize

from probe_compiled_fields import PINNED_METHOD_SHA256, method_digest, same_fields


class Meta:
    def __init__(self, fields):
        self._fields = fields

    def get_valid_fields(self):
        return tuple(self._fields)


class Record:
    def __init__(self, fields, values, masked_fields=()):
        self.flags = {"masked_fieldnames": masked_fields}
        self.meta = Meta(fields)
        self.permitted_fieldnames = {"virtual"}
        self.__dict__.update(values)

    def _evaluate_virtual_field_options(self, options):
        return {"options": options}


def fixtures():
    rng = random.Random(20261201)
    blanks = (None, "", " ", 0, -4, 1, 1.25, "6", "2.51", "unicode\u03b2", True, False)
    fieldtypes = {
        "Data": (*blanks, dt.date(2026, 8, 12)),
        "Check": blanks,
        "Int": blanks,
        "Currency": blanks,
        "Float": blanks,
        "Read Only": blanks,
        "JSON": (*blanks, {"exact": 5, "list": [1, 2]}),
        "Date": (None, "", dt.date(2026, 9, 4)),
        "Datetime": (None, "", dt.datetime(2026, 12, 1, 8, 0, 5, 52_000)),
        "Table": (None, [], [{"idx": 1}]),
    }
    for trial in range(128):
        values, fields, masked = {}, {"name": None}, []
        for index in range(92):
            fieldtype = rng.choice(tuple(fieldtypes))
            key = f"field_{index}"
            fields[key] = SimpleNamespace(
                fieldtype=fieldtype,
                unique=bool(rng.randrange(12) == 0),
                is_virtual=False,
                not_nullable=bool(rng.randrange(12) == 0),
                default=rng.choice((None, 0, "default")),
            )
            if rng.randrange(12) != 0:
                values[key] = rng.choice(fieldtypes[fieldtype])
            if rng.randrange(12) == 0:
                masked.append(key)
                values[key] = "XXXXXXXX"
        fields["virtual"] = SimpleNamespace(
            fieldtype="JSON", is_virtual=True, options=trial + 1
        )
        yield Record(fields, values, tuple(masked))


def main():
    native = Document.get_valid_dict
    assert (
        method_digest(inspect.getsource(native))
        == SOURCE_SHA256
        == PINNED_METHOD_SHA256
    )

    def compiled(doc, *flags):
        return normalize(doc, native.__globals__, *flags)

    records = list(fixtures())
    for doc in records:
        for flags in itertools.product((False, True), repeat=4):
            expected = native(doc, *flags)
            actual = compiled(doc, *flags)
            assert same_fields(expected, actual), (flags, expected, actual)
    doc = records[0]
    doc.field_0 = 14
    doc.meta._fields["extra"] = SimpleNamespace(fieldtype="Int", is_virtual=False)
    doc.extra = "22"
    assert same_fields(native(doc), compiled(doc, True, False, False, False))

    repeat = 250
    measurements = Counter()
    for compare in ((native, compiled), (compiled, native)):
        for operation in compare:
            start = process_time()
            for _ in range(repeat):
                for doc in records:
                    operation(doc, True, True, False, True)
            measurements[operation.__name__] += process_time() - start
    print(
        f"Matched {len(records) * 16 + 1} field dictionaries. CPU seconds: {dict(measurements)}"
    )


if __name__ == "__main__":
    main()
