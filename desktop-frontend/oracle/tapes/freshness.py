"""Check corpus freshness and summarize changes without logging response contents."""

import argparse
from pathlib import Path
import re
import sys

from tape import Store, canonical_json, digest

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "e2e"))
from run import SCENARIO_DIRS
from scenario import load_scenarios


def current(store, oracle, scenarios):
    if not (store.root / "manifest.json").is_file():
        return False
    manifest = store.manifest()
    if (not scenarios or manifest["oracle"] != oracle or manifest["failures"]
            or manifest["scenarios"].keys() != scenarios.keys()):
        return False
    for name, scenario in scenarios.items():
        tape = store.tape(manifest["scenarios"][name])
        if ("native_extra" not in tape or tape["name"] != name or tape["oracle_key"] != manifest["oracle_key"]
                or tape["scenario_hash"] != digest(canonical_json(scenario))):
            return False
    return True


def verify_committed(store):
    manifest = store.manifest()
    marker = (store.root / "manifest.sha256").read_text(encoding="ascii").strip()
    if marker != digest(canonical_json(manifest)):
        raise ValueError("Oracle tape manifest differs from its committed SHA-256")
    if not current(store, manifest["oracle"], load_scenarios(SCENARIO_DIRS)):
        raise ValueError("Committed corpus does not cover the complete scenario inventory")
    objects = set()
    for identifier in manifest["scenarios"].values():
        tape = store.tape(identifier)
        rows = tape["bootstrap"] + tape["native_extra"]
        for step in tape["steps"]:
            rows.extend(step["traffic"])
            if step["image"]:
                objects.add(("png", step["image"]["png"]))
        objects.update(("http", row["response"]["body"]) for row in rows if row.get("response"))
    for kind, identifier in sorted(objects):
        store.read(kind, identifier)
    print(f"Verified {len(manifest['scenarios'])} tapes, {len(objects)} referenced objects, manifest {marker}")


def differences(old, new):
    after = new.manifest()
    if not (old.root / "manifest.json").is_file():
        return {"oracle_changed": True, "added": sorted(after["scenarios"]), "removed": [], "changed": {}}
    before = old.manifest()
    previous, latest = before["scenarios"], after["scenarios"]
    changed = {}
    for name in sorted(previous.keys() & latest.keys()):
        if previous[name] == latest[name]:
            continue
        left, right = old.tape(previous[name]), new.tape(latest[name])
        aspects = []
        if left["scenario_hash"] != right["scenario_hash"]:
            aspects.append("definition")
        if left["bootstrap"] != right["bootstrap"]:
            aspects.append("bootstrap")
        if left.get("native_extra") != right.get("native_extra"):
            aspects.append("native_extra")
        for field in ("traffic", "outcome", "image"):
            if [step[field] for step in left["steps"]] != [step[field] for step in right["steps"]]:
                aspects.append(field)
        if aspects:
            changed[name] = aspects
    return {"oracle_changed": before["oracle"] != after["oracle"],
            "added": sorted(latest.keys() - previous.keys()),
            "removed": sorted(previous.keys() - latest.keys()), "changed": changed}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="mode", required=True)
    check = commands.add_parser("check")
    check.add_argument("corpus", type=Path)
    check.add_argument("--erpnext-version", required=True)
    check.add_argument("--frappe-version", required=True)
    check.add_argument("--site-data-hash", required=True)
    diff = commands.add_parser("diff")
    diff.add_argument("before", type=Path)
    diff.add_argument("after", type=Path)
    verify = commands.add_parser("verify")
    verify.add_argument("corpus", type=Path)
    args = parser.parse_args()
    if args.mode == "diff":
        print(canonical_json(differences(Store(args.before), Store(args.after))).decode())
        return 0
    if args.mode == "verify":
        verify_committed(Store(args.corpus))
        return 0
    if not re.fullmatch(r"[0-9a-f]{64}", args.site_data_hash):
        parser.error("Expected a lowercase SHA-256 site-data hash")
    oracle = {"erpnext": args.erpnext_version, "frappe": args.frappe_version, "site": args.site_data_hash}
    return int(not current(Store(args.corpus), oracle, load_scenarios(SCENARIO_DIRS)))


if __name__ == "__main__":
    raise SystemExit(main())
