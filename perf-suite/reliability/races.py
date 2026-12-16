import sys
import threading
from concurrent.futures import ThreadPoolExecutor
from itertools import permutations

from bench import LANE, PROJECTS, Employee, Log, item, sale
from journeys import GET, INSERT, SHOP, TARGET, move, purchase
from ledger import audit, balances, snapshot
from paired import catalog, submit


def race(*jobs):
    gate = threading.Barrier(len(jobs))

    def execute(fn):
        gate.wait(timeout=10)
        try:
            return fn()
        except RuntimeError as err:
            return {"rejection": str(err)[:500]}

    with ThreadPoolExecutor(len(jobs)) as pool:
        return list(pool.map(execute, jobs))


def run(log, key):
    if not LANE:
        raise RuntimeError("requires disposable lane")
    prices = catalog()

    def test(arm):
        team = [Employee(arm, f"cashier{i}", log) for i in range(4)]
        buyer = Employee(arm, "purchasing1", log)
        warehouse = Employee(arm, "warehouse1", log)
        other = Employee(arm, "purchasing2", log)
        start = balances(arm)
        evidence = {}
        errors = []
        refs = []

        def verify_rejections(steps, expected, count):
            actual = [
                (event["status"], event.get("error"))
                for event in log.events
                if event["arm"] == arm
                and event["step"] in steps
                and event["status"] != 200
            ]
            if actual != [(417, expected)] * count:
                errors.append(["unexpected rejection", expected, actual])

        scarce = next(
            code
            for wh, code in sorted(start)
            if wh == SHOP and start[wh, code][0] == 1 and code in prices
        )
        evidence["scarce"] = scarce

        def last(i):
            intent = key + "last" + str(i)
            return submit(team[i], intent, sale(intent, 1, [item(scarce)]), prices)

        result = race(*(lambda i=i: last(i) for i in range(4)))
        evidence["last"] = result
        verify_rejections(
            {key + "last" + str(i) for i in range(4)}, "NegativeStockError", 3
        )
        winners = [n for n in result if isinstance(n, str)]
        if len(winners) != 1:
            errors.append("last unit winners")
        refs.extend(winners)
        if arm == "edge":
            p = sale(key + "double", 2, [item("KM-00032")])
            responses = race(
                *(lambda: submit(team[0], "double", p, prices) for _ in range(6))
            )
            evidence["double"] = responses
            distinct = {n for n in responses if isinstance(n, str)}
            if len(distinct) != 1 or len({str(r) for r in responses}) != 1:
                errors.append("duplicate responses")
            refs.extend(distinct)
        draft = purchase("Purchase Receipt", "KM-00036")
        draft["docstatus"] = 0
        doc = buyer.call("draft", INSERT, {"doc": draft})

        def edit(user, qty):
            changed = dict(
                doc, items=[dict(doc["items"][0], qty=qty, received_qty=qty)]
            )
            return user.call("edit", "frappe.client.save", {"doc": changed})["items"][
                0
            ]["qty"]

        edits = race(lambda: edit(buyer, 4), lambda: edit(other, 5))
        evidence["edits"] = edits
        verify_rejections({"edit"}, "TimestampMismatchError", 1)
        current = buyer.call(
            "inspect", GET, {"doctype": "Purchase Receipt", "name": doc["name"]}
        )
        evidence["final_qty"] = current["items"][0]["qty"]
        success = [v for v in edits if isinstance(v, (int, float))]
        if success != [evidence["final_qty"]]:
            errors.append("stale edit")
        overlap = "KM-00038"
        receipt = purchase("Purchase Receipt", overlap, qty=7, rate=12.345)

        def receive():
            return buyer.call("mix-buy", INSERT, {"doc": receipt})["name"]

        mixed = race(
            lambda: submit(
                team[1], "mix-sale", sale(key + "sale", 1, [item(overlap, 2)]), prices
            ),
            lambda: move(warehouse, key + "move", [item(overlap, 3)]),
            receive,
        )
        evidence["mixed"] = mixed
        committed = {n: q for n, q in zip(mixed, (-2, -3, 7)) if isinstance(n, str)}
        refs.extend(committed)
        if len(committed) != 3:
            errors.append("incomplete overlap")
        docs = snapshot(arm, refs)
        observed = {
            name: next(r[5] for r in docs[name]["Stock Ledger Entry"] if r[1] == SHOP)
            for name in committed
        }
        allowed = []
        for order in permutations(committed):
            qty = start[SHOP, overlap][0]
            for name in order:
                qty += committed[name]
                if observed[name] != qty:
                    break
            else:
                allowed.append(order)
        evidence.update(serializations=allowed, observed=observed)
        if not allowed:
            errors.append("impossible stock serialization")
        errors.extend(audit(arm, start, docs))
        after = balances(arm)
        evidence.update(
            final=[after[wh, overlap] for wh in (SHOP, TARGET)], errors=errors
        )
        if after[SHOP, scarce][0] != 0:
            errors.append("last unit unavailable")
        log.save(arm, {"docs": docs, "result": evidence})
        return evidence

    with ThreadPoolExecutor(2) as pool:
        stock, edge = pool.map(test, PROJECTS)
    log.save("summary", {"stock": stock, "edge": edge})
    return int(
        bool(stock["errors"] or edge["errors"] or stock["scarce"] != edge["scarce"])
    )


if __name__ == "__main__":
    raise SystemExit(run(Log(sys.argv[1]), sys.argv[2]))
