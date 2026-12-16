import argparse
import json
import random
import sys
from datetime import datetime
from decimal import Decimal
from pathlib import Path

from hypothesis import HealthCheck, Phase, find, settings

from verify.packs.erpnext.protocol import Cancel, Receipt, Return, Sale
from verify.packs.erpnext.strategies import operations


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


def generate(seed, min_size, max_size, minimum_classes):
    random.seed(seed)
    value = find(
        operations(min_size=min_size, max_size=max_size),
        lambda drawn: len(drawn[1]) >= minimum_classes,
        settings=settings(
            max_examples=100,
            database=None,
            deadline=30_000,
            phases=[Phase.generate],
            suppress_health_check=list(HealthCheck),
        ),
        random=random.Random(seed),
    )
    sequence, classes = value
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
