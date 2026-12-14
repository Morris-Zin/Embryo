#!/usr/bin/env python3
"""Fast 3-tier dev & verification loop for perf/backend-3x-radical.

Tier 0 (<10s, offline):
  ruff + fast_check guardrails + fast_verify offline + verify erpnext edit tier
  (+ optional cargo test when backend-rust/Cargo.toml exists).

Tier 1 (<60s, live against isolated khitmee-perf):
  optional fast sync (Python rsync+HUP or Linux Rust incremental build+swap)
  + single-sidecar perf_parity (voucher+search, optional cached non-1y GP)
  + sidecar perf_bench_inner (with --compare against baseline)
  + optional 30s HTTP micro-bench + fleet cgroup/PSS/RSS memory summary.

Tier 2 remains the full unmodified acceptance gate (fast-check, fresh
perf_parity --require-db, tools/verify --tier pr, and seasonal qualification).
"""

from __future__ import annotations

import argparse
import concurrent.futures
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import time
from typing import Any

WSL_DOCKER_DISTRO = "KhitmeeERPNext"
PROJECT = "khitmee-perf"
FORBIDDEN_PROJECT = "khitmee-erpnext"
DEV_ORACLE_CACHE_DIR = "/tmp/khitmee-dev-oracle-cache"


def repo_root() -> Path:
    return Path(__file__).resolve().parents[1]


def windows_path_to_wsl(path: Path | str) -> str:
    text = str(path).replace("\\", "/")
    match = re.fullmatch(r"([A-Za-z]):(?:/(.*))?", text)
    if match is None:
        return text
    suffix = match.group(2) or ""
    return f"/mnt/{match.group(1).lower()}" + (f"/{suffix}" if suffix else "")


def in_wsl_prefix(root: Path) -> list[str]:
    if os.name != "nt":
        return []
    return ["wsl.exe", "-d", WSL_DOCKER_DISTRO, "--cd", windows_path_to_wsl(root), "--exec"]


def run_step(label: str, cmd: list[str], cwd: Path, *, env: dict[str, str] | None = None, timeout: int = 180) -> dict[str, Any]:
    t0 = time.monotonic()
    merged_env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1", **(env or {})}
    try:
        proc = subprocess.run(
            cmd,
            cwd=str(cwd),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            errors="replace",
            timeout=timeout,
            env=merged_env,
        )
        rc = proc.returncode
        out = proc.stdout or ""
    except subprocess.TimeoutExpired as exc:
        rc = 124
        out = f"timed out after {timeout}s: {exc}"
    elapsed = round(time.monotonic() - t0, 2)
    tail = "\n".join(out.strip().splitlines()[-12:]) if out.strip() else ""
    return {
        "label": label,
        "ok": rc == 0,
        "returncode": rc,
        "elapsed_s": elapsed,
        "tail": tail,
    }


def _ruff_cmd() -> list[str]:
    cli = shutil.which("ruff")
    return [cli] if cli else [sys.executable, "-m", "ruff"]


