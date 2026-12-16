import argparse
import json
import random
import subprocess
import time
from collections import Counter, defaultdict
from concurrent.futures import ThreadPoolExecutor
from decimal import Decimal

from admission import REOPEN_BUDGET_SECONDS, parse_retry_after, retry_delay_seconds
from bench import (
    HERE,
    LANE,
    PROJECTS,
    SALE,
    SALE_STATUS,
    SEARCH,
    Employee,
    Log,
    inventory,
    item,
    rows,
    sale,
)
from employees import COMPANY
from ledger import audit, balances, compare, snapshot


def stock_doc(p, prices):
    wh = p["warehouse"]
    amount = sum(prices[r["item_code"]] * r["qty"] for r in p["items"])
    payments = (
        [{"mode_of_payment": "Cash", "account": "Cash - KMD", "amount": float(amount)}]
        if p["payment_mode"]
        else []
    )
    return {
        "doctype": "Sales Invoice",
        "docstatus": 1,
        "company": COMPANY,
        "currency": "USD",
        "conversion_rate": 1,
        "price_list_currency": "USD",
        "customer": p["customer"],
        "selling_price_list": p["price_list"],
        "set_warehouse": wh,
        "update_stock": 1,
        "items": [dict(r, warehouse=wh) for r in p["items"]],
        "is_pos": int(bool(payments)),
        "payments": payments,
    }


def catalog():
    return {
        code: Decimal(price)
        for code, price in rows(
            "stock",
            "select item_code,price_list_rate from `tabItem Price` where price_list='Standard Selling'",
        )
    }


