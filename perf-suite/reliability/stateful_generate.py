import argparse
import json
import random
import sys
from dataclasses import replace
from datetime import time
from decimal import ROUND_FLOOR, Decimal
from pathlib import Path

TOOLS = Path(__file__).parents[2] / "tools"
if str(TOOLS) not in sys.path:
    sys.path.insert(0, str(TOOLS))

from verify.packs.erpnext.protocol import Cancel, Receipt, Return, Sale


def decimal_text(value):
    return format(value, "f")


def line_json(line):
    return {
        "item_code": line.item_code,
        "qty": decimal_text(line.qty),
        "rate": decimal_text(line.rate),
        "uom": line.uom,
        "conversion_factor": decimal_text(line.conversion_factor),
        "discount_amount": decimal_text(line.discount_amount),
    }


def operation_json(operation):
    if isinstance(operation, Sale):
        return {
            "type": "sale",
            "ref": operation.ref,
            "warehouse": operation.warehouse,
            "posting": operation.posting.isoformat(),
            "lines": [line_json(line) for line in operation.lines],
        }
    if isinstance(operation, Return):
        return {
            "type": "return",
            "ref": operation.ref,
            "against_ref": operation.against_ref,
            "posting": operation.posting.isoformat(),
            "lines": [line_json(line) for line in operation.lines],
        }
    if isinstance(operation, Receipt):
        return {
            "type": "receipt",
            "ref": operation.ref,
            "warehouse": operation.warehouse,
            "posting": operation.posting.isoformat(),
            "item_code": operation.item_code,
            "qty": decimal_text(operation.qty),
            "rate": decimal_text(operation.rate),
        }
    if isinstance(operation, Cancel):
        return {"type": "cancel", "ref": operation.ref}
    raise TypeError(type(operation).__name__)


def precision_edge(amount):
    return amount != amount.quantize(Decimal("0.01"))


def line_quantities(lines):
    quantities = {}
    for line in lines:
        quantities[line.item_code] = quantities.get(line.item_code, Decimal(0)) + line.qty
    return quantities


def project_fixture_sequence(sequence):
    sales = {}
    returned = {}
    projected = []
    for operation in sequence:
        if isinstance(operation, Sale):
            lines = tuple(
                replace(line, uom="Nos", conversion_factor=Decimal(1))
                for line in operation.lines
            )
            operation = replace(operation, lines=lines)
            sales[operation.ref] = operation
            returned[operation.ref] = {}
        elif isinstance(operation, Return):
            sale = sales[operation.against_ref]
            sold = line_quantities(sale.lines)
            prior = returned[operation.against_ref]
            lines = []
            for line in operation.lines:
                remaining = sold[line.item_code] - prior.get(line.item_code, Decimal(0))
                if remaining <= 0:
                    continue
                qty = max(
                    Decimal(1),
                    line.qty.to_integral_value(rounding=ROUND_FLOOR),
                )
                qty = min(qty, remaining)
                discount = line.discount_amount * qty / line.qty
                lines.append(
                    replace(
                        line,
                        qty=qty,
                        uom="Nos",
                        conversion_factor=Decimal(1),
                        discount_amount=discount,
                    )
                )
                prior[line.item_code] = prior.get(line.item_code, Decimal(0)) + qty
            if not lines:
                continue
            operation = replace(operation, lines=tuple(lines))
        projected.append(operation)
    return tuple(projected)


def fixture_coverage_classes(sequence):
    observed = set()
    sales = {}
    receipt_rates = {}
    latest_posting = None
    boundary_times = (time(0, 0, 0), time(23, 59, 59))
    for operation in sequence:
        posting = getattr(operation, "posting", None)
        if posting is not None:
            if posting.microsecond == 0 and posting.time() in boundary_times:
                observed.add("day_boundary")
            if latest_posting is not None and posting < latest_posting:
                observed.add("backdated")
            if latest_posting is None or posting > latest_posting:
                latest_posting = posting
        if isinstance(operation, Receipt):
            if precision_edge(operation.rate):
                observed.add("precision_edge")
            key = (operation.item_code, operation.warehouse)
            if key in receipt_rates and receipt_rates[key] != operation.rate:
                observed.add("valuation_change")
            receipt_rates[key] = operation.rate
        elif isinstance(operation, Sale):
            observed.add("sale")
            if len(operation.lines) > 1:
                observed.add("multi_line")
            if any(
                precision_edge(line.rate) or precision_edge(line.discount_amount)
                for line in operation.lines
            ):
                observed.add("precision_edge")
            sales[operation.ref] = operation
        elif isinstance(operation, Return):
            sale = sales[operation.against_ref]
            full = line_quantities(operation.lines) == line_quantities(sale.lines)
            observed.add("full_return" if full else "partial_return")
            if any(
                precision_edge(line.rate) or precision_edge(line.discount_amount)
                for line in operation.lines
            ):
                observed.add("precision_edge")
        elif isinstance(operation, Cancel):
            observed.add("cancel")
    return frozenset(observed)

def generate(seed, min_size, max_size, minimum_classes):
    from hypothesis import HealthCheck, Phase, find, settings
    from verify.packs.erpnext.strategies import operations

    random.seed(seed)
    value = find(
        operations(min_size=min_size, max_size=max_size),
        lambda drawn: len(project_fixture_sequence(drawn[0])) >= min_size
        and len(fixture_coverage_classes(project_fixture_sequence(drawn[0]))) >= minimum_classes,
        settings=settings(
            max_examples=100,
            database=None,
            deadline=30_000,
            phases=[Phase.generate],
            suppress_health_check=list(HealthCheck),
        ),
        random=random.Random(seed),
    )
    sequence, _ = value
    sequence = project_fixture_sequence(sequence)
    classes = fixture_coverage_classes(sequence)
    serialized = [operation_json(operation) for operation in sequence]
    sale_warehouses = {
        operation.ref: operation.warehouse for operation in sequence if isinstance(operation, Sale)
    }
    for row in serialized:
        if row["type"] == "return":
            row["warehouse"] = sale_warehouses[row["against_ref"]]
    return {
        "schema_version": 1,
        "seed": seed,
        "generator": "hypothesis verify.packs.erpnext.strategies.operations",
        "fixture_projection": {
            "uom": "Nos",
            "conversion_factor": "1",
            "quantities": "positive integers no greater than the transformed sale remainder",
        },
        "coverage_classes": sorted(classes),
        "operations": serialized,
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("output")
    parser.add_argument("seed", type=int)
    parser.add_argument("--min-size", type=int, default=24)
    parser.add_argument("--max-size", type=int, default=32)
    parser.add_argument("--minimum-classes", type=int, default=5)
    args = parser.parse_args()
    artifact = generate(args.seed, args.min_size, args.max_size, args.minimum_classes)
    Path(args.output).parent.mkdir(parents=True, exist_ok=True)
    Path(args.output).write_text(json.dumps(artifact, indent=2) + "\n")
    print(
        f"seed={args.seed} operations={len(artifact['operations'])} classes={len(artifact['coverage_classes'])}"
    )