def run_tier0(args: argparse.Namespace) -> int:
    root = repo_root()
    t0 = time.monotonic()
    jobs: list[tuple[str, list[str], Path, dict[str, str] | None]] = [
        ("ruff", [*_ruff_cmd(), "check", "--config", "apps/khitmee_ops/pyproject.toml", "tools", "apps/khitmee_ops"], root, None),
        (
            "guardrails",
            [
                sys.executable,
                "-B",
                "-c",
                "from pathlib import Path; import sys; sys.path.insert(0, 'tools'); import fast_check; fast_check.run_guardrails(Path('.').resolve())",
            ],
            root,
            None,
        ),
        ("fast_verify_offline", [sys.executable, "-B", "tools/fast_verify.py", "--mode", "offline"], root, None),
        (
            "verify_erpnext_edit",
            [sys.executable, "-B", "tools/verify", "run", "--pack", "verify.packs.erpnext", "--tier", "edit"],
            root,
            {"PYTHONPATH": str(root / "tools")},
        ),
    ]
    rust_manifest = root / "backend-rust/Cargo.toml"
    if not args.no_rust and rust_manifest.is_file():
        if args.rust_linux:
            jobs.append((
                "cargo_test_linux",
                [*in_wsl_prefix(root), "bash", "tools/dev_fast_sync.sh", "rust-test"],
                root,
                None,
            ))
        elif shutil.which("cargo"):
            jobs.append((
                "cargo_test_host",
                ["cargo", "test", "--workspace"],
                root / "backend-rust",
                None,
            ))

    results: list[dict[str, Any]] = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=len(jobs)) as pool:
        future_map = {
            pool.submit(run_step, label, cmd, cwd, env=env, timeout=args.timeout): label
            for label, cmd, cwd, env in jobs
        }
        for future in concurrent.futures.as_completed(future_map):
            results.append(future.result())

    order = {label: idx for idx, (label, *_rest) in enumerate(jobs)}
    results.sort(key=lambda r: order.get(r["label"], 999))
    total_s = round(time.monotonic() - t0, 2)
    all_ok = all(r["ok"] for r in results)

    for r in results:
        status = "PASS" if r["ok"] else f"FAIL(rc={r['returncode']})"
        print(f"[tier0] {status:<14} {r['label']:<22} {r['elapsed_s']:>5.2f}s")
        if not r["ok"] and r["tail"]:
            print(r["tail"])
    print(f"[tier0] {'PASS' if all_ok else 'FAIL'} total={total_s:.2f}s")
    if args.json_out:
        Path(args.json_out).parent.mkdir(parents=True, exist_ok=True)
        Path(args.json_out).write_text(
            json.dumps({"tier": "tier0", "ok": all_ok, "total_s": total_s, "steps": results}, indent=2) + "\n",
            encoding="utf-8",
        )
    return 0 if all_ok else 1


def capture_fleet_memory(root: Path, duration_s: int, out_json: Path, *, interval_s: int = 1) -> dict[str, Any]:
    """Sample all khitmee-perf containers via stats-collector.sh + memory_summary.py."""
    prefix = in_wsl_prefix(root)
    linux_root = windows_path_to_wsl(root) if os.name == "nt" else str(root)
    stamp = int(time.time())
    csv_linux = f"/tmp/khitmee-tier1-mem-{stamp}.csv"
    summary_linux = f"/tmp/khitmee-tier1-mem-{stamp}.json"
    collector_lf = f"/tmp/khitmee-stats-collector-{stamp}.sh"
    bash_script = f"""
set -euo pipefail
cd {linux_root!r}
rm -f {csv_linux!r} {summary_linux!r} {collector_lf!r}
tr -d '\\r' < perf-suite/scripts/stats-collector.sh > {collector_lf!r}
chmod +x {collector_lf!r}
bash {collector_lf!r} --output {csv_linux!r} --interval {int(interval_s)} >/dev/null 2>&1 &
pid=$!
sleep {max(2, int(duration_s))}
kill -INT "$pid" 2>/dev/null || true
wait "$pid" 2>/dev/null || true
python3 -B tools/memory_summary.py {csv_linux!r} --json-out {summary_linux!r}
cat {summary_linux!r}
rm -f {csv_linux!r} {summary_linux!r} {collector_lf!r}
"""
    cmd = [*prefix, "bash", "-s"]
    proc = subprocess.run(
        cmd,
        cwd=str(root),
        input=bash_script.replace("\r\n", "\n").encode("utf-8"),
        capture_output=True,
        timeout=max(60, duration_s + 30),
    )
    stdout = (proc.stdout or b"").decode("utf-8", errors="replace")
    stderr = (proc.stderr or b"").decode("utf-8", errors="replace")
    if proc.returncode != 0:
        raise RuntimeError(f"fleet memory capture failed (rc={proc.returncode}): {stderr[-400:]}")
    summary = json.loads(stdout)
    out_json.parent.mkdir(parents=True, exist_ok=True)
    out_json.write_text(json.dumps(summary, indent=2, sort_keys=True) + "\n", encoding="utf-8", newline="\n")
    return summary


