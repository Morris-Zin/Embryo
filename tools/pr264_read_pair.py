"""Warm, direct-to-service item search crossover on khitmee-perf; not fleet qualification."""
import argparse
import hashlib
import json
import os
import statistics
import time
from decimal import Decimal
from pathlib import Path
from urllib.parse import urlsplit

from rust_oracle_diff import DEFAULT_SITE, FrappeHttpClient


METHOD = "/api/method/khitmee_ops.api.search.search_items"
TERMS = ("KM-00001", "Beverages")


def observe(client, term, *, native):
    query = {"q": term, "warehouse": "Shop 1 - KMD", "price_list": "Standard Selling", "limit": 15}
    started = time.perf_counter_ns()
    status, headers, raw, _ = client.request("GET", METHOD, query=query)
    ms = (time.perf_counter_ns() - started) / 1e6
    handler = headers.get("x-khitmee-edge-handler")
    if status != 200 or handler != ("rust" if native else None) or headers.get("x-khitmee-edge-fallback-reason"):
        raise ValueError(f"unproven search arm: native={native}, status={status}, handler={handler}")
    # JSON numbers (including integer vs decimal spelling) compare as exact decimals.
    # Reject booleans in numeric columns rather than relying on True == Decimal(1).
    body = json.loads(raw, parse_int=Decimal, parse_float=Decimal)
    rows = body["message"]["items"]
    if not isinstance(rows, list) or not rows:
        raise ValueError(f"empty search workload for {term!r}")
    for row in rows:
        if set(row) != {"item_code", "item_name", "stock_uom", "barcode", "rate", "actual_qty"}:
            raise ValueError("unexpected public item shape")
        if any(not isinstance(row[k], Decimal) or not row[k].is_finite() for k in ("rate", "actual_qty")):
            raise ValueError("invalid public numeric type")
    return ms, body, hashlib.sha256(raw).hexdigest()


def run(edge_url, password):
    target = urlsplit(edge_url)
    if (target.scheme != "http" or not (target.hostname or "").startswith("pr264-")
            or "." in target.hostname or target.port != 8088 or target.username or target.password
            or target.path or target.query or target.fragment):
        raise ValueError("use an isolated pr264-* candidate on the private perf network")
    clients = {"python": FrappeHttpClient("http://backend:8000", DEFAULT_SITE),
               "rust": FrappeHttpClient(edge_url, DEFAULT_SITE)}
    clients["python"].login("Administrator", password)
    clients["rust"].sid = clients["python"].sid
    clients["rust"].csrf_token = clients["python"].csrf_token
    observations = {}
    for term in TERMS:
        trials = []
        expected = None
        for pair in range(34):
            order = ("python", "rust") if pair % 2 == 0 else ("rust", "python")
            sample = {"first": order[0]}
            for arm in order:
                ms, body, digest = observe(clients[arm], term, native=arm == "rust")
                if expected is None:
                    expected = body  # The first observation is always the independent Python arm.
                if body != expected:
                    raise ValueError(f"different ordered search response: {term!r}, pair {pair}, {arm}")
                sample[arm] = ms
                sample[f"{arm}_wire_sha256"] = digest
            if pair >= 2:
                trials.append(sample)
        observations[term] = {
            "items": len(expected["message"]["items"]),
            "pairs": trials,
            "median_ms": {arm: statistics.median(s[arm] for s in trials) for arm in clients},
            "median_paired_speedup_by_first": {
                arm: statistics.median(s["python"] / s["rust"] for s in trials if s["first"] == arm)
                for arm in clients
            },
        }
    return {"schema": "pr264-search-crossover-v1", "scope": "warm direct HTTP to services, not ingress",
            "site": DEFAULT_SITE, "observations": observations}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--edge-url", required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    result = run(args.edge_url, os.environ["KHITMEE_DIFF_ADMIN_PWD"])
    with args.output.open("x", encoding="utf-8") as out:
        json.dump(result, out, indent=2)
        out.write("\n")


if __name__ == "__main__":
    main()
