"""Find a trusted corpus or a build artifact for the exact replay inputs."""

import argparse
import json
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import subprocess
import sys
import tarfile
from tempfile import TemporaryDirectory
import time
from urllib.parse import urlencode

from ratchet import FORMAT
from tape import Store, canonical_json, digest

COMMITTED_CORPUS = Path("desktop-frontend/oracle/tapes/corpus")
COMMITTED_CORPUS_PATH = COMMITTED_CORPUS.as_posix()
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


def export_committed_corpus(revision, out, repo_root=None):
    if not revision:
        return copy_committed_corpus(out)
    prefix = COMMITTED_CORPUS_PATH + "/"
    with TemporaryDirectory() as scratch:
        archive = Path(scratch) / "corpus.tar"
        result = subprocess.run(
            ["git", "archive", "--format=tar", f"--output={archive}", revision, "--", COMMITTED_CORPUS_PATH],
            cwd=repo_root, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        )
        if result.returncode != 0 or not archive.is_file():
            return False
        stage = Path(scratch) / "stage"
        found = False
        try:
            with tarfile.open(archive) as bundle:
                for member in bundle:
                    if not member.name.startswith(prefix):
                        continue
                    relative = PurePosixPath(member.name[len(prefix):])
                    if not relative.parts or any(part in ("", ".", "..") for part in relative.parts):
                        continue
                    if member.isreg():
                        target = stage.joinpath(*relative.parts)
                        target.parent.mkdir(parents=True, exist_ok=True)
                        source = bundle.extractfile(member)
                        if source is None:
                            return False
                        with source, target.open("wb") as stream:
                            shutil.copyfileobj(source, stream)
                        found = True
        except (OSError, tarfile.TarError, ValueError):
            return False
        if not found or not (stage / "manifest.json").is_file():
            return False
        shutil.copytree(stage, out, dirs_exist_ok=True)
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
    marker = out / "manifest.sha256"
    if marker.is_file() and marker.read_text(encoding="ascii").strip() != digest(canonical_json(Store(out).manifest())):
        print("Oracle tape manifest differs from its committed SHA-256.", file=sys.stderr)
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


def freshness(repo, out, branch):
    runs = workflow_runs(repo, "desktop-oracle-tape-freshness.yml", branch=branch, status="success", per_page=30)
    for run in runs:
        if (run["event"] in ("schedule", "workflow_dispatch") and run["head_branch"] == branch
                and run["conclusion"] == "success" and run["head_repository"]["full_name"] == repo):
            if download(repo, run["id"], "synthetic-oracle-tapes", out):
                return True
    return copy_committed_corpus(out)


def baseline(repo, out, branch, head, corpus=None):
    oracle = variable_oracle(repo) if corpus is None else manifest_oracle(corpus)
    if corpus is not None and oracle is None:
        return False
    corpus_digest = digest(canonical_json(Store(corpus).manifest())) if corpus is not None else None
    runs = workflow_runs(repo, "desktop-oracle-tapes.yml", branch=branch, head_sha=head,
                         event="push", status="completed", per_page=12)
    for run in runs:
        if (run["head_sha"] != head or run["head_branch"] != branch or run["event"] != "push"
                or run["head_repository"]["full_name"] != repo):
            continue
        if download(repo, run["id"], "oracle-tape-baseline", out):
            result = json.loads((out / "baseline.json").read_bytes())
            if (result["format"] == FORMAT and result["revision"] == head
                    and (oracle is None or result["oracle"] == oracle)
                    and (corpus_digest is None or result.get("corpus_digest") == corpus_digest)):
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
            if pull_request and run["pull_requests"] and not any(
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
    parser.add_argument("kind", choices=("corpus", "freshness", "desktop", "baseline"))
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--branch")
    parser.add_argument("--default-branch")
    parser.add_argument("--base-revision")
    parser.add_argument("--corpus", type=Path)
    parser.add_argument("--head")
    parser.add_argument("--base")
    parser.add_argument("--pr")
    parser.add_argument("--wait", type=int, default=0)
    args = parser.parse_args()
    if args.kind == "corpus" and not args.base_revision:
        parser.error("Committed replay requires --base-revision")
    repo = os.environ["GITHUB_REPOSITORY"]
    branch = args.branch or args.default_branch
    try:
        if args.kind == "corpus":
            found = export_committed_corpus(args.base_revision, args.out)
        elif args.kind == "freshness":
            found = freshness(repo, args.out, branch)
        elif args.kind == "baseline":
            found = baseline(repo, args.out, branch, args.head, args.corpus)
        else:
            found = desktop(repo, args.out, args.head, args.base, args.pr, args.wait)
        if found and args.kind == "corpus" and not corpus_digest_current(repo, args.out):
            return 4
    except subprocess.CalledProcessError as error:
        return error.returncode or 2
    return 0 if found else 3


if __name__ == "__main__":
    raise SystemExit(main())