def run_micro_30s(
    root: Path,
    *,
    duration: str,
    read_only: bool,
    out_summary: Path,
    out_memory: Path,
    target_url: str,
) -> dict[str, Any]:
    """Run perf-suite/k6/scenarios/micro_30s.js alongside stats-collector.sh."""
    if ":18085" in target_url or "khitmee.localhost" in target_url.lower():
        raise RuntimeError(f"refusing live-stack URL {target_url}")
    prefix = in_wsl_prefix(root)
    linux_root = windows_path_to_wsl(root) if os.name == "nt" else str(root)
    run_id = f"micro30-{int(time.time())}"
    ro_flag = "1" if read_only else "0"
    bash_script = f"""
set -euo pipefail
cd {linux_root!r}
ADMIN_PASSWORD="$(python3 -B tools/perf_env.py perf-suite/docker/.env ADMIN_PASSWORD)"
export PERF_PASSWORD="${{PERF_PASSWORD:-$ADMIN_PASSWORD}}"
export RUN_ID={run_id!r}
export DURATION={duration!r}
export MICRO_READ_ONLY={ro_flag!r}
export STATS_INTERVAL_SECONDS=1
export TARGET_URL={target_url!r}
tmp_collector="/tmp/khitmee-stats-collector-{run_id}.sh"
tmp_k6="perf-suite/k6/.run_k6.lf-{run_id}.sh"
trap 'rm -f "$tmp_collector" "$tmp_k6"' EXIT
tr -d '\\r' < perf-suite/scripts/stats-collector.sh > "$tmp_collector"
chmod +x "$tmp_collector"
export STATS_COLLECTOR="$tmp_collector"
tr -d '\\r' < perf-suite/k6/run_k6.sh > "$tmp_k6"
chmod +x "$tmp_k6"
bash "$tmp_k6" micro_30s
"""
    t0 = time.monotonic()
    proc = subprocess.run(
        [*prefix, "bash", "-s"],
        cwd=str(root),
        input=bash_script.replace("\r\n", "\n").encode("utf-8"),
        capture_output=True,
        timeout=180,
    )
    elapsed = round(time.monotonic() - t0, 2)
    proc_out = (proc.stdout or b"").decode("utf-8", errors="replace")
    proc_err = (proc.stderr or b"").decode("utf-8", errors="replace")

    results_dir = root / "perf-suite/results"
    k6_json = results_dir / f"{run_id}-k6-summary.json"
    stats_csv = results_dir / f"{run_id}-container-stats.csv"

    k6_summary = json.loads(k6_json.read_text(encoding="utf-8")) if k6_json.is_file() else {}
    mem_summary: dict[str, Any] = {}
    if stats_csv.is_file():
        sys.path.insert(0, str(root / "tools"))
        import memory_summary

        mem_summary = memory_summary.summarize(stats_csv)
        out_memory.parent.mkdir(parents=True, exist_ok=True)
        out_memory.write_text(json.dumps(mem_summary, indent=2, sort_keys=True) + "\n", encoding="utf-8", newline="\n")

    if k6_summary:
        out_summary.parent.mkdir(parents=True, exist_ok=True)
        out_summary.write_text(json.dumps(k6_summary, indent=2, sort_keys=True) + "\n", encoding="utf-8", newline="\n")

    k6_metrics = k6_summary.get("metrics", {}) if isinstance(k6_summary, dict) else {}
    k6_errors = int((k6_metrics.get("errors") or {}).get("count", 0))
    k6_fail_rate = float((k6_metrics.get("http_req_failed") or {}).get("value", 1.0))
    k6_ok = bool(k6_summary) and ("k6_exit=0" in proc_out) and k6_errors == 0 and k6_fail_rate < 0.01

    return {
        "ok": proc.returncode == 0 or k6_ok,
        "k6_ok": k6_ok,
        "returncode": proc.returncode,
        "elapsed_s": elapsed,
        "run_id": run_id,
        "k6_summary_path": str(out_summary),
        "memory_summary_path": str(out_memory),
        "fleet_memory": mem_summary.get("fleet", {}),
        "tail": "\n".join((proc_out + "\n" + proc_err).strip().splitlines()[-10:]),
    }


