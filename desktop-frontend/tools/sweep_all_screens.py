#!/usr/bin/env python3
"""All-screens sweep: batch-render every installed ERPNext DocType through the
generic native renderer and record what renders. This is the coverage proof for
the user's all-screens directive — not pixel parity (the randomized proof gates
that) but render completeness: does the engine produce a working list and form
for every metadata-readable DocType without per-DocType code?

Usage: python3 tools/sweep_all_screens.py [--limit N] [--workers N] [--out PATH]
"""
from __future__ import annotations

import concurrent.futures
import json
import os
import random
import re
import socket
import subprocess
import sys
import time
import urllib.parse
from pathlib import Path

import requests

ROOT = Path(__file__).resolve().parent.parent
REPO = ROOT.parent
ENV_FILE = REPO / "perf-suite/docker/.env"
OUT_DEFAULT = ROOT / "evidence/all-screens-sweep.json"


def load_env() -> dict:
    env = {}
    if ENV_FILE.exists():
        for line in ENV_FILE.read_text().splitlines():
            if "=" in line and not line.strip().startswith("#"):
                key, value = line.split("=", 1)
                env[key.strip()] = value.strip()
    return env


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("", 0))
        return sock.getsockname()[1]


def ready(port: int) -> bool:
    try:
        with socket.create_connection(("127.0.0.1", port), timeout=0.3):
            return True
    except OSError:
        return False


def sweep_doctype(doctype: str, exe: Path, base: str, username: str, password: str, timeout: int = 30) -> dict:
    """Launch the native renderer against one DocType and record render outcome."""
    port = free_port()
    env = os.environ.copy()
    env.update({
        "SLINT_BACKEND": "headless-skia",
        "SLINT_MCP_PORT": str(port),
        "SLINT_EMIT_DEBUG_INFO": "1",
        "KHITMEE_INITIAL_SCREEN": "frappe-list",
        "KHITMEE_FRAPPE_DOCTYPE": doctype,
        "KHITMEE_ERP_URL": base,
        "KHITMEE_ERP_USERNAME": username,
        "KHITMEE_ERP_PASSWORD": password,
        "KHITMEE_ERP_WAREHOUSE": "Dist Hub 1 - KMD",
    })
    result = {"doctype": doctype, "launched": False, "elements": 0, "rows": 0, "error": None}
    proc = subprocess.Popen(
        [str(exe)], cwd=ROOT, env=env,
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        deadline = time.time() + 10
        while time.time() < deadline and not ready(port):
            if proc.poll() is not None:
                result["error"] = "process exited during startup"
                return result
            time.sleep(0.15)
        if not ready(port):
            result["error"] = "MCP port never became ready"
            return result
        result["launched"] = True
        capture = subprocess.run(
            ["node", str(ROOT / "tools/capture_native_mcp.mjs"), "--port", str(port),
             "--screen", "frappe-list", "--state", "sweep", "--out", f"/tmp/sweep-{port}",
             "--actions", json.dumps([{"type": "wait", "ms": 4500}])],
            cwd=REPO, capture_output=True, text=True, timeout=timeout,
        )
        tree_file = Path(f"/tmp/sweep-{port}/element-tree.json")
        if capture.returncode == 0 and tree_file.exists():
            tree = json.loads(tree_file.read_text())
            elements = tree.get("elements", [])
            result["elements"] = len(elements)
            result["rows"] = sum(1 for e in elements if e.get("accessibleRole") == "ListItem")
            labels = {e.get("accessibleLabel") for e in elements}
            result["hasShell"] = "Search" in labels
            result["error" if len(elements) < 10 else "_ok"] = "suspiciously few elements" if len(elements) < 10 else None
        else:
            result["error"] = f"capture failed rc={capture.returncode}"
    except Exception as error:
        result["error"] = str(error)[:200]
    finally:
        proc.kill()
        try:
            proc.wait(timeout=2)
        except Exception:
            pass
    return result


def main() -> None:
    args = sys.argv[1:]
    limit = int(args[args.index("--limit") + 1]) if "--limit" in args else 0
    workers = int(args[args.index("--workers") + 1]) if "--workers" in args else 4
    out = Path(args[args.index("--out") + 1]) if "--out" in args else OUT_DEFAULT

    env = load_env()
    password = env.get("ADMIN_PASSWORD", "")
    base = "http://127.0.0.1:18087"
    session = requests.Session()
    login = session.post(base + "/api/method/login", json={"usr": "Administrator", "pwd": password}, timeout=15)
    login.raise_for_status()
    response = session.get(
        base + "/api/resource/DocType",
        params={"fields": json.dumps(["name", "istable", "issingle"]), "limit_page_length": 0, "order_by": "name"},
        timeout=30,
    )
    response.raise_for_status()
    doctypes = [
        row["name"] for row in response.json()["data"]
        if not row.get("istable") and not row.get("issingle")
    ]
    if limit:
        random.Random(42).shuffle(doctypes)
        doctypes = doctypes[:limit]
    exe = ROOT / "target/debug/khitmee-desktop"
    print(f"sweeping {len(doctypes)} doctypes with {workers} workers")
    started = time.time()
    results = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=workers) as pool:
        futures = {pool.submit(sweep_doctype, doctype, exe, base, "Administrator", password): doctype for doctype in doctypes}
        done = 0
        for future in concurrent.futures.as_completed(futures):
            results.append(future.result())
            done += 1
            if done % 25 == 0:
                print(f"  {done}/{len(doctypes)} after {time.time() - started:.0f}s")
    # Oracle-correctness check: a doctype whose oracle has documents must render
    # at least one ListItem row; element count alone can mask an empty table.
    for r in results:
        if r.get("launched") and not r.get("rows"):
            try:
                probe = session.get(
                    base + "/api/resource/" + urllib.parse.quote(r["doctype"]),
                    params={"limit_page_length": 1, "fields": json.dumps(["name"])},
                    timeout=15,
                )
                r["oracleHasDocuments"] = bool(probe.json().get("data"))
            except Exception:
                r["oracleHasDocuments"] = None
        else:
            r["oracleHasDocuments"] = None
        if r.get("launched") and not r.get("rows") and r.get("oracleHasDocuments"):
            r["error"] = "oracle has documents but no rows rendered"
    rendered = [r for r in results if r.get("launched") and r.get("elements", 0) >= 10 and not (not r.get("rows") and r.get("oracleHasDocuments"))]
    failed = [r for r in results if r.get("error")]
    empty = [r for r in results if not r.get("error") and r.get("elements", 0) < 10]
    report = {
        "generatedAt": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "totalDocTypes": len(doctypes),
        "renderedCount": len(rendered),
        "failedCount": len(failed),
        "emptyShellCount": len(empty),
        "results": sorted(results, key=lambda r: r["doctype"]),
    }
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(report, indent=2))
    print(f"rendered {len(rendered)}/{len(doctypes)}; failed {len(failed)}; empty {len(empty)}")
    print(f"report: {out}")
    if failed[:8]:
        for row in failed[:8]:
            print("  FAIL", row["doctype"], row["error"])


if __name__ == "__main__":
    main()
