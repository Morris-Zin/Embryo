import json
import sys
from collections import Counter, defaultdict
from pathlib import Path

from bench import LANE, PROJECTS, SALE, Log, rows
from ledger import balances, compare, invariants, snapshot

RECONCILE = """
SELECT 'ledger_rows', (select count(*) from `tabGL Entry`),
    (select count(*) from `tabStock Ledger Entry`),(select count(*) from `tabPayment Ledger Entry`);
SELECT 'total_invoices',count(*) from `tabSales Invoice`;
SELECT 'gl_unbalanced',count(*) FROM (
    SELECT voucher_type,voucher_no FROM `tabGL Entry` WHERE is_cancelled=0
    GROUP BY voucher_type,voucher_no HAVING sum(debit-credit)<>0) unbalanced;
SELECT 'ar_drift',count(*),coalesce(sum(abs(difference)),0) FROM (
    SELECT party,sum(amount) difference FROM (
        SELECT customer party,outstanding_amount amount FROM `tabSales Invoice` WHERE docstatus=1
        UNION ALL SELECT party,-amount FROM `tabPayment Ledger Entry`
        WHERE account_type='Receivable' AND delinked=0) movement
    GROUP BY party HAVING difference<>0) ar;
SELECT 'ap_drift',count(*),coalesce(sum(abs(difference)),0) FROM (
    SELECT party,sum(amount) difference FROM (
        SELECT supplier party,outstanding_amount amount FROM `tabPurchase Invoice` WHERE docstatus=1
        UNION ALL SELECT party,-amount FROM `tabPayment Ledger Entry`
        WHERE account_type='Payable' AND delinked=0) movement
    GROUP BY party HAVING difference<>0) ap;
SELECT 'pending_repost',count(*) FROM `tabRepost Item Valuation`
    WHERE docstatus=1 AND status IN ('Queued','In Progress','Failed');
SELECT 'bin_drift',coalesce(sum(q<>0),0),coalesce(sum(v<>0),0),sum(abs(v)),max(abs(v)),sum(v)
    FROM (SELECT warehouse,item_code,sum(qty) q,sum(amount) v FROM (
        SELECT warehouse,item_code,actual_qty qty,stock_value amount from tabBin
        UNION ALL SELECT warehouse,item_code,-actual_qty,-stock_value_difference
        FROM `tabStock Ledger Entry` WHERE is_cancelled=0) movement GROUP BY warehouse,item_code) bin;
SELECT 'negative',count(*) FROM tabBin WHERE actual_qty<0
"""


def reconcile(arm):
    return {key: values for key, *values in rows(arm, RECONCILE)}


def history(folder):
    names = defaultdict(dict)
    products = {}
    counts = Counter()

    def record(step, payload):
        keys = {(payload["warehouse"], r["item_code"]) for r in payload["items"]}
        if products.setdefault(step, keys) != keys:
            raise ValueError(f"Changed inventory coordinates for {step}")

    plan = folder / "intents.jsonl"
    if plan.exists():
        with plan.open() as planned:
            for payload in map(json.loads, planned):
                record(payload["client_voucher_id"], payload)
    with (folder / "events.jsonl").open() as events:
        for line in events:
            event = json.loads(line)
            if "method" not in event:
                continue
            arm = event["arm"]
            method = event["method"]
            step = event["step"]
            counts[f"{arm}/{method}/{event['status']}/{event['handler']}"] += 1
            if method == SALE and not step.endswith("-retry"):
                record(step, event["request"])
            if (
                method in (SALE, "frappe.client.insert")
                and not step.endswith("-retry")
                and event["status"] == 200
            ):
                names[step][arm] = event["name"]
    return names, products, counts


def run(log, folder):
    summary = json.loads((folder / "summary.json").read_text())
    if not LANE or summary["lane"] != LANE:
        raise ValueError("wrong lane")
    names, products, counts = history(folder)
    issues = []
    for arm in PROJECTS:
        for ref, count in Counter(
            pair[arm] for pair in names.values() if arm in pair
        ).items():
            if count > 1:
                issues.append([arm, "shared reference", ref, count])
    tainted = set()
    unknown_history = False
    last = {}
    mismatches = Counter()
    examples = {}
    equal_inputs = Counter()
    matching_history = 0
    ledger_diffs = []
    steps = [f"lane{LANE}-s{summary['seed']}-{i}" for i in range(summary["planned"])]
    for index in range(0, len(steps), 300):
        batch = steps[index : index + 300]
        docs = {
            a: snapshot(a, [names[s][a] for s in batch if a in names[s]], True)
            for a in PROJECTS
        }
        for step in batch:
            refs = names[step]
            keys = products.get(step, set())
            if len(refs) != 2 or not keys:
                issues.append([step, "missing intent or reply", refs])
                tainted.update(keys)
                if not keys:
                    unknown_history = True
            for arm, ref in refs.items():
                doc = docs[arm].get(ref)
                if (
                    not doc
                    or not doc.get("Sales Invoice")
                    or doc["Sales Invoice"][0][-1] != 1
                ):
                    issues.append([step, arm, "missing submission", ref])
                    tainted.update(keys)
                    continue
                if errors := invariants(doc):
                    issues.append([step, arm, errors])
                for coordinate in keys:
                    number = int(ref.rsplit("-", 1)[-1])
                    if number <= last.get((arm, coordinate), 0):
                        issues.append([step, arm, "series order", coordinate, ref])
                        tainted.add(coordinate)
                    last[arm, coordinate] = number
            if len(refs) != 2 or not keys:
                continue
            diffs = compare(*(docs[a].get(refs[a], {}) for a in PROJECTS), ordering_sensitive=True)
            affected = unknown_history or bool(keys & tainted)
            matching_history += int(not affected)
            for field in {f"{d[0]}.{d[1]}" for d in diffs}:
                mismatches[field] += 1
                if not affected:
                    equal_inputs[field] += 1
                examples.setdefault(field, step)
            ledger = [d for d in diffs if d[0].endswith("Entry")]
            if ledger:
                ledger_diffs.append([step, refs, sorted(keys & tainted), ledger])
    totals = {a: reconcile(a) for a in PROJECTS}
    left, right = (balances(a) for a in PROJECTS)
    bins = [
        [k, k in tainted, left.get(k), right.get(k)]
        for k in sorted(left.keys() | right.keys())
        if left.get(k) != right.get(k)
    ]
    log.save("ledger", ledger_diffs)
    log.save("bins", bins)
    log.save(
        "summary",
        {
            "source": summary,
            "matched_history": matching_history,
            "counts": counts,
            "mismatches": mismatches,
            "unaffected_mismatches": equal_inputs,
            "examples": examples,
            "ledger_diffs": len(ledger_diffs),
            "bin_diffs": len(bins),
            "issues": issues,
            "totals": totals,
        },
    )
    return int(
        bool(
            mismatches
            or issues
            or bins
            or summary["failures"]
            or any(
                any(
                    int(m[k][0])
                    for k in (
                        "gl_unbalanced",
                        "negative",
                        "ar_drift",
                        "ap_drift",
                        "pending_repost",
                        "bin_drift",
                    )
                )
                or int(m["bin_drift"][1])
                for m in totals.values()
            )
        )
    )


if __name__ == "__main__":
    raise SystemExit(run(Log(sys.argv[1]), Path(sys.argv[2])))
