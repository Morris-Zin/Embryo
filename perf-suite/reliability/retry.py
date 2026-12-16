import json
import sys
import time
from pathlib import Path

from bench import LANE, SALE, Employee, Log, rows
from intents import intent_key, sale_references
from ledger import audit, balances, invariants, snapshot


def count():
    return int(rows("edge", "select count(*) from `tabSales Invoice`")[0][0])


def failed_sales(source):
    failures = {}
    prefixes = (f"load-{LANE}-", f"lane{LANE}-s")
    with (source / "events.jsonl").open() as events:
        for event in map(json.loads, events):
            if event.get("method") != SALE or event["status"] != 500:
                continue
            voucher = event["request"]["client_voucher_id"]
            if (
                event["arm"] != "edge"
                or not voucher.startswith(prefixes)
                or event["step"] not in (voucher, voucher + "-retry")
            ):
                raise ValueError("Unknown checkout or wrong lane")
            failures[intent_key(event)] = event
    if not failures:
        raise ValueError("No failed checkouts from this lane")
    existing = sale_references()
    with (source / "events.jsonl").open() as events:
        for event in map(json.loads, events):
            if event.get("method") != SALE:
                continue
            key = intent_key(event)
            if key not in failures:
                continue
            if event["request"] != failures[key]["request"]:
                raise ValueError(f"Changed checkout payload for {key}")
            if event["status"] == 200 and (
                not event.get("name") or existing.get(key) != event["name"]
            ):
                raise ValueError(f"Missing or changed acknowledged sale for {key}")
    return failures, {k: existing[k] for k in failures if k in existing}


def run(log, source):
    if not LANE:
        raise RuntimeError("Use a dedicated candidate lane")
    failures, existing = failed_sales(source)
    users = {}
    refs = []
    new_refs = []
    original = snapshot("edge", list(existing.values()), True)
    before = balances("edge")
    initial = count()
    for key, event in failures.items():
        actor = event["employee"]
        if actor not in users:
            if len(users) >= 6:
                time.sleep(2.6)
            users[actor] = Employee("edge", actor, log)
        user = users[actor]

        def retry(user=user, event=event):
            return user.call(event["step"], SALE, event["request"])["voucher_no"]

        first = retry()
        if first != retry() or first != existing.get(key, first):
            raise ValueError("retry changed voucher")
        if key not in existing:
            new_refs.append(first)
        refs.append(first)
    docs = snapshot("edge", refs, True)
    errors = audit("edge", before, {r: docs[r] for r in new_refs if r in docs})
    for ref in existing.values():
        errors.extend([ref, error] for error in invariants(docs.get(ref, {})))
        if not original.get(ref) or docs.get(ref) != original[ref]:
            errors.append([ref, "existing sale changed during replay"])
    if len(set(refs)) != len(refs) or any(
        not docs.get(ref, {}).get("Sales Invoice") for ref in refs
    ):
        errors.append("missing or shared reference")
    delta = count() - initial
    if delta != len(new_refs):
        errors.append(["invoice count delta", len(new_refs), delta])
    log.save(
        "summary",
        {"refs": refs, "added": delta, "existing": len(existing), "errors": errors},
    )
    return int(bool(errors))


if __name__ == "__main__":
    raise SystemExit(run(Log(sys.argv[1]), Path(sys.argv[2])))
