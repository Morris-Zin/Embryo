"""Verify and replay the frozen comparator on the portable browser matrices."""

import argparse
import hashlib
import json
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parent


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def content_path(relative):
    path = (ROOT / relative).resolve()
    if not path.is_relative_to(ROOT):
        raise ValueError(f"Artifact path escapes evidence directory: {relative}")
    return path


def checked_artifact(record):
    path = content_path(record["path"])
    data = path.read_bytes()
    if sha256(data) != record["sha256"]:
        raise ValueError(f"Artifact checksum mismatch: {record['path']}")
    return data


def compare_matrix(comparator, gate, entry):
    inputs = entry["inputs"]
    for side, record in inputs.items():
        data = json.loads(checked_artifact(record))
        for field in ("gitCommit", "fixtureAssetsSha256"):
            if data["meta"][field] != record[field]:
                raise ValueError(f"{side} {field} disagrees with the manifest")
    result = subprocess.run(
        [
            "node",
            comparator,
            inputs["baseline"]["path"],
            inputs["candidate"]["path"],
            "--gate",
            gate["path"],
        ],
        cwd=ROOT,
        capture_output=True,
        text=True,
        check=False,
    )
    if result.returncode not in (0, 1):
        raise RuntimeError(
            result.stderr.strip() or f"Comparator exited with {result.returncode}"
        )
    report = json.loads(result.stdout)
    values = {key: report[key] for key in ("rows", "checks")}
    canonical = json.dumps(
        values,
        sort_keys=True,
        separators=(",", ":"),
        ensure_ascii=True,
        allow_nan=False,
    )
    if sha256(canonical.encode()) != entry["comparatorValuesSha256"]:
        raise ValueError("Comparator rows or checks differ from the archive")
    latency = [
        check for check in report["checks"] if check["metric"] != "heapGrowthBytes"
    ]
    heap = [check for check in report["checks"] if check["metric"] == "heapGrowthBytes"]
    counts = {
        "cells": len(report["rows"]),
        "latencyPassed": sum(check["pass"] for check in latency),
        "latencyChecks": len(latency),
        "heapPassed": sum(check["pass"] for check in heap),
        "heapChecks": len(heap),
    }
    if counts != entry["counts"]:
        raise ValueError("Comparator gate totals disagree with the manifest")
    return {
        "comparisonVerified": True,
        "gatePassed": result.returncode == 0,
        **counts,
    }, report


def main():
    manifest = json.loads((ROOT / "matrix-manifest.json").read_bytes())
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--comparator",
        type=Path,
        default=ROOT.parents[2] / manifest["comparator"]["repoPath"],
    )
    parser.add_argument("--matrix", choices=list(manifest["matrices"]))
    parser.add_argument(
        "--details",
        action="store_true",
        help="Include every stock comparator row and check",
    )
    options = parser.parse_args()
    comparator = options.comparator.resolve()
    if sha256(comparator.read_bytes()) != manifest["comparator"]["sha256"]:
        raise ValueError(
            "Comparator checksum mismatch. Use the source revision in the manifest."
        )
    gate = manifest["gate"]
    checked_artifact(gate)
    output = {}
    for name, entry in manifest["matrices"].items():
        if options.matrix and name != options.matrix:
            continue
        summary, report = compare_matrix(comparator, gate, entry)
        output[name] = (
            {"summary": summary, "comparison": report} if options.details else summary
        )
    print(json.dumps(output, indent=2))


if __name__ == "__main__":
    main()
