"""Count committed row changes from a decoded MariaDB row binlog.

Pipe mariadb-binlog --base64-output=DECODE-ROWS --verbose to this program.
It reports table and operation counts without storing row values.
"""

import argparse
import json
import re
import sys
from collections import Counter

ROW = re.compile(r"^### (INSERT INTO|UPDATE|DELETE FROM) `([^`]+)`\.`([^`]+)`$")
VOUCHER_TABLES = {
    "tabSales Invoice": "sale",
    "tabStock Entry": "transfer",
    "tabPurchase Receipt": "purchase_receipt",
    "tabPurchase Invoice": "purchase_invoice",
}


def transactions(binlog, database):
    pending = None
    for raw_line in binlog:
        line = raw_line.strip()
        if line == "START TRANSACTION":
            if pending is not None:
                raise ValueError(
                    "Binlog begins a transaction before closing the preceding transaction"
                )
            pending = {}
        elif line.startswith("### ") and not line.startswith(
            ("### SET", "### WHERE", "###   ")
        ):
            match = ROW.fullmatch(line)
            if match is None or pending is None:
                raise ValueError(
                    "Unexpected row event or incomplete transaction boundary"
                )
            action, schema, table = match.groups()
            if schema == database:
                action = action.split()[0].lower()
                pending.setdefault(table, Counter())[action] += 1
        elif line.startswith(("COMMIT", "ROLLBACK")) and pending is not None:
            if line.startswith("COMMIT") and pending:
                yield pending
            pending = None
    if pending is not None:
        raise ValueError("Binlog ends with an incomplete transaction")


def summarize(binlog, database):
    changes = {}
    other = []
    for write_set in transactions(binlog, database):
        vouchers = [
            kind
            for table, kind in VOUCHER_TABLES.items()
            for _ in range(write_set.get(table, {}).get("insert", 0))
        ]
        if len(vouchers) == 1:
            changes.setdefault(vouchers[0], []).append(write_set)
        elif not vouchers:
            other.append(write_set)
        else:
            raise ValueError("Expected one stock voucher per measured transaction")
    if set(changes) != set(VOUCHER_TABLES.values()):
        raise ValueError(
            "Expected committed examples of all four seasonal voucher types"
        )
    return {"voucher_transactions": changes, "other_transactions": other}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("database")
    args = parser.parse_args()
    print(json.dumps(summarize(sys.stdin, args.database), indent=2, sort_keys=True))
