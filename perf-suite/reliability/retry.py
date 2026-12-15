import json
import sys
import time
from pathlib import Path

from bench import LANE, SALE, Employee, Log, rows
from ledger import audit, balances, snapshot


def count():
    return int(rows("edge", "select count(*) from `tabSales Invoice`")[0][0])


def run(log, source):
    if not LANE:
        raise RuntimeError("Use a dedicated candidate lane")
    with (source / "events.jsonl").open() as events:
        failures = [
            e
            for e in map(json.loads, events)
            if e.get("method") == SALE and e["status"] == 500
        ]
    prefixes = (f"load-{LANE}-", f"lane{LANE}-s")
    if not failures or any(
        e["arm"] != "edge"
        or not e["step"].startswith(prefixes)
        or e["step"] != e["request"]["client_voucher_id"]
        for e in failures
    ):
        raise ValueError("No failed checkouts from this lane")
    users = {}
    refs = []
    before = balances("edge")
    initial = count()
    for event in failures:
        actor = event["employee"]
        if actor not in users:
            if len(users) >= 6:
                time.sleep(2.6)
            users[actor] = Employee("edge", actor, log)
        user = users[actor]

        def retry(user=user, event=event):
            return user.call(event["step"], SALE, event["request"])["voucher_no"]

        first = retry()
        if first != retry():
            raise ValueError("retry changed voucher")
        refs.append(first)
    docs = snapshot("edge", refs, True)
    errors = audit("edge", before, docs)
    if len(set(refs)) != len(refs) or any(
        not docs.get(ref, {}).get("Sales Invoice") for ref in refs
    ):
        errors.append("missing or shared reference")
    delta = count() - initial
    log.save("summary", {"refs": refs, "added": delta, "errors": errors})
    return int(bool(errors or delta != len(refs)))


if __name__ == "__main__":
    raise SystemExit(run(Log(sys.argv[1]), Path(sys.argv[2])))
