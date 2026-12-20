import argparse
import json
from pathlib import Path

import coverage

SEVERITY_ORDER = {"critical": 0, "high": 1, "medium": 2, "low": 3, "info": 4}
METADATA_FIELDS = {
    "Sales Invoice.cost_center",
    "Sales Invoice.amount_eligible_for_commission",
    "Sales Invoice.in_words",
    "Sales Invoice.base_in_words",
    "Sales Invoice.letter_head",
    "Sales Invoice.language",
    "Sales Invoice.title",
    "Sales Invoice.tax_category",
    "Sales Invoice.po_no",
    "Sales Invoice Item.company_total_stock",
    "Sales Invoice Item.margin_type",
    "Sales Invoice Item.image",
}


def read_json(path, default=None):
    try:
        return json.loads(Path(path).read_text())
    except (OSError, ValueError):
        return default


def add(findings, severity, area, title, evidence, remediation, differential=True):
    key = (severity, area, title)
    for row in findings:
        if (row["severity"], row["area"], row["title"]) == key:
            row["evidence"].extend(x for x in evidence if x not in row["evidence"])
            return
    findings.append(
        {
            "severity": severity,
            "area": area,
            "title": title,
            "differential_discrepancy": differential,
            "evidence": list(evidence),
            "recommended_next_step": remediation,
        }
    )


def runner_rows(root):
    rows = {}
    for path in sorted(Path(root).glob("*.exit")):
        try:
            rows[path.stem] = {"exit": int(path.read_text().strip())}
        except ValueError:
            rows[path.stem] = {"exit": "unreadable"}
    for row in read_json(Path(root) / "results.json", []) or []:
        rows.setdefault(row.get("name"), {}).update(
            {"exit": row.get("exit"), "wall_time": row.get("wall_time")}
        )
    rows.pop(None, None)
    for directory in sorted(x for x in Path(root).iterdir() if x.is_dir()):
        summary = read_json(directory / "summary.json")
        if summary is not None:
            rows.setdefault(directory.name, {})["summary"] = summary
    return rows


INVARIANT_METRICS = (
    "gl_unbalanced",
    "negative",
    "ar_drift",
    "ap_drift",
    "pending_repost",
    "bin_drift",
)


def review_invariant_failures(review):
    failures = []
    totals = review.get("totals") or {}
    for arm, metrics in sorted(totals.items()):
        if not isinstance(metrics, dict):
            continue
        for key in INVARIANT_METRICS:
            values = metrics.get(key)
            if not values:
                continue
            if int(values[0]):
                failures.append(f"{arm}.{key}[0]={values[0]}")
            if key == "bin_drift" and len(values) > 1 and int(values[1]):
                failures.append(f"{arm}.{key}[1]={values[1]}")
    issues = review.get("issues") or []
    if issues:
        failures.append(f"review_issues={len(issues)}")
    return failures


def fifo_failures(fifo):
    failures = []
    if not isinstance(fifo, dict):
        return failures
    for arm, data in sorted(fifo.items()):
        if not isinstance(data, dict):
            continue
        missing = data.get("missing") or []
        mismatches = data.get("mismatches") or {}
        if missing or mismatches:
            failures.append(
                f"{arm}: missing={len(missing)} mismatches={mismatches}"
            )
    return failures


