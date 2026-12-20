import argparse
import json
import os
import subprocess
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import reset_lane
from bench import HERE

PY = sys.executable


def command_log(path, command, env):
    with path.open("w") as out:
        proc = subprocess.run(command, cwd=HERE, env=env, stdout=out, stderr=subprocess.STDOUT)
    return proc.returncode


def run_step(step, out, seed, paired_count, stateful_seeds):
    out = Path(out)
    name, lane, fresh, argv = step
    env = dict(os.environ, RELIABILITY_LANE=str(lane))
    started = time.time()
    if fresh:
        reset_lane.reset_pair(lane)
    command = [PY, *argv(out, seed, paired_count, stateful_seeds)]
    rc = command_log(out / f"{name}.log", command, env)
    (out / f"{name}.exit").write_text(str(rc) + "\n")
    return {"name": name, "lane": lane, "exit": rc, "wall_time": time.time() - started}


def steps():
    return [
        ("paired", 2, True, lambda out, seed, count, seeds: ["paired.py", str(out / "paired"), str(seed), str(count), "--batch", "100"]),
        ("review", 2, False, lambda out, *_: ["review.py", str(out / "review"), str(out / "paired")]),
        ("intents", 2, False, lambda out, *_: ["intents.py", str(out / "intents"), str(out / "paired")]),
        ("fifo", 2, False, lambda out, *_: ["fifo.py", str(out / "fifo"), str(out / "paired")]),
        ("journeys", 3, True, lambda out, *_: ["journeys.py", str(out / "journeys"), "C3", "10"]),
        ("receiving", 3, True, lambda out, *_: ["receiving.py", str(out / "receiving"), "C3"]),
        ("races", 3, True, lambda out, *_: ["races.py", str(out / "races"), "C3"]),
        ("overlap", 3, True, lambda out, *_: ["overlap.py", str(out / "overlap"), "C3", "--offset", "220"]),
        ("late_receipt", 3, True, lambda out, *_: ["late_receipt.py", str(out / "late_receipt"), "C3", "KM-00185"]),
        ("reports", 4, True, lambda out, *_: ["reports.py", str(out / "reports"), "C4"]),
        ("freshness", 4, True, lambda out, *_: ["freshness.py", str(out / "freshness"), "C4", "KM-00186"]),
        ("scans", 4, True, lambda out, *_: ["scans.py", str(out / "scans")]),
        ("large", 4, True, lambda out, *_: ["large.py", str(out / "large"), "C4", "1000"]),
        ("extended", 5, True, lambda out, *_: ["extended.py", str(out / "extended"), "X5", "--offset", "400"]),
        ("stateful", 5, False, lambda out, seed, count, seeds: ["stateful_campaign.py", str(out / "stateful"), "5", *map(str, seeds)]),
        ("faults", 6, True, lambda out, *_: ["faults.py", str(out / "faults"), "F6"]),
        (
            "concurrency",
            1,
            False,
            lambda out, seed, count, seeds: [
                "concurrency_matrix.py",
                str(out / "concurrency"),
                str(seed + 400),
                "30",
                "--levels",
                "1",
                "5",
                "10",
                "20",
                "30",
                "--single",
                "--reports",
            ],
        ),
    ]


def run_campaign(output, seed, paired_count, stateful_seeds, parallel, skip=()):
    root = Path(output)
    root.mkdir(parents=True, exist_ok=False)
    skipped = set(skip)
    queue = [step for step in steps() if step[0] not in skipped]
    started = time.time()
    results = []
    with ThreadPoolExecutor(parallel) as pool:
        pending = []
        while queue or pending:
            busy_lanes = {step[1] for step, _ in pending}
            progressed = False
            for step in list(queue):
                if len(pending) >= parallel:
                    break
                if step[1] in busy_lanes:
                    continue
                future = pool.submit(run_step, step, root, seed, paired_count, stateful_seeds)
                pending.append((step, future))
                queue.remove(step)
                busy_lanes.add(step[1])
                progressed = True
            done = [(step, future) for step, future in pending if future.done()]
            for step, future in done:
                results.append(future.result())
                pending.remove((step, future))
                (root / "results.json").write_text(json.dumps(results, indent=2) + "\n")
            if not done and not progressed:
                time.sleep(0.5)
    failures = [row["name"] for row in results if row["exit"]]
    summary = {
        "seed": seed,
        "paired_count": paired_count,
        "stateful_seeds": stateful_seeds,
        "parallel": parallel,
        "skipped": sorted(skipped),
        "wall_time": time.time() - started,
        "results": results,
        "nonzero_steps": failures,
    }
    (root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    return int(bool(failures) or not results)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("output")
    parser.add_argument("seed", type=int)
    parser.add_argument("--paired-count", type=int, default=200)
    parser.add_argument("--stateful-seeds", type=int, nargs="+", default=[101, 202, 303])
    parser.add_argument("--parallel", type=int, default=3, choices=range(1, 7))
    parser.add_argument("--skip", nargs="+", default=[], choices=[step[0] for step in steps()])
    args = parser.parse_args()
    if len(set(args.stateful_seeds)) != len(args.stateful_seeds):
        parser.error("stateful seeds must be unique")
    raise SystemExit(run_campaign(args.output, args.seed, args.paired_count, args.stateful_seeds, args.parallel, args.skip))
