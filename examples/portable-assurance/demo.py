"""Exercise an installed verifier and Autoloop from a new Git repository."""

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path
from tempfile import TemporaryDirectory

_PROJECT = ".embryo/verify.toml"
_LAW = "overlap.half_open"
_SOURCE = "src/overlap.sh"
_RUN = "interval-check"
_CANARY = ".embryo/canaries/touching-intervals.json"


def run_demo(directory):
    repo = directory / "intervals"
    shutil.copytree(Path(__file__).with_name("repo"), repo, ignore=shutil.ignore_patterns("__pycache__"))
    executables = Path(sys.executable).parent
    environment = {key: value for key, value in os.environ.items() if key != "PYTHONPATH"}
    environment["PYTHONNOUSERSITE"] = "1"
    environment["PYTHONDONTWRITEBYTECODE"] = "1"

    def run(*args, expected=0):
        process = subprocess.run(args, cwd=repo, env=environment, capture_output=True, text=True, timeout=60)
        if process.returncode != expected:
            raise RuntimeError(f"{args} exited {process.returncode}, expected {expected}\n{process.stdout}{process.stderr}")
        return process

    def verify(*args, expected=0):
        return run(str(executables / "embryo-verify"), "--project", _PROJECT, *args, expected=expected)

    def autoloop(*args, expected=0):
        return run(str(executables / "autoloop"), "--repo", str(repo), *args, expected=expected)

    run("git", "init", "--quiet", "--initial-branch=delivery")
    run("git", "config", "user.name", "Portable assurance example")
    run("git", "config", "user.email", "example@localhost")
    run("git", "config", "commit.gpgsign", "false")
    run("git", "add", ".")
    run("git", "commit", "--quiet", "-m", "Commit the application and its judge")

    digest = verify("manifest").stdout.strip()
    if not re.fullmatch(r"[0-9a-f]{64}", digest):
        raise RuntimeError(f"unexpected manifest digest: {digest!r}")
    healthy_path = directory / "healthy.json"
    verify("run", "--tier", "edit", "--manifest-digest", digest, "--json", str(healthy_path))
    healthy = json.loads(healthy_path.read_text(encoding="utf-8"))
    if healthy["required_ids"] != [_LAW] or healthy["verdict"] != "pass":
        raise RuntimeError(f"expected a checked healthy verdict: {healthy}")

    # An external law source edit changes the judge fingerprint, even if its
    # behavior is identical. A stale manifest pin must reject it.
    law_file = repo / "checks.py"
    original_law = law_file.read_text(encoding="utf-8")
    law_file.write_text(original_law + "\n# Deliberate policy snapshot change.\n", encoding="utf-8")
    run("git", "commit", "--quiet", "-am", "Change portable judge bytes")
    verify("run", "--tier", "edit", "--manifest-digest", digest, expected=3)
    law_file.write_text(original_law, encoding="utf-8")
    run("git", "commit", "--quiet", "-am", "Restore the baseline judge")

    initial = json.loads(autoloop("init", "--run-id", _RUN, "--goal", "Preserve half-open interval semantics").stdout)
    if initial["base_branch"] != "delivery":
        raise RuntimeError(f"Autoloop did not load the repository's default branch: {initial}")
    autoloop("complete-grill", "--run-id", _RUN, "--summary", "One shell entrypoint", "--shard", "intervals=src/**")
    autoloop("lock", "--run-id", _RUN)
    run("git", "switch", "--quiet", "-c", "interval-candidate")
    autoloop("start-shard", "--run-id", _RUN, "--shard", "intervals", "--worktree", str(repo))

    source = repo / _SOURCE
    original = source.read_text(encoding="utf-8")
    wrong = original.replace('"$3" -lt "$2"', '"$3" -le "$2"')
    if original == wrong:
        raise RuntimeError("the boundary mutation did not apply")
    source.write_text(wrong, encoding="utf-8")
    run("git", "commit", "--quiet", "-am", "Count touching intervals as overlapping")
    faulty_head = run("git", "rev-parse", "HEAD").stdout.strip()
    run(sys.executable, "-B", "-m", "unittest", "test_overlap")
    red_path = directory / "counterexample.json"
    verify("run", "--tier", "edit", "--manifest-digest", digest, "--json", str(red_path), expected=1)
    red = json.loads(red_path.read_text(encoding="utf-8"))
    if [(row["id"], row["outcome"]) for row in red["results"]] != [(_LAW, "fail")]:
        raise RuntimeError(f"expected the portable law to reject the mutation: {red}")
    check_args = ("check", "--run-id", _RUN, "--shard", "intervals")
    rejected = autoloop(*check_args, expected=3)
    if _LAW not in rejected.stdout + rejected.stderr:
        raise RuntimeError(f"Autoloop rejected the candidate without the intended law failure\n{rejected.stderr}")

    source.write_text(original, encoding="utf-8")
    run("git", "commit", "--quiet", "-am", "Restore half-open boundary semantics")
    accepted = json.loads(autoloop(*check_args).stdout)
    if not accepted["ok"] or accepted["head_sha"] != run("git", "rev-parse", "HEAD").stdout.strip():
        raise RuntimeError(f"Autoloop did not bind acceptance to the repaired commit: {accepted}")

    for summary in ("Touching ranges have no common point", "The upper interval endpoint is exclusive"):
        autoloop(
            "record-lesson", "--run-id", _RUN, "--kind", "review_finding", "--summary", summary,
            "--evidence", f"{_LAW} rejected commit {faulty_head}", "--applies-to", _SOURCE,
            "--theme", "exclusive-interval-boundary", "--invariant", "Touching half-open intervals are separate.",
        )
    plan_path = directory / "lesson-plan.json"
    autoloop("consolidate-lessons", "--plan", str(plan_path))
    autoloop("consolidate-lessons", "--apply", str(plan_path))
    matching = json.loads(autoloop("lessons", "--paths", _SOURCE).stdout)["lessons"]
    if len(matching) != 1:
        raise RuntimeError(f"expected exactly one consolidated lesson: {matching}")
    lesson = matching[0]["id"]
    guard = json.loads(autoloop(
        "guard-attach", "--lesson", lesson, "--type", "property_law", "--ref", _CANARY, "--run",
    ).stdout)
    if guard["status"] != "guarded" or guard["guard"]["status"] != "proven":
        raise RuntimeError(f"the reusable lesson did not get a proven guard: {guard}")
    checked = json.loads(autoloop("guard-verify", "--lesson", lesson, "--run").stdout)
    if checked["regressions"] or not checked["results"] or checked["results"][0]["status"] != "proven":
        raise RuntimeError(f"the archived witness did not replay: {checked}")
    follow_up = json.loads(autoloop(
        "init", "--run-id", "next-interval-check", "--goal", "Change the interval CLI",
        "--paths", _SOURCE,
    ).stdout)
    if not any(item["id"] == lesson and item["status"] == "guarded" for item in follow_up["lessons"]):
        raise RuntimeError("the portable lesson was absent from the next run brief")

    return {
        "judge_manifest": digest,
        "healthy_law": "pass",
        "mutant_smoke_tests": "pass",
        "mutant_law": "fail",
        "mutant_autoloop": "rejected",
        "repaired_autoloop": "accepted",
        "replayed_lesson_guard": "proven",
        "next_run_retrieved_lesson": lesson,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, help="Keep the example repo and verdicts in a new directory.")
    args = parser.parse_args()
    if args.output:
        directory = args.output.resolve()
        directory.mkdir(parents=True)
        print(json.dumps(run_demo(directory), indent=2, sort_keys=True))
        return
    with TemporaryDirectory(prefix="portable-assurance-") as folder:
        print(json.dumps(run_demo(Path(folder)), indent=2, sort_keys=True))


if __name__ == "__main__":
    main()
