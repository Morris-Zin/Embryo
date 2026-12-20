import argparse
import json
import os
import subprocess
import sys
from pathlib import Path

import reset_lane
from bench import LANE, Log


def operation_key(operation):
    return json.dumps(operation, sort_keys=True)


def removal_closure(operations, index):
    removed_refs = set()
    removed = set()

    def mark(position):
        if position in removed:
            return
        removed.add(position)
        ref = operations[position].get("ref")
        if ref:
            removed_refs.add(ref)

    mark(index)
    changed = True
    while changed:
        changed = False
        for position, operation in enumerate(operations):
            if position in removed:
                continue
            if operation.get("against_ref") in removed_refs or (
                operation["type"] == "cancel" and operation.get("ref") in removed_refs
            ):
                mark(position)
                changed = True
    return [operation for position, operation in enumerate(operations) if position not in removed]


def _repost_error_category(message):
    text = str(message)
    if text.startswith("repost drain failed"):
        return "drain_failed"
    if "still pending" in text:
        return "pending_timeout"
    return "other"


def fingerprint(summary):
    comparison = summary.get("comparison", {})
    fields = sorted(
        {
            f"{row[0]}.{row[1]}"
            for error in comparison.get("errors", [])
            if error and error[0] == "differential"
            for row in error[3]
            if isinstance(row, list) and len(row) > 1
        }
    )
    stopped = summary.get("stopped") or {}
    stopped_part = None
    if stopped:
        stopped_part = {
            "type": stopped.get("type"),
            "arms": sorted(
                (
                    arm,
                    result.get("ok"),
                    (result.get("error", "").split("'error': '")[-1].split("'") or [""])[0],
                )
                for arm, result in stopped.get("arms", {}).items()
            ),
        }
    repost = sorted(
        {
            (arm, _repost_error_category(msg))
            for arm, rows in (comparison.get("repost_errors") or {}).items()
            for msg in (rows or [])
        }
    )
    return {
        "stopped": stopped_part,
        "fields": fields,
        "audit": sorted(
            (arm, row[-1] if row else "")
            for arm, rows in comparison.get("audit_errors", {}).items()
            for row in rows
        ),
        "repost": repost,
        "bins": bool(comparison.get("bin_mismatch_count")),
    }


def minimize(artifact, replay, log):
    current = list(artifact["operations"])
    initial = replay(current, 0)
    if not initial.get("failures"):
        raise ValueError("initial sequence does not fail; nothing to minimize")
    target = fingerprint(initial)
    rounds = [{"operations": len(current), "kept": True, "initial": True}]
    cache = {}
    improved = True
    while improved:
        improved = False
        for index in range(len(current)):
            candidate = removal_closure(current, index)
            if not candidate or len(candidate) == len(current):
                continue
            key = json.dumps([operation_key(operation) for operation in candidate], sort_keys=True)
            result = cache.get(key)
            if result is None:
                result = replay(candidate, len(rounds))
                cache[key] = result
            kept = bool(result.get("failures")) and fingerprint(result) == target
            rounds.append(
                {
                    "operations": len(candidate),
                    "removed": current[index].get("ref"),
                    "kept": kept,
                }
            )
            log.save("rounds", rounds)
            if kept:
                current = candidate
                improved = True
                break
    minimized = dict(artifact, operations=current)
    log.save("minimized", minimized)
    log.save(
        "summary",
        {
            "initial_operations": len(artifact["operations"]),
            "minimized_operations": len(current),
            "rounds": rounds,
            "failure_fingerprint": target,
        },
    )
    return minimized


def write_artifact(path, artifact, operations):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(dict(artifact, operations=operations), indent=2) + "\n")


def live_replay(lane, artifact, root):
    def replay(operations, iteration):
        if LANE != lane:
            raise RuntimeError("live minimization requires the selected disposable lane")
        directory = root / f"replay-{iteration}"
        artifact_path = directory / "artifact.json"
        write_artifact(artifact_path, artifact, operations)
        reset_lane.reset_pair(lane)
        env = dict(os.environ, RELIABILITY_LANE=str(lane))
        subprocess.run(
            [sys.executable, "stateful.py", str(directory / "run"), str(artifact_path)],
            cwd=Path(__file__).parent,
            env=env,
            stdout=(directory / "stateful.stdout").open("w"),
            stderr=subprocess.STDOUT,
        )
        summary_path = directory / "run" / "summary.json"
        if not summary_path.exists():
            return {"failures": True, "comparison": {}, "stopped": {"type": "runner"}}
        return json.loads(summary_path.read_text())

    return replay


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("output")
    parser.add_argument("artifact")
    parser.add_argument("lane", type=int)
    args = parser.parse_args()
    artifact = json.loads(Path(args.artifact).read_text())
    log = Log(args.output)
    minimize(artifact, live_replay(args.lane, artifact, log.root), log)
