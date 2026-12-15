import argparse
import json
from collections import Counter, defaultdict
from pathlib import Path

from bench import SALE, SEARCH, percentiles


def read(path):
    return json.loads(path.read_text())


def traffic(folder):
    latency = defaultdict(list)
    outcomes = Counter()
    failed = []
    seen = set()
    retries = Counter()
    for path in (folder / "events.jsonl", folder / "manager/events.jsonl"):
        if not path.exists():
            continue
        with path.open() as events:
            for event in map(json.loads, events):
                if "failure" in event:
                    failed.append(event["step"])
                    continue
                method = event["method"]
                action = event["step"] if path.parent.name == "manager" else method
                endpoint = f"{event['arm']}/{action}"
                label = f"{endpoint}/{event['status']}"
                outcomes[f"{label}/{event['handler']}/{event['fallback']}"] += 1
                latency[label].append(event["ms"])
                if method in (SALE, SEARCH, "frappe.client.get"):
                    intent = (
                        endpoint,
                        event["request"]["client_voucher_id"]
                        if method == SALE
                        else event["step"],
                    )
                    if intent in seen:
                        retries[endpoint] += 1
                    seen.add(intent)
    return {
        "latency_ms": {k: percentiles(v) for k, v in latency.items()},
        "outcomes": outcomes,
        "failed_steps": failed,
        "repeat_requests": retries,
    }


def resource_summary(wave):
    samples = wave["resources"]
    first, last = samples[0], samples[-1]
    result = {
        "rate": wave["rate"],
        "planned": wave["count"],
        "completed": wave["completed"],
        "dropped": wave["dropped"],
        "duplicates": wave["duplicates"],
        "by_size_ms": wave["sizes"],
        "lines": wave["lines"],
        "elapsed_s": wave["elapsed"],
        "submission_ms": wave["ms"],
        "search_ms": wave["searches"],
        "from_schedule_ms": wave["scheduled_ms"],
        "outcomes": wave["outcomes"],
        "pending_peak": max(r["pending"] for r in samples),
    }
    if "memory" in first:
        for key in ("memory", "in_flight", "waiting"):
            result[key + "_peak"] = max(
                (r[key] for r in samples if key in r), default=None
            )
        for key in ("oom_kill", "oom", "throttled_usec", "usage_usec"):
            result[key] = last[key] - first[key]
        result["mean_cores"] = result["usage_usec"] / 1e6 / (last["t"] - first["t"])
        result["missing_metrics"] = sum(
            r.get("metrics_missing", False) for r in samples
        )
    else:
        result["peak_host_load_1m"] = max(float(r["load"][0]) for r in samples)
        result["minimum_available_kib"] = min(
            (r["available_kib"] for r in samples if "available_kib" in r), default=None
        )
    return result


def load(folder):
    audit = read(folder / "audit.json")
    waves = [
        resource_summary(read(folder / f"wave-{i}.json"))
        for i in range(len(list(folder.glob("wave-*.json"))))
    ]
    if (
        sum(w["planned"] for w in waves) != audit["planned"]
        or sum(w["completed"] for w in waves) != audit["acknowledged"]
    ):
        raise ValueError(f"incomplete load evidence in {folder}")
    config = folder / "config.json"
    return {
        "config": read(config) if config.exists() else None,
        "audit": audit,
        "waves": waves,
        **traffic(folder),
    }


def differential(review, source):
    data = read(review / "summary.json")
    checkpoints = [read(path) for path in source.glob("checkpoint-*.json")]
    if (
        not checkpoints
        or sum(c["planned"] for c in checkpoints) != data["source"]["planned"]
        or read(source / "summary.json") != data["source"]
    ):
        raise ValueError(f"missing checkpoints or wrong history for {review}")
    for k in ("acknowledgments", "ledger_rows"):
        data[k] = {
            arm: sum(c[k][arm] for c in checkpoints) for arm in ("edge", "stock")
        }
    data.update(traffic(source))
    return data


def aggregate(args):
    loads = {p.name: load(p) for p in args.loads}
    reviews = {p.name: differential(r, p) for r, p in args.review}
    if len(loads) != len(args.loads) or len(reviews) != len(args.review):
        raise ValueError("duplicate input directory name")
    totals = Counter()
    fields = Counter()
    for result in loads.values():
        audit = result["audit"]
        totals["load_first_attempts"] += audit["planned"]
        totals["load_acknowledged"] += audit["acknowledged"]
        totals["load_ledger_rows"] += audit["ledger_rows"]
        totals["load_lines"] += sum(w["lines"] for w in result["waves"])
    for result in reviews.values():
        totals["paired_intents"] += result["source"]["planned"]
        totals["same_prior_item_history"] += result["matched_history"]
        for arm in ("edge", "stock"):
            totals["paired_" + arm] += result["acknowledgments"][arm]
            totals["paired_ledger_rows"] += result["ledger_rows"][arm]
        fields.update(result["unaffected_mismatches"])
    return {
        "totals": totals,
        "differences_on_matching_histories": fields,
        "loads": loads,
        "comparisons": reviews,
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(
        description="Aggregate finished evidence offline. Gate failures remain in each source."
    )
    parser.add_argument("output", type=Path)
    parser.add_argument("--loads", nargs="+", type=Path, default=[])
    parser.add_argument(
        "--review",
        action="append",
        nargs=2,
        type=Path,
        metavar=("REVIEW", "HISTORY"),
        default=[],
    )
    args = parser.parse_args()
    if not args.review and not args.loads:
        parser.error("provide --loads or --review")
    report = aggregate(args)
    with args.output.open("x") as out:
        json.dump(report, out, indent=2)
        out.write("\n")
    print(report["totals"])
