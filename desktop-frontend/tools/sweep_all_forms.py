#!/usr/bin/env python3
"""Form sweep: for every doctype with documents, open the first document's form
in the generic renderer and record whether it renders. List coverage is already
proven 433/433; this is the form-side evidence for the all-screens directive."""
import concurrent.futures, json, os, socket, subprocess, sys, time
from pathlib import Path
sys.path.insert(0, '/home/ubuntu/repos/Embryo/desktop-frontend/tools')
import sweep_all_screens as sw
import requests

OUT = sw.ROOT / "evidence/all-forms-sweep.json"

def free_port():
    with socket.socket() as s:
        s.bind(("", 0))
        return s.getsockname()[1]

def ready(port):
    try:
        with socket.create_connection(("127.0.0.1", port), timeout=0.3):
            return True
    except OSError:
        return False

def sweep_form(doctype, docname, exe, base, username, password, timeout=30):
    port = free_port()
    env = os.environ.copy()
    env.update({
        "SLINT_BACKEND": "headless-skia",
        "SLINT_MCP_PORT": str(port),
        "SLINT_EMIT_DEBUG_INFO": "1",
        "KHITMEE_INITIAL_SCREEN": "frappe-form",
        "KHITMEE_FRAPPE_DOCTYPE": doctype,
        "KHITMEE_FRAPPE_DOC": docname,
        "KHITMEE_ERP_URL": base,
        "KHITMEE_ERP_USERNAME": username,
        "KHITMEE_ERP_PASSWORD": password,
        "KHITMEE_ERP_WAREHOUSE": "Dist Hub 1 - KMD",
    })
    result = {"doctype": doctype, "document": docname, "launched": False, "elements": 0, "error": None}
    proc = subprocess.Popen([str(exe)], cwd=sw.ROOT, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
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
            ["node", str(sw.ROOT / "tools/capture_native_mcp.mjs"), "--port", str(port),
             "--screen", "frappe-form", "--state", "sweep", "--out", f"/tmp/fsweep-{port}",
             "--actions", json.dumps([{"type": "wait", "ms": 5000}])],
            cwd=sw.REPO, capture_output=True, text=True, timeout=timeout,
        )
        tree_file = Path(f"/tmp/fsweep-{port}/element-tree.json")
        if capture.returncode == 0 and tree_file.exists():
            tree = json.loads(tree_file.read_text())
            elements = tree.get("elements", [])
            result["elements"] = len(elements)
            if len(elements) < 10:
                result["error"] = "suspiciously few elements"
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

def main():
    args = sys.argv[1:]
    limit = int(args[args.index("--limit") + 1]) if "--limit" in args else 0
    workers = int(args[args.index("--workers") + 1]) if "--workers" in args else 3
    env = sw.load_env()
    password = env.get("ADMIN_PASSWORD", "")
    base = "http://127.0.0.1:18087"
    session = requests.Session()
    session.post(base + "/api/method/login", json={"usr": "Administrator", "pwd": password}, timeout=15).raise_for_status()
    response = session.get(base + "/api/resource/DocType", params={"fields": json.dumps(["name", "istable", "issingle"]), "limit_page_length": 0, "order_by": "name"}, timeout=30)
    doctypes = [row["name"] for row in response.json()["data"] if not row.get("istable") and not row.get("issingle")]
    targets = {}
    for doctype in doctypes:
        try:
            r = session.get(base + "/api/resource/" + doctype.replace(" ", "%20"), params={"limit_page_length": 1, "fields": json.dumps(["name"])}, timeout=15)
            rows = r.json().get("data", [])
            if rows:
                targets[doctype] = rows[0]["name"]
        except Exception:
            pass
    items = sorted(targets.items())
    if limit:
        import random
        random.Random(7).shuffle(items)
        items = items[:limit]
    exe = sw.ROOT / "target/debug/khitmee-desktop"
    print(f"form-sweeping {len(items)} doctypes with documents, {workers} workers", flush=True)
    started = time.time()
    results = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=workers) as pool:
        futures = {pool.submit(sweep_form, dt, dn, exe, base, "Administrator", password): dt for dt, dn in items}
        done = 0
        for future in concurrent.futures.as_completed(futures):
            results.append(future.result())
            done += 1
            if done % 25 == 0:
                print(f"  {done}/{len(items)} after {time.time()-started:.0f}s", flush=True)
    rendered = [r for r in results if r.get("launched") and not r.get("error")]
    failed = [r for r in results if r.get("error")]
    report = {
        "generatedAt": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "totalWithDocuments": len(items),
        "renderedCount": len(rendered),
        "failedCount": len(failed),
        "results": sorted(results, key=lambda r: r["doctype"]),
    }
    OUT.write_text(json.dumps(report, indent=1))
    print(f"forms rendered {len(rendered)}/{len(items)}, failed {len(failed)} -> {OUT}", flush=True)

if __name__ == "__main__":
    main()