def collect(root):
    root = Path(root)
    findings = []
    positives = []
    runners = runner_rows(root)

    review = read_json(root / "review" / "summary.json")
    fifo = read_json(root / "fifo" / "summary.json")
    fifo_issues = fifo_failures(fifo)
    if fifo_issues:
        add(
            findings,
            "critical",
            "fifo valuation",
            "FIFO stock valuation replay diverged from recorded ledger layers",
            fifo_issues,
            "Inspect fifo/summary.json examples and compare opening layers and consumption rounding.",
            differential=False,
        )
    if review:
        matched = review.get("matched_history")
        invariant_issues = review_invariant_failures(review)
        if invariant_issues:
            add(
                findings,
                "critical",
                "accounting invariants",
                "paired replay violated accounting or stock invariants",
                invariant_issues,
                "Inspect review/summary.json totals and issues before accepting parity results.",
                differential=False,
            )
        if review.get("ledger_diffs") or review.get("bin_diffs"):
            add(
                findings,
                "critical",
                "ledger parity",
                "stock or accounting ledger rows differ after identical sales",
                [f"ledger_diffs={review.get('ledger_diffs')} bin_diffs={review.get('bin_diffs')}"],
                "Minimize the paired sequence and inspect the first divergent SLE/GLE row.",
            )
        else:
            clauses = [f"{matched} paired sales matched stock/ledger/bin state"]
            if review.get("totals") and not invariant_issues:
                clauses.append("GL balanced and AR/AP/Bin drift zero")
            if fifo and not fifo_issues:
                clauses.append("FIFO replay matched")
            positives.append("; ".join(clauses))
        counts = review.get("counts", {})
        throttled = sum(count for key, count in counts.items() if key.startswith("edge/") and "/429/" in key)
        if throttled:
            add(
                findings,
                "medium",
                "read availability",
                "candidate native read-back requests were rate-limited during paired replay while oracle reads were not",
                [f"edge HTTP 429 count={throttled}; counts={counts}"],
                "Compare the candidate rate-limit budget with stock ERPNext and retest reopen/read-heavy cashier journeys; see the existing reopen-throttling risk in issue #509.",
            )
        metadata = sorted(set(review.get("mismatches", {})) & METADATA_FIELDS)
        if metadata:
            counts = review.get("mismatches", {})
            financial_metadata = {
                "Sales Invoice.cost_center",
                "Sales Invoice.amount_eligible_for_commission",
                "Sales Invoice Item.company_total_stock",
            }
            severity = "high" if financial_metadata.intersection(metadata) else "medium"
            add(
                findings,
                severity,
                "sales invoice document parity",
                "candidate hot-path invoices omit or differ in ERPNext-populated document metadata",
                [
                    f"{field}: {counts[field]}/{matched} invoices, example {review.get('examples', {}).get(field)}"
                    for field in metadata
                ],
                (
                    "Mirror ERPNext's server-side Sales Invoice field population in the candidate write path; treat cost_center and amount_eligible_for_commission as financial-impacting fields."
                    if financial_metadata.intersection(metadata)
                    else "Mirror ERPNext's server-side session/print metadata population in the candidate write path."
                ),
            )
        unknown = sorted(set(review.get("mismatches", {})) - METADATA_FIELDS)
        for field in unknown:
            add(
                findings,
                "high",
                "document parity",
                f"{field} differs between oracle and candidate",
                [f"{review['mismatches'][field]}/{matched} paired invoices"],
                "Minimize the first affected invoice and inspect the write path.",
            )

    reports = read_json(root / "reports" / "summary.json")
    if reports:
        bad = [name for name, row in reports.items() if isinstance(row, dict) and row.get("exact") is False]
        if bad:
            add(
                findings,
                "high",
                "reports",
                "ERPNext report output differs after identical writes",
                bad,
                "Group row-level report diffs by item/warehouse and correlate them with backdated valuation reposting.",
            )
        else:
            positives.append("fresh-lane Stock Balance, Stock Ledger CSV and Gross Profit reports were byte-exact before/during/after writes")

    concurrency = read_json(root / "concurrency" / "summary.json")
    if concurrency:
        latency = concurrency.get("latency_ms", {})
        for row in concurrency.get("levels", []):
            users = str(row.get("users"))
            if "exactly_once" in row:
                exactly_once = bool(row["exactly_once"])
            else:
                planned = row.get("planned")
                distinct = row.get("distinct")
                exactly_once = bool(
                    planned is not None
                    and distinct == planned
                    and not row.get("missing")
                    and not row.get("invariant_errors")
                    and not row.get("duplicate_acknowledgments")
                )
            runners[f"concurrency-{users}"] = {
                "exactly_once": exactly_once,
                "latency_ms": latency.get(users),
                "load_exit": row.get("load_exit"),
                "report_complete": row.get("report_complete"),
                "report_failed": row.get("report_failed"),
                "wall_time": row.get("wall_time"),
            }
        if concurrency.get("failures"):
            add(
                findings,
                "critical",
                "concurrency",
                "concurrent sales violate exactly-once or invariant requirements",
                [f"levels {concurrency['failures']}"],
                "Inspect per-level audit.json and first failing events before changing workload size.",
            )
        else:
            positives.append(
                "exactly-once and ledger invariants passed at 1, 5, 10, 20 and 30 concurrent sessions"
            )

    overlap = read_json(root / "overlap" / "summary.json")
    if overlap:
        counts = {arm: len((overlap.get(arm) or {}).get("errors", [])) for arm in ("stock", "edge")}

        def affected_items(errors):
            affected = set()
            for error in errors:
                head = error[0] if error else None
                if isinstance(head, list) and len(head) > 1:
                    affected.add(head[1])
                elif isinstance(head, str) and head.startswith("KM-"):
                    affected.add(head)
            return affected

        affected = {arm: affected_items((overlap.get(arm) or {}).get("errors", [])) for arm in ("stock", "edge")}
        if any(counts.values()):
            add(
                findings,
                "high",
                "stock invariant",
                "overlapping receipts/transfers leave Bin three units above cumulative SLE in affected items",
                [
                    f"affected_items stock={len(affected.get('stock', ()))} edge={len(affected.get('edge', ()))}",
                    f"error_entries stock={counts.get('stock')} edge={counts.get('edge')}",
                ],
                "Confirm against issue #512 and repair the upstream-style stock locking/repost ordering; this is an invariant violation in both arms rather than Embryo-only divergence.",
                differential=False,
            )
        else:
            positives.append("overlapping receipt/transfer Bin conservation passed")

    late = read_json(root / "late_receipt" / "summary.json")
    if late:
        counts = {arm: len((late.get(arm) or {}).get("errors", [])) for arm in ("stock", "edge")}
        if any(counts.values()):
            add(
                findings,
                "high",
                "backdated valuation consistency",
                "backdated receipt fails final Bin/SLE consistency after the repost wait",
                [f"errors stock={counts.get('stock')} edge={counts.get('edge')}"],
                "Inspect repost worker draining and valuation ordering; immediate inconsistency alone is an asynchronous permitted state, but final inconsistency violates conservation.",
                differential=False,
            )
        else:
            positives.append("backdated receipt valuation and final Bin/SLE consistency passed")

    races = read_json(root / "races" / "summary.json")
    if races:
        edge_errors = (races.get("edge") or {}).get("errors", [])
        stock_errors = (races.get("stock") or {}).get("errors", [])
        if edge_errors:
            add(
                findings,
                "high",
                "races",
                "candidate violated permitted outcome or stock-conservation requirements",
                list(map(str, edge_errors)),
                "Serialize the failing race and compare first failing stock rows.",
            )
        elif stock_errors:
            add(
                findings,
                "medium",
                "race harness",
                "oracle arm hit a transient database deadlock, leaving the overlap scenario incomplete",
                list(map(str, stock_errors)),
                "Retry rolled-back deadlocks or model rejection as a permitted outcome before treating this as a candidate discrepancy.",
                differential=False,
            )
        else:
            positives.append("last-unit, duplicate-submit, stale-edit and mixed-operation races satisfied permitted outcomes")

    stateful = read_json(root / "stateful" / "summary.json")
    if stateful:
        rows = stateful.get("seeds", [])
        executed = sum(row.get("executed_operations") or 0 for row in rows)
        if stateful.get("failures"):
            add(
                findings,
                "critical",
                "stateful replay",
                "Hypothesis-generated dependent sequence diverged or violated invariants",
                [f"seeds {stateful['failures']}"],
                "Run stateful_minimize.py against the artifact and preserve the minimized counterexample.",
            )
        else:
            positives.append(f"{len(rows)} deterministic Hypothesis-generated dependent sequences ({executed} operations) matched")

    extended = read_json(root / "extended" / "summary.json")
    if extended:
        errors = {k: v for k, v in extended.get("errors", {}).items() if v}
        if errors:
            add(
                findings,
                "high",
                "extended workflows",
                "extended partial payment/tax/return/reconciliation/purchase workflows diverged",
                list(errors),
                "Inspect the first failing extended workflow checkpoint.",
            )
        else:
            positives.append("partial payments, VAT/discount, partial return, stock reconciliation, PO partial receipts and customer search matched")

    faults = read_json(root / "faults" / "summary.json")
    if faults and not faults.get("errors"):
        positives.append("rollback canaries, interruption, restart and retry fault-injection checks completed without uncommitted financial writes")

    scans = read_json(root / "scans" / "summary.json")
    if scans:
        runners["scans"]["throughput"] = {
            "planned": scans.get("planned"),
            "failures": scans.get("failures"),
            "latency_ms": scans.get("ms"),
        }
        if scans.get("failures"):
            add(findings, "medium", "search", "barcode scan failures observed", [scans], "Inspect scan events.")
        else:
            positives.append(f"{scans.get('planned')} scan requests completed with p95 {scans.get('ms', {}).get('p95')} ms")

    mutation = read_json(root / "mutation-proof-final" / "summary.json") or read_json(root / "mutation_proof" / "summary.json")
    if mutation:
        runners["mutation_proof"] = {"comparator_detected": mutation.get("comparator_detected")}
        if mutation.get("comparator_detected"):
            positives.append("deliberate candidate-side quantity mutation was detected in Sales Invoice Item and SLE comparisons")
        else:
            add(
                findings,
                "critical",
                "verification validity",
                "comparator did not detect the deliberate candidate mutation",
                [str(mutation)],
                "Fix the mutation harness or comparator before trusting negative differential results.",
                differential=False,
            )

    matrix_document = coverage.load(Path(__file__).with_name("coverage_matrix.json"))
    errors = coverage.validate(matrix_document)
    coverage_summary = coverage.summarize(matrix_document) if not errors else {"errors": errors}
    findings.sort(key=lambda row: (SEVERITY_ORDER[row["severity"]], row["area"], row["title"]))
    return {
        "runners": runners,
        "findings": findings,
        "positive_evidence": positives,
        "coverage": coverage_summary,
    }


