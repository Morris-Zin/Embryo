import argparse
import datetime
import json
import random
import threading
import time
import urllib.request
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from zoneinfo import ZoneInfo

from bench import (
    LANE,
    PERF_EDGE_PORT,
    PROJECTS,
    REPORT,
    SALE,
    SEARCH,
    Employee,
    Log,
    docker,
    inventory,
    item,
    percentiles,
    sale,
)
from employees import COMPANY
from ledger import audit, balances, snapshot

CGROUP = Path("/sys/fs/cgroup/khitmeeperf.slice")
RESOURCE_SAMPLE_INTERVAL = 1.0


def sample():
    if LANE:
        return {
            "load": Path("/proc/loadavg").read_text().split()[:3],
            "available_kib": int(
                next(
                    line.split()[1]
                    for line in Path("/proc/meminfo").read_text().splitlines()
                    if line.startswith("MemAvailable:")
                )
            ),
        }
    stats = {"memory": int((CGROUP / "memory.current").read_text())}
    try:
        with urllib.request.urlopen(
            f"http://127.0.0.1:{PERF_EDGE_PORT}/metrics", timeout=1
        ) as response:
            metrics = json.load(response)
            stats["in_flight"] = metrics["in_flight"]
            stats["waiting"] = sum(
                v["waiting"] for v in metrics["oracle_admission"].values()
            )
    except (ValueError, OSError, KeyError):
        stats["metrics_missing"] = True
    for source in ("cpu.stat", "memory.events"):
        for line in (CGROUP / source).read_text().splitlines():
            key, value = line.split()
            stats[key] = int(value)
    return stats


def verify_guest():
    for key, expected in {
        "cpu.max": "200000 100000",
        "memory.max": "2147483648",
        "memory.swap.max": "0",
    }.items():
        if (CGROUP / key).read_text().strip() != expected:
            raise RuntimeError(key)
    for service in (
        "db",
        "backend",
        "frontend",
        "redis-cache",
        "redis-queue",
        "khitmee-edge",
        "khitmee-scheduler",
    ):
        name = f"{PROJECTS['edge'][0]}-{service}-1"
        if (
            docker(
                "inspect", "-f", "{{.State.Running}} {{.HostConfig.CgroupParent}}", name
            )
            != "true khitmeeperf.slice"
        ):
            raise RuntimeError(name)


def resource_sample(futures, start):
    return dict(
        t=time.time() - start,
        pending=sum(not future.done() for future in tuple(futures)),
        **sample(),
    )


def sample_resources(futures, start, resources, stop, interval):
    next_sample = time.monotonic()
    while not stop.is_set():
        resources.append(resource_sample(futures, start))
        next_sample += interval
        stop.wait(max(0, next_sample - time.monotonic()))


