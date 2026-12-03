"""Summarize replay evidence and compare it against the exact base revision."""

import argparse
from collections import Counter
from datetime import UTC, date, datetime
import json
from pathlib import Path
import subprocess

from tape import atomic_write, canonical_json

FORMAT = 2
STATUSES = {"PASS", "FAIL", "BLOCKED"}
QUARANTINE_PATH = "desktop-frontend/oracle/tapes/tape-quarantine.json"


def read_evidence(path):
    return parse_evidence(path.read_bytes())


def parse_evidence(data):
    def unique_keys(pairs):
        result = {}
        for key, value in pairs:
            if key in result:
                raise ValueError(f"Duplicate evidence key: {key}")
            result[key] = value
        return result

    return json.loads(data, object_pairs_hook=unique_keys)


def validate_quarantine(records):
    if not isinstance(records, dict):
        raise ValueError("Tape quarantine must be an object keyed by scenario ID")
    for name, entry in records.items():
        if (not name.strip() or not isinstance(entry, dict)
                or set(entry) != {"owner", "expires", "reason"}
                or not all(isinstance(value, str) and value.strip() for value in entry.values())):
            raise ValueError(f"Quarantine {name!r} requires owner, expires, and reason")
        try:
            if date.fromisoformat(entry["expires"]).isoformat() != entry["expires"]:
                raise ValueError
        except ValueError as error:
            raise ValueError(f"Quarantine {name!r} expires must be a UTC date (YYYY-MM-DD)") from error
    return records


def base_quarantine(revision):
    if not subprocess.check_output(["git", "ls-tree", "--name-only", revision, "--", QUARANTINE_PATH]):
        return {}
    return validate_quarantine(parse_evidence(
        subprocess.check_output(["git", "show", f"{revision}:{QUARANTINE_PATH}"])
    ))


def summarize(report, revision):
    return {
        "format": FORMAT,
        "revision": revision,
        "oracle": report["oracle"],
        "corpus_digest": report["corpus_digest"],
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


def compare(base, current, selection, quarantined=()):
    regressions, improvements = [], []
    expected = set(selection["expected"])
    added = set(selection["added"])
    removals = set(selection["removals"])
    if (len(expected) != len(selection["expected"]) or len(added) != len(selection["added"])
            or expected & added or removals - expected):
        raise ValueError("Replay selection has inconsistent scenario IDs")
    required = (expected | added) - removals
    regressions.extend(f"{name}: missing base result" for name in sorted(expected - base["scenarios"].keys()))
    regressions.extend(f"{name}: invalid base replay status" for name in sorted(expected & base["scenarios"].keys())
                       if base["scenarios"][name]["status"] not in STATUSES)
    regressions.extend(f"{name}: missing candidate result (deleted or not replayed)"
                       for name in sorted(required - current["scenarios"].keys()))
    regressions.extend(f"{name}: unexpected candidate result"
                       for name in sorted(current["scenarios"].keys() - required))
    for name, result in sorted(current["scenarios"].items()):
        prior = base["scenarios"].get(name, {})
        old, new = prior.get("status"), result["status"]
        if new not in STATUSES:
            regressions.append(f"{name}: invalid replay status")
            continue
        if name not in quarantined or {old, new} != {"PASS", "FAIL"}:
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


def check_identity(base, current, revision):
    if (base["format"] != FORMAT or base["revision"] != revision
            or not current["oracle"] or base["oracle"] != current["oracle"]
            or not current["corpus_digest"] or base["corpus_digest"] != current["corpus_digest"]):
        raise ValueError("Baseline revision, format, oracle, or corpus differs; regenerate the replay baseline")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", type=Path, required=True)
    parser.add_argument("--revision", required=True)
    parser.add_argument("--publish", type=Path)
    parser.add_argument("--baseline", type=Path)
    parser.add_argument("--base-revision")
    parser.add_argument("--selection", type=Path)
    args = parser.parse_args()
    if not (args.publish or args.baseline) or (args.baseline and not (args.base_revision and args.selection)):
        parser.error("Supply --publish or --baseline with --base-revision and --selection")
    try:
        checkout_quarantine = Path(__file__).with_name(Path(QUARANTINE_PATH).name)
        if checkout_quarantine.is_file():
            validate_quarantine(read_evidence(checkout_quarantine))
        current = summarize(read_evidence(args.report), args.revision)
        if args.baseline:
            base = read_evidence(args.baseline)
            check_identity(base, current, args.base_revision)
            selection = read_evidence(args.selection)
            if selection["base_revision"] != args.base_revision:
                raise ValueError("Replay selection is for a different base revision")
            if selection["no_impact"] is not (not (selection["expected"] or selection["added"])):
                raise ValueError("Replay selection has inconsistent impact metadata")
            quarantine = base_quarantine(args.base_revision)
            today = datetime.now(UTC).date().isoformat()
            active = {name for name, entry in quarantine.items() if entry["expires"] > today}
            regressions, improvements = compare(base, current, selection, active)
        elif not current["scenarios"]:
            selection = read_evidence(args.selection) if args.selection else None
            if selection is None or selection["base_revision"] != args.revision or selection["expected"]:
                raise ValueError("Cannot publish an empty replay baseline without an empty base selection")
    except (KeyError, OSError, ValueError, subprocess.CalledProcessError) as error:
        parser.error(str(error))
    if args.publish:
        atomic_write(args.publish, canonical_json(current) + b"\n")
    if args.baseline:
        if selection["no_impact"]:
            print("Verified no impacted Desk scenarios")
        for name, reason in sorted(selection["removals"].items()):
            print(f"Approved tape removal: {name}: {reason}")
        for name, entry in sorted(quarantine.items()):
            state = "Quarantined" if name in active else "Expired quarantine"
            old = base["scenarios"].get(name, {}).get("status", "not selected")
            new = current["scenarios"].get(name, {}).get("status", "not selected")
            print(f"{state}: {name}: {old} → {new}, "
                  f"owner {entry['owner']}, expiry {entry['expires']} UTC, {entry['reason']}")
        for message in improvements:
            print(f"Improvement: {message}")
        for message in regressions:
            print(f"Regression: {message}")
        print(f"Replay ratchet: {len(regressions)} regressions, {len(improvements)} improvements, "
              f"{len(active)} active quarantines")
        return int(bool(regressions))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
