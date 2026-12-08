#!/usr/bin/env python3
"""Replay the PR 264 acceptance export against the retained, pre-Rust Python A.csv.

Run in KhitmeeERPNext WSL. Measures file rendering only; no HTTP enqueue,
fixture restore or shared cache writes.
"""
import argparse
import hashlib
import json
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "perf-suite" / "seasonal"))
from csv_export_compare import PINNED_EXPORT_CURRENCY_PRECISION, compare_csv_files

BASELINE_SHA = "d332c8fe19ba07ada175b2d6a851ca864ead6a72581957153e22ad1236dd0a70"
SITE_CONFIG = Path("/var/lib/docker/volumes/perf-sites/_data/bench-loadtest.localhost/site_config.json")
FILTERS = {"company": "Khit Me Distribution", "from_date": "2025-11-27", "to_date": "2026-11-26", "group_by": "Invoice"}


def docker_output(*args):
    return subprocess.check_output(["docker", *args], text=True).strip()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True, help="new private directory on WSL ext4")
    parser.add_argument("--retained-segments", type=Path, help="measure three render-only trials with an existing read-only cache")
    args = parser.parse_args()
    baseline = args.baseline.resolve(strict=True)
    with baseline.open("rb") as handle:
        if hashlib.file_digest(handle, "sha256").hexdigest() != BASELINE_SHA:
            parser.error("baseline differs from the pre-Rust acceptance artifact")
    project = '{{index .Config.Labels "com.docker.compose.project"}}'
    if docker_output("inspect", "-f", project, "khitmee-perf-db-1") != "khitmee-perf":
        parser.error("database is not owned by khitmee-perf")
    if docker_output("network", "inspect", "-f", project.replace(".Config.Labels", ".Labels"), "khitmee-perf_default") != "khitmee-perf":
        parser.error("network is not owned by khitmee-perf")
    if not SITE_CONFIG.is_file():
        parser.error("missing perf fixture configuration")
    output = args.out.resolve()
    options = []
    arms = ("cold", "warm")
    if args.retained_segments:
        cache = args.retained_segments.resolve(strict=True)
        prior = cache.parent / "warm.csv"
        if cache.name != "segments" or not cache.is_dir() or not any(cache.glob("*.kps")) or not prior.is_file():
            parser.error("expected a replay/segments directory with its previously rendered warm.csv")
        with prior.open("rb") as handle:
            if hashlib.file_digest(handle, "sha256").hexdigest() != BASELINE_SHA:
                parser.error("the cache's previous warm export did not match the pinned Python file")
        options = ["-v", f"{cache}:/fixture/segments:ro", "-e", "KHITMEE_REPLAY_RETAINED_SEGMENTS=1"]
        arms = ("warm-1", "warm-2", "warm-3")
    output.mkdir(mode=0o700, exist_ok=False)
    subprocess.run([
        "docker", "run", "--rm", "--network", "khitmee-perf_default", "--memory=2g",
        "-v", f"{ROOT / 'backend-rust'}:/work:ro", "-v", "khitmee-cargo-registry:/usr/local/cargo/registry",
        "-v", "khitmee-rust-target:/target", "-v", f"{SITE_CONFIG}:/fixture/site_config.json:ro",
        "-v", f"{output}:/evidence", "-w", "/work", *options, "-e", "CARGO_TARGET_DIR=/target", "khitmee-rust-builder:local",
        "cargo", "test", "--offline", "--locked", "--release", "-p", "khitmee-profit", "--test", "perf_export_replay",
        "--", "--ignored",
    ], check=True)
    passed = True
    for arm in arms:
        if args.retained_segments:
            actual = output / "replay" / f"{arm}.csv"
            with actual.open("rb") as handle:
                digest = hashlib.file_digest(handle, "sha256").hexdigest()
            timing = json.loads((output / "replay" / f"{arm}.json").read_bytes())
            exact = digest == BASELINE_SHA and actual.stat().st_size == baseline.stat().st_size
            passed &= exact
            receipt = dict(timing, exact_bytes=exact, sha256=digest, bytes=actual.stat().st_size,
                           scope="render only; retained segments supplied, not enqueue or download")
            (output / f"{arm}-comparison.json").write_text(json.dumps(receipt, indent=2) + "\n")
            print(json.dumps(receipt))
            continue
        receipt = compare_csv_files(baseline, output / "replay" / f"{arm}.csv", FILTERS,
                                    PINNED_EXPORT_CURRENCY_PRECISION, scratch_dir=output)
        # A multiset can match after swapping two bundle children. An exact-output
        # claim must cover their positions and the rendered total, not just money.
        exact = receipt["passed"] and receipt["exact_bytes"] and receipt["expected_csv"]["sha256"] == BASELINE_SHA
        receipt["exact_replay_passed"] = exact
        passed &= exact
        (output / f"{arm}-comparison.json").write_text(json.dumps(receipt, indent=2) + "\n")
        print(f"{arm}: logical={receipt['passed']} exact={exact} sha256={receipt['actual_csv']['sha256']}")
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