def wave(
    log,
    pool,
    users,
    products,
    seed,
    number,
    count,
    rate,
    single,
    sample_interval=RESOURCE_SAMPLE_INTERVAL,
):
    rng = random.Random(seed + number)
    sizes = ([10] * 60 + [50] * 36 + [200] * 4) * (count // 100 + 1)
    sizes = sizes[:count]
    rng.shuffle(sizes)
    prefix = f"load-{LANE}-{seed}-{number}-"
    futures = []
    scheduled = {}
    resources = []
    first = len(log.events)

    def cashier(index):
        branch = index % 6 + 1
        user = users[index % len(users)]
        choices = products[f"Shop {branch} - KMD"]
        if single:
            basket = [choices[((number * count + index) // 6) % len(choices)]]
        else:
            basket = random.Random(seed + number * 100000 + index).sample(
                choices, sizes[index]
            )
        key = prefix + str(index)
        search = {
            "q": basket[0][2],
            "warehouse": f"Shop {branch} - KMD",
            "price_list": "Standard Selling",
            "limit": 5,
        }
        if basket[0][0] not in str(user.call(key, SEARCH, search)):
            raise ValueError("wrong barcode")
        payload = sale(
            key, branch, [item(code) for code, _, _ in basket], 1 + index % 200
        )
        return user.call(key, SALE, payload)["voucher_no"]

    start = time.time()
    stop_sampling = threading.Event()
    sampler = threading.Thread(
        target=sample_resources,
        args=(futures, start, resources, stop_sampling, sample_interval),
        daemon=True,
    )
    sampler.start()
    try:
        for i in range(count):
            due = start + (i * 60 / rate if rate else 0)
            time.sleep(max(0, due - time.time()))
            scheduled[prefix + str(i)] = due
            futures.append(pool[i % len(users)].submit(cashier, i))
        errors = []
        names = []
        for i, f in enumerate(futures):
            try:
                names.append(f.result())
            except (RuntimeError, KeyError, TypeError, ValueError) as e:
                errors.append([i, str(e)[:400]])
    finally:
        stop_sampling.set()
        sampler.join()
    elapsed = time.time() - start
    if rate:
        time.sleep(max(0, count * 60 / rate - elapsed))
    resources.append(resource_sample(futures, start))
    events = log.events[first:]
    sales = [e for e in events if e["method"] == SALE and e["status"] == 200]
    latency = {
        str(n): percentiles([e["ms"] for e in sales if len(e["request"]["items"]) == n])
        for n in ([1] if single else [10, 50, 200])
    }
    summary = {
        "rate": rate,
        "count": count,
        "elapsed": elapsed,
        "completed": len(names),
        "duplicates": len(names) - len(set(names)),
        "dropped": count - len(names),
        "lines": sum(len(e["request"]["items"]) for e in sales),
        "ms": percentiles([e["ms"] for e in sales]),
        "sizes": latency,
        "scheduled_ms": percentiles(
            [round((e["end"] / 1e9 - scheduled[e["step"]]) * 1000, 3) for e in sales]
        ),
        "searches": percentiles(
            [e["ms"] for e in events if e["method"] == SEARCH and e["status"] == 200]
        ),
        "outcomes": Counter(
            f"{e['method']}/{e['status']}/{e['handler']}/{e['fallback']}"
            for e in events
        ),
        "failures": errors,
        "resources": resources,
    }
    log.save(f"wave-{number}", summary)
    print(number, rate, len(names), elapsed, summary["ms"], flush=True)
    return names


REPORT_KINDS = {"Stock Balance", "Gross Profit"}


def report_outcome(events):
    successful = {
        event["step"]
        for event in events
        if event.get("status") == 200 and event.get("step") in REPORT_KINDS
    }
    failed = any("failure" in event for event in events)
    gross_profit_reports = [
        event
        for event in events
        if event.get("status") == 200 and event.get("step") == "Gross Profit"
    ]
    gross_profit_native = bool(gross_profit_reports) and all(
        event.get("handler") == "rust" and not event.get("fallback")
        for event in gross_profit_reports
    )
    return {
        "complete": REPORT_KINDS <= successful,
        "failed": failed,
        "gross_profit_native": gross_profit_native,
    }


def observe(manager, stop, interval=20):
    today = datetime.datetime.now(ZoneInfo("Asia/Yangon")).date()
    index = 0
    while not stop.is_set():
        filters = {
            "company": COMPANY,
            "from_date": str(today - datetime.timedelta(days=30)),
            "to_date": str(today),
        }
        if index % 2:
            kind = "Gross Profit"
            filters.update(group_by="Warehouse", include_returned_invoices=1)
        else:
            kind = "Stock Balance"
            filters.update(warehouse=["Shop 1 - KMD"])
        try:
            result = manager.call(
                kind,
                REPORT,
                {
                    "report_name": kind,
                    "filters": filters,
                    "ignore_prepared_report": 1,
                    "are_default_filters": False,
                },
            )
            if not result["result"]:
                raise ValueError("empty report")
        except (KeyError, ValueError, RuntimeError, TypeError) as exc:
            manager.log.write({"step": kind, "failure": str(exc)[:400]})
        index += 1
        if stop.wait(interval):
            break


def run(args, after_wave=None):
    log = Log(args.output)
    log.save(
        "config",
        {
            "lane": LANE,
            "seed": args.seed,
            "rates": args.rates,
            "count": args.count,
            "users": args.users,
            "single": args.single,
            "reports": args.reports,
        },
    )
    if not LANE:
        verify_guest()
    products = inventory("edge", 50 if args.single else 150)
    before = balances("edge")
    users = []
    stop = threading.Event()
    observer = None
    if args.reports:
        manager = Employee("edge", "manager0", Log(log.root / "manager"))
        observer = threading.Thread(target=observe, args=(manager, stop, args.report_interval))
    for i in range(args.users):
        if i >= (6 if observer else 7):
            time.sleep(2.6)
        users.append(Employee("edge", f"cashier{i % 24}", log))
    pool = [ThreadPoolExecutor(1) for user in users]
    names = []
    baseline = sample()
    if observer:
        observer.start()
    try:
        for i, rate in enumerate(args.rates):
            names.extend(
                wave(
                    log,
                    pool,
                    users,
                    products,
                    args.seed,
                    i,
                    args.count,
                    rate,
                    args.single,
                )
            )
            if after_wave:
                after_wave()
    finally:
        if observer:
            deadline = time.monotonic() + 30
            while time.monotonic() < deadline:
                outcome = report_outcome(manager.log.events)
                if outcome["failed"] or outcome["complete"]:
                    break
                time.sleep(0.1)
        stop.set()
        if observer:
            observer.join()
        for worker in pool:
            worker.shutdown()
    if observer:
        log.save("reports", report_outcome(manager.log.events))
    docs = snapshot("edge", names, True)
    errors = audit("edge", before, docs)
    missing = sorted(
        n
        for n in set(names)
        if not docs.get(n, {}).get("Sales Invoice")
        or docs[n]["Sales Invoice"][0][-1] != 1
    )
    planned = args.count * len(args.rates)
    log.save(
        "audit",
        {
            "planned": planned,
            "acknowledged": len(names),
            "missing": missing,
            "distinct": len(set(names)),
            "errors": errors,
            "ledger_rows": sum(
                len(rs)
                for d in docs.values()
                for t, rs in d.items()
                if t.endswith("Entry")
            ),
        },
    )
    report_failure = False
    if observer:
        outcome = report_outcome(manager.log.events)
        report_failure = (
            outcome["failed"]
            or not outcome["complete"]
            or not outcome["gross_profit_native"]
        )

    if not LANE:
        resources = sample()
        failed = any(resources[k] > baseline[k] for k in ("oom", "oom_kill"))
        for number in range(len(args.rates)):
            result = json.loads((log.root / f"wave-{number}.json").read_text())
            failed |= any(
                result[k]["p95"] is None or result[k]["p95"] > limit
                for k, limit in (("searches", 300), ("ms", 1500))
            )
        if failed:
            return 1
    return int(bool(missing or errors or len(set(names)) != planned or report_failure))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("output")
    parser.add_argument("seed", type=int)
    parser.add_argument("count", type=int)
    parser.add_argument("rates", type=int, nargs="+")
    parser.add_argument("--users", type=int, choices=range(1, 31), default=20)
    parser.add_argument("--single", action="store_true")
    parser.add_argument("--reports", action="store_true")
    parser.add_argument("--report-interval", type=float, default=20)
    args = parser.parse_args()
    if min(args.rates) < 0 or args.count < 1 or (not LANE and not min(args.rates)):
        parser.error("positive count, rate 0 only for unconstrained lanes")
    raise SystemExit(run(args))
