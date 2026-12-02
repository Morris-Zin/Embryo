"""Find a trusted corpus or a build artifact for the exact replay inputs."""

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import time
from urllib.parse import urlencode

from ratchet import FORMAT
from tape import Store

COMMITTED_CORPUS = Path("desktop-frontend/oracle/tapes/corpus")
ORACLE_VARIABLES = {
    "erpnext": "KHITMEE_ORACLE_ERPNEXT_VERSION",
    "frappe": "KHITMEE_ORACLE_FRAPPE_VERSION",
    "site": "KHITMEE_ORACLE_SITE_SHA256",
}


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


def copy_committed_corpus(out):
    if not (COMMITTED_CORPUS / "manifest.json").is_file():
        return False
    shutil.copytree(COMMITTED_CORPUS, out, dirs_exist_ok=True)
    return True


def oracle_variable(repo, name):
    if os.environ.get(name):
        return os.environ[name]
    if os.environ.get("GITHUB_ACTIONS") == "true":
        return None
    result = subprocess.run(
        ["gh", "api", f"repos/{repo}/actions/variables/{name}", "--jq", ".value"],
        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True,
    )
    return result.stdout.strip() if result.returncode == 0 else None


def manifest_oracle(out):
    try:
        oracle = Store(out).manifest()["oracle"]
    except (KeyError, OSError, ValueError) as error:
        print(f"Oracle tape corpus manifest is unreadable or corrupt; re-record tapes ({error}).", file=sys.stderr)
        return None
    missing = [key for key in ORACLE_VARIABLES if not isinstance(oracle.get(key), str) or not oracle[key]]
    if missing:
        print("Oracle tape corpus manifest is missing digest metadata: " + ", ".join(missing), file=sys.stderr)
        print("Re-record tapes so the manifest carries the trusted oracle versions and site digest.", file=sys.stderr)
        return None
    if not re.fullmatch(r"[0-9a-f]{64}", oracle["site"]):
        print("Oracle tape corpus manifest has an invalid site digest; re-record tapes.", file=sys.stderr)
        return None
    return dict(oracle)


def expected_oracle(repo, oracle):
    expected = dict(oracle)
    for key, name in ORACLE_VARIABLES.items():
        override = oracle_variable(repo, name)
        if override:
            expected[key] = override
    return expected


def variable_oracle(repo):
    values = {key: oracle_variable(repo, name) for key, name in ORACLE_VARIABLES.items()}
    return values if all(values.values()) else None


def corpus_digest_current(repo, out):
    oracle = manifest_oracle(out)
    if oracle is None:
        return False
    if oracle != expected_oracle(repo, oracle):
        print(
            "Oracle tape digest is stale: corpus has "
            f"erpnext={oracle.get('erpnext')} frappe={oracle.get('frappe')} site={oracle.get('site')}; "
            "re-record tapes.",
            file=sys.stderr,
        )
        return False
    return True


def corpus(repo, out, branch):
    if copy_committed_corpus(out):
        return True
    runs = workflow_runs(repo, "desktop-oracle-tapes.yml", branch=branch, status="completed", per_page=30)
    for run in runs:
        if run["event"] in ("schedule", "workflow_dispatch") and run["head_repository"]["full_name"] == repo:
            if download(repo, run["id"], "synthetic-oracle-tapes", out):
                return True
    return False


def baseline(repo, out, branch, head):
    oracle = variable_oracle(repo)
    runs = workflow_runs(repo, "desktop-oracle-tapes.yml", branch=branch, head_sha=head,
                         event="push", status="completed", per_page=12)
    for run in runs:
        if (run["head_sha"] != head or run["head_branch"] != branch or run["event"] != "push"
                or run["head_repository"]["full_name"] != repo):
            continue
        if download(repo, run["id"], "oracle-tape-baseline", out):
            result = json.loads((out / "baseline.json").read_bytes())
            if (result["format"] == FORMAT and result["revision"] == head
                    and (oracle is None or result["oracle"] == oracle)):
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
    parser.add_argument("kind", choices=("corpus", "desktop", "baseline"))
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--default-branch")
    parser.add_argument("--head")
    parser.add_argument("--base")
    parser.add_argument("--pr")
    parser.add_argument("--wait", type=int, default=0)
    args = parser.parse_args()
    repo = os.environ["GITHUB_REPOSITORY"]
    try:
        if args.kind == "corpus":
            found = corpus(repo, args.out, args.default_branch)
        elif args.kind == "baseline":
            found = baseline(repo, args.out, args.default_branch, args.head)
        else:
            found = desktop(repo, args.out, args.head, args.base, args.pr, args.wait)
        if found and args.kind == "corpus" and not corpus_digest_current(repo, args.out):
            return 4
    except subprocess.CalledProcessError as error:
        return error.returncode or 2
    return 0 if found else 3


if __name__ == "__main__":
    raise SystemExit(main())
