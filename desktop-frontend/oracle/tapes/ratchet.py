"""Summarize replay evidence and compare it against the exact base revision."""

import argparse
from collections import Counter
import json
from pathlib import Path

from tape import atomic_write, canonical_json

FORMAT = 1


def summarize(report, revision):
    return {
        "format": FORMAT,
        "revision": revision,
        "oracle": report.get("oracle"),
        "scenarios": {
            name: {
                "status": scenario["status"],
                "unmatched_writes": [
                    request
                    for step in scenario.get("steps", [])
                    for request in step.get("requests", {}).get("unmatched_writes", [])
                ],
            }
            for name, scenario in report["scenarios"].items()
        },
    }


def compare(base, current):
    regressions, improvements = [], []
    for name, result in sorted(current["scenarios"].items()):
        prior = base["scenarios"].get(name, {})
        old, new = prior.get("status"), result["status"]
        if old == "PASS" and new != "PASS":
            regressions.append(f"{name}: {old} → {new}")
        elif old != "PASS" and new == "PASS":
            improvements.append(f"{name}: {old or 'new scenario'} → {new}")
        old_writes = Counter(map(canonical_json, prior.get("unmatched_writes", [])))
        new_writes = Counter(map(canonical_json, result["unmatched_writes"]))
        for changes, messages, description in (
            (new_writes - old_writes, regressions, "new"),
            (old_writes - new_writes, improvements, "removed"),
        ):
            # Stopping before an action gives no evidence that its write improved.
            if description == "removed" and new != "PASS":
                continue
            for key, count in sorted(changes.items()):
                request = json.loads(key)
                messages.append(f"{name}: {count} {description} unmatched "
                                f"{request['method']} {request['path']}")
    return regressions, improvements


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", type=Path, required=True)
    parser.add_argument("--revision", required=True)
    parser.add_argument("--publish", type=Path)
    parser.add_argument("--baseline", type=Path)
    parser.add_argument("--base-revision")
    args = parser.parse_args()
    if not (args.publish or args.baseline) or (args.baseline and not args.base_revision):
        parser.error("Supply --publish or --baseline with --base-revision")
    current = summarize(json.loads(args.report.read_bytes()), args.revision)
    if args.publish:
        atomic_write(args.publish, canonical_json(current) + b"\n")
    if args.baseline and current["scenarios"]:
        base = json.loads(args.baseline.read_bytes())
        if (base["format"] != FORMAT or base["revision"] != args.base_revision
                or base["oracle"] != current["oracle"]):
            parser.error("Baseline revision, format, or oracle differs; regenerate the replay baseline")
        regressions, improvements = compare(base, current)
        for message in improvements:
            print(f"Improvement: {message}")
        for message in regressions:
            print(f"Regression: {message}")
        print(f"Replay ratchet: {len(regressions)} regressions, {len(improvements)} improvements")
        return int(bool(regressions))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