def run_radical_check(args: argparse.Namespace) -> int:
    """Fast health, 6-service roster, edge metrics, fleet memory, and optional CSV export probe."""
    root = repo_root()
    prefix = in_wsl_prefix(root)
    edge_url = args.edge_url.rstrip("/")
    http_url = args.http_url.rstrip("/")
    if ":18085" in http_url or "khitmee.localhost" in http_url.lower():
        raise RuntimeError(f"refusing live-stack URL {http_url}")

    probe_script = f"""
set -euo pipefail
python3 - <<'PY'
import json, subprocess, urllib.request

ids = [x for x in subprocess.check_output(
    ["docker", "ps", "-q", "--filter", "label=com.docker.compose.project=khitmee-perf"], text=True
).splitlines() if x]
infos = json.loads(subprocess.check_output(["docker", "inspect", *ids], text=True)) if ids else []
services = sorted(
    ((i.get("Config") or {{}}).get("Labels") or {{}}).get("com.docker.compose.service", "")
    for i in infos
)
healthz = json.loads(urllib.request.urlopen({edge_url + '/healthz'!r}, timeout=5).read().decode("utf-8"))
metrics = json.loads(urllib.request.urlopen({edge_url + '/metrics'!r}, timeout=5).read().decode("utf-8"))
print(json.dumps({{"services": services, "healthz": healthz, "metrics": metrics}}, sort_keys=True))
PY
"""
    proc = subprocess.run(
        [*prefix, "bash", "-s"],
        cwd=str(root),
        input=probe_script.replace("\r\n", "\n").encode("utf-8"),
        capture_output=True,
        timeout=30,
    )
    if proc.returncode != 0:
        err = (proc.stderr or proc.stdout or b"").decode("utf-8", errors="replace")
        print(f"[radical-check] FAIL health probe: {err[-400:]}")
        return 1
    info = json.loads((proc.stdout or b"{}").decode("utf-8"))
    expected = ["backend", "db", "frontend", "khitmee-edge", "redis-cache", "redis-queue"]
    roster_ok = info.get("services") == expected
    db_ok = bool((info.get("healthz") or {}).get("db_ok"))
    errors_total = int((info.get("metrics") or {}).get("errors_total", 0))

    out_dir = Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    mem_summary: dict[str, Any] = {}
    if args.memory_seconds > 0:
        mem_summary = capture_fleet_memory(
            root,
            duration_s=args.memory_seconds,
            out_json=out_dir / "radical_memory_latest.json",
            interval_s=1,
        )

    export_probe: dict[str, Any] | None = None
    if args.export_probe:
        export_script = f"""
set -euo pipefail
cd {windows_path_to_wsl(root) if os.name == "nt" else str(root)!r}
ADMIN_PASSWORD="$(python3 -B tools/perf_env.py perf-suite/docker/.env ADMIN_PASSWORD)"
python3 - "$ADMIN_PASSWORD" {http_url!r} {args.export_from_date!r} {args.export_to_date!r} <<'PY'
import http.cookiejar, json, subprocess, sys, time, urllib.parse, urllib.request

pwd, base, from_date, to_date = sys.argv[1:5]
cj = http.cookiejar.CookieJar()
opener = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(cj))
headers = {{"Accept": "application/json", "X-Frappe-Site-Name": "bench-loadtest.localhost"}}

def call(method, path, data=None):
    body = urllib.parse.urlencode(data).encode("utf-8") if data is not None else None
    h = dict(headers)
    if body is not None:
        h["Content-Type"] = "application/x-www-form-urlencoded"
    req = urllib.request.Request(base + path, data=body, headers=h, method=method)
    with opener.open(req, timeout=600) as resp:
        return resp.status, dict(resp.headers), resp.read()

call("POST", "/api/method/login", {{"usr": "Administrator", "pwd": pwd}})
t0 = time.perf_counter()
filters = json.dumps({{"company": "Khit Me Distribution", "from_date": from_date, "to_date": to_date, "group_by": "Invoice"}})
_, hdrs, raw = call("POST", "/api/method/khitmee_ops.profit_summary.export_service.enqueue_profit_csv_export", {{"filters": filters}})
msg = json.loads(raw.decode("utf-8")).get("message") or {{}}
job_id = msg.get("job_id") or msg.get("export_id") or msg.get("name")
dl_qs = urllib.parse.urlencode({{"job_id": job_id}}) if job_id else ""
status = msg.get("status", "")
peak_edge_mib = 0.0
while status in ("queued", "running", "Queued", "Running", "") and (time.perf_counter() - t0) < 300:
    st_out = subprocess.check_output(["docker", "stats", "--no-stream", "--format", "{{{{.MemUsage}}}}", "khitmee-perf-khitmee-edge-1"], text=True).strip()
    token = st_out.split("/", 1)[0].strip()
    if token.endswith("MiB"):
        peak_edge_mib = max(peak_edge_mib, float(token[:-3]))
    if not dl_qs:
        break
    _, _, poll_raw = call("GET", "/api/method/khitmee_ops.profit_summary.export_service.download_profit_csv_export?" + dl_qs)
    try:
        poll_msg = json.loads(poll_raw.decode("utf-8")).get("message") or {{}}
        status = poll_msg.get("status", "")
        if status not in ("queued", "running", "Queued", "Running"):
            break
    except Exception:
        elapsed = round(time.perf_counter() - t0, 3)
        print(json.dumps({{"ok": True, "elapsed_s": elapsed, "bytes": len(poll_raw), "lines": poll_raw.count(b"\\n"), "peak_edge_mib": round(peak_edge_mib, 2), "handler": hdrs.get("X-Khitmee-Edge-Handler")}}))
        sys.exit(0)
    time.sleep(0.5)
elapsed = round(time.perf_counter() - t0, 3)
print(json.dumps({{"ok": status in ("completed", "Completed", "ready"), "status": status, "elapsed_s": elapsed, "job_id": job_id, "peak_edge_mib": round(peak_edge_mib, 2), "handler": hdrs.get("X-Khitmee-Edge-Handler")}}))
PY
"""
        ep = subprocess.run(
            [*prefix, "bash", "-s"],
            cwd=str(root),
            input=export_script.replace("\r\n", "\n").encode("utf-8"),
            capture_output=True,
            timeout=360,
        )
        if ep.returncode == 0 and ep.stdout.strip():
            export_probe = json.loads(ep.stdout.decode("utf-8").strip().splitlines()[-1])
        else:
            export_probe = {
                "ok": False,
                "returncode": ep.returncode,
                "tail": (ep.stderr or ep.stdout or b"").decode("utf-8", errors="replace")[-300:],
            }

    ok = roster_ok and db_ok and errors_total == 0 and (export_probe is None or bool(export_probe.get("ok")))
    report = {
        "ok": ok,
        "roster_ok": roster_ok,
        "services": info.get("services"),
        "healthz": info.get("healthz"),
        "metrics": info.get("metrics"),
        "fleet_memory": mem_summary.get("fleet", {}),
        "export_probe": export_probe,
    }
    report_path = out_dir / "radical_check_latest.json"
    report_path.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n", encoding="utf-8", newline="\n")
    print(json.dumps(report, indent=2, sort_keys=True))
    return 0 if ok else 1


