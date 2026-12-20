import argparse
import importlib.util
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

import reset_lane
from bench import LANE, Log

TOOLS = Path(__file__).parents[2] / "tools"


def generation_python():
    configured = os.environ.get("RELIABILITY_GENERATION_PYTHON")
    if configured:
        return configured
    if sys.version_info >= (3, 12) and importlib.util.find_spec("hypothesis") is not None:
        return sys.executable
    pyenv = Path.home() / ".pyenv/versions/3.12.16/bin/python"
    if pyenv.exists():
        return str(pyenv)
    return shutil.which("python3.12") or sys.executable


def run_seed(root, lane, seed, minimum_classes):
    artifact = root / f"artifact-{seed}.json"
    env = dict(os.environ, PYTHONPATH=str(TOOLS), RELIABILITY_LANE=str(lane))
    generate = subprocess.run(
        [
            generation_python(),
            "stateful_generate.py",
            str(artifact),
            str(seed),
            "--minimum-classes",
            str(minimum_classes),
        ],
        cwd=Path(__file__).parent,
        env=env,
        check=False,
        stdout=(root / f"generate-{seed}.log").open("w"),
        stderr=subprocess.STDOUT,
    )
    if generate.returncode or not artifact.exists():
        return {"seed": seed, "exit": generate.returncode, "generation_failed": True}
    reset_lane.reset_pair(lane)
    output = root / f"run-{seed}"
    replay = subprocess.run(
        [sys.executable, "stateful.py", str(output), str(artifact)],
        cwd=Path(__file__).parent,
        env=env,
        check=False,
        stdout=(root / f"stateful-{seed}.log").open("w"),
        stderr=subprocess.STDOUT,
    )
    result = {"seed": seed, "exit": replay.returncode}
    summary = output / "summary.json"
    if summary.exists():
        data = json.loads(summary.read_text())
        result.update(
            planned_operations=data["planned_operations"],
            executed_operations=data["executed_operations"],
            coverage_classes=data["coverage_classes"],
            failures=data["failures"],
            comparison_errors=len(data["comparison"]["errors"]),
            bin_mismatch_count=data["comparison"]["bin_mismatch_count"],
        )
    return result


def run(log, lane, seeds, minimum_classes):
    if LANE != lane:
        raise RuntimeError("requires the selected disposable reliability lane")
    rows = [run_seed(log.root, lane, seed, minimum_classes) for seed in seeds]
    failures = [
        seed
        for seed, row in zip(seeds, rows)
        if row.get("exit") or row.get("generation_failed") or row.get("failures")
    ]
    log.save(
        "summary",
        {"lane": lane, "seeds": rows, "failures": failures, "minimum_classes": minimum_classes},
    )
    return int(bool(failures))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("output")
    parser.add_argument("lane", type=int)
    parser.add_argument("seeds", type=int, nargs="+")
    parser.add_argument("--minimum-classes", type=int, default=5)
    args = parser.parse_args()
    if len(set(args.seeds)) != len(args.seeds):
        parser.error("supply unique seeds")
    raise SystemExit(run(Log(args.output), args.lane, args.seeds, args.minimum_classes))