def generate(seed, count, directory, wide):
    path = directory / "draws.jsonl"
    with path.open("w") as out:
        subprocess.run(
            ["node", HERE / "history.mjs", str(seed), str(count)],
            stdout=out,
            check=True,
        )
    rng = random.Random(seed)
    sizes = ([10] * 60 + [50] * 36 + [200] * 4) * (count // 100)
    if wide:
        rng.shuffle(sizes)
    with path.open() as data:
        for i, line in enumerate(data):
            draw = json.loads(line)["value"]
            if wide:
                draw["items"] = [
                    {"rank": rank, "qty": 1}
                    for rank in rng.sample(range(250), sizes[i])
                ]
            yield f"lane{LANE}-s{seed}-{i}", draw


def submit(user, step, p, prices):
    if user.arm == "edge":
        return user.call(step, SALE, p)["voucher_no"]
    result = user.call(step, "frappe.client.insert", {"doc": stock_doc(p, prices)})
    if result["docstatus"] != 1:
        raise ValueError("unsubmitted")
    return result["name"]


def resolve(step, draw, products, offset):
    basket = Counter()
    for line in draw["items"]:
        code = products[(offset + line["rank"]) % len(products)][0]
        basket[code] += line["qty"]
    payload = sale(
        step,
        draw["branch"],
        [item(c, q) for c, q in basket.items()],
        draw["customer"],
        cash=draw["action"] in (1, 2, 4),
    )
    first = (offset + draw["items"][0]["rank"]) % len(products)
    return payload, products[first][2]


def reopen_read(user, step, p, name):
    if user.arm == "edge":
        return user.call(
            step,
            SALE_STATUS,
            {"client_voucher_id": p["client_voucher_id"]},
            expected=(200, 429),
            http_method="GET",
        )
    return user.call(
        step,
        "frappe.client.get",
        {"doctype": "Sales Invoice", "name": name},
        expected=(200, 429),
    )


def reopen_matches(user, got, name, customer):
    if user.arm == "edge":
        receipt = got.get("receipt") or {}
        return (
            got.get("status") == "posted"
            and got.get("voucher_no") == name
            and receipt.get("voucher_no") == name
            and receipt.get("party") == customer
        )
    return (
        got.get("docstatus") == 1
        and got.get("name") == name
        and got.get("customer") == customer
    )


def reopen_committed_invoice(
    user,
    step,
    p,
    name,
    *,
    sleep=time.sleep,
    monotonic=time.monotonic,
    random_value=random.random,
):
    deadline = monotonic() + REOPEN_BUDGET_SECONDS
    attempt = 0
    while True:
        got = reopen_read(user, step, p, name)
        if got.get("status") != 429:
            if not reopen_matches(user, got, name, p["customer"]):
                raise ValueError("reopen mismatch")
            return got
        remaining = deadline - monotonic()
        delay = retry_delay_seconds(
            attempt, parse_retry_after(got.get("retry_after")), random_value()
        )
        if delay > remaining:
            raise ValueError(
                f"invoice reopen exhausted the {REOPEN_BUDGET_SECONDS:.0f}-second HTTP 429 admission budget"
            )
        sleep(delay)
        attempt += 1


def journey(user, step, action, p, barcode, prices, replies):
    if action == 0:
        code = p["items"][0]["item_code"]
        if user.arm == "edge":
            hits = user.call(
                step,
                SEARCH,
                {
                    "q": barcode,
                    "warehouse": p["warehouse"],
                    "price_list": "Standard Selling",
                    "limit": 5,
                },
            )
            if code not in json.dumps(hits):
                raise ValueError("barcode lookup")
        else:
            hits = user.call(
                step,
                "frappe.client.get_value",
                {"doctype": "Item", "filters": {"name": code}, "fieldname": "name"},
            )
            if hits.get("name") != code:
                raise ValueError("item lookup")
    name = submit(user, step, p, prices)
    replies[step] = name
    if (
        action == 2
        and user.arm == "edge"
        and submit(user, step + "-retry", p, prices) != name
    ):
        raise ValueError("retry changed reference")
    if action in (3, 4):
        reopen_committed_invoice(user, step, p, name)


def check_batch(log, batch, checkpoint, results, before):
    names = {
        arm: [refs[arm] for refs in results.values() if arm in refs] for arm in PROJECTS
    }
    docs = {arm: snapshot(arm, ids, sales_only=True) for arm, ids in names.items()}
    errors = []
    for arm, ids in names.items():
        if len(ids) != len(set(ids)):
            errors.append([arm, "multiple intents share a voucher"])
        for name in set(ids) - docs[arm].keys():
            errors.append([arm, name, "missing acknowledged voucher"])
        errors.extend([arm, err] for err in audit(arm, before[arm], docs[arm]))
    for step, refs in results.items():
        if set(refs) != set(PROJECTS):
            errors.append([step, "missing response", refs])
            continue
        candidates = [docs[a].get(refs[a], {}) for a in PROJECTS]
        if not all(
            d.get("Sales Invoice") and d["Sales Invoice"][0][-1] == 1
            for d in candidates
        ):
            errors.append([step, "missing submission", refs])
        diffs = compare(*candidates, ordering_sensitive=True)
        if diffs:
            errors.append([step, refs, diffs])
    record = {
        "checkpoint": checkpoint,
        "planned": len(batch),
        "acknowledgments": {a: len(ns) for a, ns in names.items()},
        "ledger_rows": {
            a: sum(
                len(r)
                for doc in ds.values()
                for t, r in doc.items()
                if t.endswith("Entry")
            )
            for a, ds in docs.items()
        },
        "errors": errors,
    }
    log.save(f"checkpoint-{checkpoint}", record)
    print(checkpoint, record["acknowledgments"], len(errors), flush=True)
    return len(errors)


def run(log, seed, count, size, wide):
    if not LANE or (wide and count % 100):
        raise ValueError("Need disposable lane and wide runs in multiples of 100")
    products = inventory("stock", 150)
    prices = catalog()
    if products != inventory("edge", 150):
        raise RuntimeError("Initial inventory differs")
    draws = list(generate(seed, count, log.root, wide))
    users = {}
    for b in range(1, 7):
        for arm in PROJECTS:
            users[arm, b] = Employee(arm, f"cashier{b}", log)
    failures = 0

    def stream(arm, b, work):
        user = users[arm, b]
        replies = {}
        for step, action, payload, barcode in work:
            try:
                journey(user, step, action, payload, barcode, prices, replies)
            except (ValueError, KeyError, RuntimeError, TypeError) as error:
                log.write({"arm": arm, "step": step, "failure": str(error)[:500]})
        return arm, replies

    with ThreadPoolExecutor(12) as pool:
        for pos in range(0, count, size):
            batch = draws[pos : pos + size]
            before = {arm: balances(arm) for arm in PROJECTS}
            work = defaultdict(list)
            replies = {}
            with (log.root / "intents.jsonl").open("a") as planned:
                for step, draw in batch:
                    branch = draw["branch"]
                    catalog_rows = products[f"Shop {branch} - KMD"]
                    payload, barcode = resolve(
                        step, draw, catalog_rows, len(work[branch])
                    )
                    print(json.dumps(payload), file=planned)
                    work[branch].append((step, draw["action"], payload, barcode))
                    replies[step] = {}
            futures = [
                pool.submit(stream, arm, b, jobs)
                for b, jobs in work.items()
                for arm in PROJECTS
            ]
            for future in futures:
                arm, completed = future.result()
                for step, name in completed.items():
                    replies[step][arm] = name
            failures += check_batch(log, batch, pos, replies, before)
    failures += sum("failure" in e for e in log.events)
    log.save(
        "summary",
        {
            "seed": seed,
            "lane": LANE,
            "planned": count,
            "failures": failures,
            "wide": wide,
            "batch": size,
        },
    )
    return int(bool(failures))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("output")
    parser.add_argument("seed", type=int)
    parser.add_argument("count", type=int)
    parser.add_argument("--batch", type=int, default=500)
    parser.add_argument("--wide", action="store_true")
    args = parser.parse_args()
    if min(args.count, args.batch) < 1:
        parser.error("positive count and batch required")
    raise SystemExit(
        run(Log(args.output), args.seed, args.count, args.batch, args.wide)
    )