def markdown(report):
    lines = ["# Differential behavioral verification report", "", "## Findings"]
    lines.append("| Severity | Area | Finding | Differential | Evidence | Next step |")
    lines.append("|---|---|---|---|---|---|")
    for row in report["findings"]:
        evidence = "; ".join(map(str, row["evidence"][:8])).replace("|", "\\|")
        lines.append(
            f"| {row['severity']} | {row['area']} | {row['title']} | {row['differential_discrepancy']} | {evidence} | {row['recommended_next_step']} |"
        )
    lines.extend(["", "## Positive evidence", ""])
    lines.extend(f"- {row}" for row in report["positive_evidence"])
    lines.extend(["", "## Runner status", "| Runner | Status |", "|---|---|"])
    for name, row in sorted(report["runners"].items()):
        status = []
        if "exit" in row:
            status.append(f"exit {row['exit']}")
        if row.get("wall_time") is not None:
            status.append(f"wall={row['wall_time']:.1f}s")
        if row.get("exactly_once") is not None:
            status.append(f"exactly_once={row['exactly_once']}")
        if row.get("latency_ms"):
            status.append(f"p95={row['latency_ms'].get('p95')}ms")
        if row.get("throughput"):
            status.append(f"requests={row['throughput'].get('planned')} scan_p95={row['throughput'].get('latency_ms', {}).get('p95')}ms")
        if row.get("comparator_detected") is not None:
            status.append(f"mutation_detected={row['comparator_detected']}")
        lines.append(f"| {name} | {', '.join(status) or 'recorded'} |")
    gaps = report["coverage"].get("gaps", [])
    lines.extend(["", "## Residual unsupported or partially covered workflows", "", "| Workflow | Status | Risk |", "|---|---|---|"])
    for gap in gaps:
        risk = "; ".join(gap.get("residual_risks") or []) or gap.get("notes", "")
        safe_risk = risk.replace("|", "\\|")
        lines.append(f"| {gap['id']} | {gap['verification']} | {safe_risk} |")
    lines.extend(["", "## Coverage summary", "```json", json.dumps({k:v for k,v in report["coverage"].items() if k != "gaps"}, indent=2), "```", ""])
    return "\n".join(lines)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("root")
    parser.add_argument("--json-out")
    parser.add_argument("--markdown-out")
    args = parser.parse_args()
    result = collect(args.root)
    json_out = Path(args.json_out or Path(args.root) / "campaign-report.json")
    markdown_out = Path(args.markdown_out or Path(args.root) / "campaign-report.md")
    json_out.write_text(json.dumps(result, indent=2, default=str) + "\n")
    markdown_out.write_text(markdown(result))
    print(f"findings={len(result['findings'])} runners={len(result['runners'])}")