def run_tier1(args: argparse.Namespace) -> int:
    root = repo_root()
    prefix = in_wsl_prefix(root)
    t0 = time.monotonic()
    steps: list[dict[str, Any]] = []

    if getattr(args, "profile", "default") == "radical-2gb":
        if not args.http_url:
            args.http_url = "http://127.0.0.1:18086"
        steps.append(
            run_step(
                "radical_edge_healthz",
                [*prefix, "bash", "-c", "curl -fsS --max-time 5 http://127.0.0.1:18088/healthz | grep -q '\"db_ok\":true'"],
                root,
                timeout=15,
            )
        )

    if args.sync in ("python", "both"):
        steps.append(run_step("sync_python", [*prefix, "bash", "tools/dev_fast_sync.sh", "python"], root))
    if args.sync in ("rust", "both"):
        steps.append(run_step("sync_rust", [*prefix, "bash", "tools/dev_fast_sync.sh", "rust", "--profile", args.rust_profile], root, timeout=300))

    # Single-sidecar live parity (voucher + search combined in one container boot)
    if not args.skip_parity:
        parity_cmd = [
            *prefix,
            "python3",
            "-B",
            "tools/perf_parity.py",
            "--require-db",
            "--runner",
            "sidecar",
            "--only",
            "voucher",
            "--only",
            "search",
        ]
        steps.append(run_step("parity_voucher_search", parity_cmd, root, timeout=90))

        if args.gp:
            # Tier-1 DEV ONLY cached non-1y GP (Tier-2 final sign-off always runs fresh!)
            cache_dir = args.oracle_cache_dir or DEV_ORACLE_CACHE_DIR
            prep_cmd = [
                *prefix,
                "bash",
                "-c",
                f"mkdir -p {cache_dir!r} {cache_dir!r}/entries && chown -R 1000:1000 {cache_dir!r} && chmod 750 {cache_dir!r} {cache_dir!r}/entries",
            ]
            run_step("prep_dev_oracle_cache", prep_cmd, root)
            gp_cmd = [
                *prefix,
                "python3",
                "-B",
                "tools/perf_parity.py",
                "--require-db",
                "--runner",
                "sidecar",
                "--only",
                "gp",
                "--gp-1y",
                "none",
                "--oracle-cache-dir",
                cache_dir,
            ]
            steps.append(run_step("parity_gp_dev_cached", gp_cmd, root, timeout=300))

    # Sidecar rollback-safe inner benchmark
    out_dir = Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    bench_out = out_dir / "bench_inner_latest.json"
    if not args.skip_bench:
        bench_cmd = [
            *prefix,
            "python3",
            "-B",
            "tools/perf_bench_inner.py",
            "--runner",
            "sidecar",
            "--output",
            windows_path_to_wsl(bench_out.resolve()) if os.name == "nt" else str(bench_out.resolve()),
        ]
        if args.http_url:
            bench_cmd = [
                *prefix,
                "python3",
                "-B",
                "tools/perf_bench_inner.py",
                "--http-url",
                args.http_url,
                "--output",
                windows_path_to_wsl(bench_out.resolve()) if os.name == "nt" else str(bench_out.resolve()),
            ]
        steps.append(run_step("perf_bench_inner", bench_cmd, root, timeout=120))

    # Optional 30s HTTP mixed micro-bench + fleet memory snapshot
    if args.micro:
        micro_res = run_micro_30s(
            root,
            duration=args.micro_duration,
            read_only=not args.micro_writes,
            out_summary=out_dir / "micro_30s_latest.json",
            out_memory=out_dir / "memory_loaded_latest.json",
            target_url=args.http_url or "http://127.0.0.1:18086",
        )
        steps.append({
            "label": "micro_30s_and_memory",
            "ok": micro_res["ok"],
            "returncode": micro_res["returncode"],
            "elapsed_s": micro_res["elapsed_s"],
            "tail": micro_res["tail"],
        })

    total_s = round(time.monotonic() - t0, 2)
    all_ok = all(s["ok"] for s in steps)
    for s in steps:
        status = "PASS" if s["ok"] else f"FAIL(rc={s['returncode']})"
        print(f"[tier1] {status:<14} {s['label']:<24} {s['elapsed_s']:>5.2f}s")
        if not s["ok"] and s["tail"]:
            print(s["tail"])

    if args.compare_baseline and bench_out.is_file() and Path(args.compare_baseline).is_file():
        sys.path.insert(0, str(root / "tools"))
        import perf_bench_inner

        base = json.loads(Path(args.compare_baseline).read_text(encoding="utf-8"))
        cand = json.loads(bench_out.read_text(encoding="utf-8"))
        print("\n" + perf_bench_inner.render_comparison_markdown(base, cand))

    print(f"[tier1] {'PASS' if all_ok else 'FAIL'} total={total_s:.2f}s")
    return 0 if all_ok else 1


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="Fast 3-tier dev & verification loop for khitmee-perf")
    sub = parser.add_subparsers(dest="cmd", required=True)

    t0 = sub.add_parser("tier0", help="Offline fast check (<10s)")
    t0.add_argument("--no-rust", action="store_true", help="skip cargo test")
    t0.add_argument("--rust-linux", action="store_true", help="run cargo test in Linux builder container instead of host cargo")
    t0.add_argument("--timeout", type=int, default=90)
    t0.add_argument("--json-out", default=None)

    t1 = sub.add_parser("tier1", help="Live targeted parity + micro-bench (<60s)")
    t1.add_argument("--profile", choices=("default", "radical-2gb"), default="default")
    t1.add_argument("--sync", choices=("none", "python", "rust", "both"), default="none")
    t1.add_argument("--rust-profile", default="dev-fast")
    t1.add_argument("--skip-parity", action="store_true")
    t1.add_argument("--gp", action="store_true", help="include dev-only cached non-1y GP parity")
    t1.add_argument("--oracle-cache-dir", default=None)
    t1.add_argument("--skip-bench", action="store_true")
    t1.add_argument("--http-url", default=None, help="optional HTTP base URL for perf_bench_inner and micro_30s")
    t1.add_argument("--micro", action="store_true", help="run 30s HTTP micro-bench + fleet memory collector")
    t1.add_argument("--micro-duration", default="30s")
    t1.add_argument("--micro-writes", action="store_true", help="opt-in write load in micro_30s (mutates khitmee-perf DB!)")
    t1.add_argument("--compare-baseline", default=None, help="path to baseline bench_inner JSON for Markdown delta table")
    t1.add_argument("--out-dir", default="perf-suite/tmp/tier1-latest")

    rc = sub.add_parser("radical-check", help="Fast 6-service radical-2gb health, metrics, memory, and optional CSV export probe")
    rc.add_argument("--edge-url", default="http://127.0.0.1:18088")
    rc.add_argument("--http-url", default="http://127.0.0.1:18086")
    rc.add_argument("--memory-seconds", type=int, default=6)
    rc.add_argument("--export-probe", action="store_true", help="run timed CSV export enqueue+download probe")
    rc.add_argument("--export-from-date", default="2026-10-27")
    rc.add_argument("--export-to-date", default="2026-11-26")
    rc.add_argument("--out-dir", default="perf-suite/tmp/radical-check")

    return parser


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    if args.cmd == "tier0":
        return run_tier0(args)
    if args.cmd == "tier1":
        return run_tier1(args)
    if args.cmd == "radical-check":
        return run_radical_check(args)
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
