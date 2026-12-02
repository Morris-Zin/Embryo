"""Find a trusted corpus or a build artifact for the exact replay inputs."""

import argparse
import json
import os
from pathlib import Path
import subprocess
import time
from urllib.parse import urlencode


def gh(*args):
    return subprocess.run(["gh", *args], check=True, stdout=subprocess.PIPE, text=True).stdout


def workflow_runs(repo, name, **filters):
    endpoint = f"repos/{repo}/actions/workflows/{name}/runs?{urlencode(filters)}"
    return json.loads(gh("api", endpoint))["workflow_runs"]


def download(repo, run, name, out):
    artifacts = json.loads(gh("api", f"repos/{repo}/actions/runs/{run}/artifacts?name={name}"))["artifacts"]
    if any(item["name"] == name and not item["expired"] for item in artifacts):
        gh("run", "download", str(run), "--repo", repo, "--name", name, "--dir", str(out))
        return True
    return False


def corpus(repo, out, branch):
    runs = workflow_runs(repo, "desktop-oracle-tapes.yml", branch=branch, status="completed", per_page=30)
    for run in runs:
        if run["event"] in ("schedule", "workflow_dispatch") and run["head_repository"]["full_name"] == repo:
            if download(repo, run["id"], "synthetic-oracle-tapes", out):
                return True
    return False


def desktop(repo, out, head, base, pull_request, wait):
    if not Path(".github/workflows/desktop-build.yml").is_file():
        return False
    event, profile = ("pull_request", "verify") if pull_request else ("push", "release")
    deadline = time.monotonic() + wait
    while True:
        runs = workflow_runs(repo, "desktop-build.yml", head_sha=head, event=event, per_page=12)
        for run in runs:
            if pull_request and not any(
                str(pr["number"]) == pull_request and pr["base"]["sha"] == base
                for pr in run["pull_requests"]
            ):
                continue
            if run["conclusion"] == "success" and download(
                repo, run["id"], f"khitmee-desktop-{profile}-win64", out,
            ):
                return (out / "khitmee-desktop.exe").is_file()
            if run["status"] == "completed":
                return False
        if time.monotonic() >= deadline:
            return False
        time.sleep(12)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("kind", choices=("corpus", "desktop"))
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--default-branch")
    parser.add_argument("--head")
    parser.add_argument("--base")
    parser.add_argument("--pr")
    parser.add_argument("--wait", type=int, default=0)
    args = parser.parse_args()
    repo = os.environ["GITHUB_REPOSITORY"]
    try:
        found = (corpus(repo, args.out, args.default_branch) if args.kind == "corpus"
                 else desktop(repo, args.out, args.head, args.base, args.pr, args.wait))
    except subprocess.CalledProcessError as error:
        return error.returncode or 2
    return 0 if found else 3


if __name__ == "__main__":
    raise SystemExit(main())
