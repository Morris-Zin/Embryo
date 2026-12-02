#!/usr/bin/env python3
"""Measure Khitmee desktop process cost on Windows.

Native mode uses only the standard library (ctypes against Win32 APIs). If
psutil is installed it is used as a fallback/ convenience for web-browser
process discovery, but it is not required for native measurements.
"""

from __future__ import annotations

import argparse
import ctypes
import json
import os
import statistics
import subprocess
import sys
import tempfile
import time
from ctypes import wintypes
from pathlib import Path
from typing import Any, Iterable

if sys.platform != "win32":
    raise SystemExit("measure.py currently supports Windows only")

kernel32 = ctypes.windll.kernel32
psapi = ctypes.windll.psapi
user32 = ctypes.windll.user32

PROCESS_QUERY_INFORMATION = 0x0400
PROCESS_VM_READ = 0x0010
PROCESS_TERMINATE = 0x0001
TH32CS_SNAPPROCESS = 0x00000002
TH32CS_SNAPTHREAD = 0x00000004
INVALID_HANDLE_VALUE = ctypes.c_void_p(-1).value

SCREEN_IDS = {
    "sales": 0,
    "counter": 0,
    "transfer": 1,
    "invoice-list": 2,
    "invoice-detail": 3,
    "item-search": 4,
    "frappe-list": 5,
    "list": 5,
    "frappe-form": 6,
    "form": 6,
    "frappe-tree": 7,
    "tree": 7,
    "login": 8,
    "home": 9,
    "report": 10,
    "dashboard": 11,
    "kanban": 12,
    "calendar": 13,
    "print": 14,
}


class FILETIME(ctypes.Structure):
    _fields_ = [("dwLowDateTime", wintypes.DWORD), ("dwHighDateTime", wintypes.DWORD)]


class PROCESS_MEMORY_COUNTERS_EX(ctypes.Structure):
    _fields_ = [
        ("cb", wintypes.DWORD),
        ("PageFaultCount", wintypes.DWORD),
        ("PeakWorkingSetSize", ctypes.c_size_t),
        ("WorkingSetSize", ctypes.c_size_t),
        ("QuotaPeakPagedPoolUsage", ctypes.c_size_t),
        ("QuotaPagedPoolUsage", ctypes.c_size_t),
        ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t),
        ("QuotaNonPagedPoolUsage", ctypes.c_size_t),
        ("PagefileUsage", ctypes.c_size_t),
        ("PeakPagefileUsage", ctypes.c_size_t),
        ("PrivateUsage", ctypes.c_size_t),
    ]


class THREADENTRY32(ctypes.Structure):
    _fields_ = [
        ("dwSize", wintypes.DWORD),
        ("cntUsage", wintypes.DWORD),
        ("th32ThreadID", wintypes.DWORD),
        ("th32OwnerProcessID", wintypes.DWORD),
        ("tpBasePri", wintypes.LONG),
        ("tpDeltaPri", wintypes.LONG),
        ("dwFlags", wintypes.DWORD),
    ]


class PROCESSENTRY32W(ctypes.Structure):
    _fields_ = [
        ("dwSize", wintypes.DWORD),
        ("cntUsage", wintypes.DWORD),
        ("th32ProcessID", wintypes.DWORD),
        ("th32DefaultHeapID", ctypes.POINTER(ctypes.c_ulong)),
        ("th32ModuleID", wintypes.DWORD),
        ("cntThreads", wintypes.DWORD),
        ("th32ParentProcessID", wintypes.DWORD),
        ("pcPriClassBase", wintypes.LONG),
        ("dwFlags", wintypes.DWORD),
        ("szExeFile", wintypes.WCHAR * 260),
    ]


kernel32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
kernel32.OpenProcess.restype = wintypes.HANDLE
kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
kernel32.GetProcessTimes.argtypes = [
    wintypes.HANDLE,
    ctypes.POINTER(FILETIME),
    ctypes.POINTER(FILETIME),
    ctypes.POINTER(FILETIME),
    ctypes.POINTER(FILETIME),
]
psapi.GetProcessMemoryInfo.argtypes = [
    wintypes.HANDLE,
    ctypes.POINTER(PROCESS_MEMORY_COUNTERS_EX),
    wintypes.DWORD,
]
kernel32.CreateToolhelp32Snapshot.argtypes = [wintypes.DWORD, wintypes.DWORD]
kernel32.CreateToolhelp32Snapshot.restype = wintypes.HANDLE
kernel32.Process32FirstW.argtypes = [wintypes.HANDLE, ctypes.POINTER(PROCESSENTRY32W)]
kernel32.Process32NextW.argtypes = [wintypes.HANDLE, ctypes.POINTER(PROCESSENTRY32W)]
kernel32.Thread32First.argtypes = [wintypes.HANDLE, ctypes.POINTER(THREADENTRY32)]
kernel32.Thread32Next.argtypes = [wintypes.HANDLE, ctypes.POINTER(THREADENTRY32)]
user32.IsWindowVisible.argtypes = [wintypes.HWND]
user32.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
user32.GetWindowTextLengthW.argtypes = [wintypes.HWND]


def filetime_seconds(value: FILETIME) -> float:
    ticks = (value.dwHighDateTime << 32) | value.dwLowDateTime
    return ticks / 10_000_000.0


def process_snapshot(pid: int) -> dict[str, float | int] | None:
    handle = kernel32.OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, False, pid)
    if not handle:
        return None
    try:
        memory = PROCESS_MEMORY_COUNTERS_EX()
        memory.cb = ctypes.sizeof(PROCESS_MEMORY_COUNTERS_EX)
        if not psapi.GetProcessMemoryInfo(handle, ctypes.byref(memory), memory.cb):
            return None
        creation = FILETIME()
        exit_time = FILETIME()
        kernel = FILETIME()
        user = FILETIME()
        if not kernel32.GetProcessTimes(
            handle,
            ctypes.byref(creation),
            ctypes.byref(exit_time),
            ctypes.byref(kernel),
            ctypes.byref(user),
        ):
            return None
        return {
            "private_bytes": int(memory.PrivateUsage),
            "working_set_bytes": int(memory.WorkingSetSize),
            "cpu_seconds": filetime_seconds(kernel) + filetime_seconds(user),
        }
    finally:
        kernel32.CloseHandle(handle)


def process_parent_map() -> dict[int, int]:
    snapshot = kernel32.CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)
    if snapshot == INVALID_HANDLE_VALUE or not snapshot:
        return {}
    parents: dict[int, int] = {}
    try:
        entry = PROCESSENTRY32W()
        entry.dwSize = ctypes.sizeof(PROCESSENTRY32W)
        ok = kernel32.Process32FirstW(snapshot, ctypes.byref(entry))
        while ok:
            parents[int(entry.th32ProcessID)] = int(entry.th32ParentProcessID)
            ok = kernel32.Process32NextW(snapshot, ctypes.byref(entry))
    finally:
        kernel32.CloseHandle(snapshot)
    return parents


def process_tree(root_pid: int) -> list[int]:
    parents = process_parent_map()
    children: dict[int, list[int]] = {}
    for pid, parent in parents.items():
        children.setdefault(parent, []).append(pid)
    result = [root_pid]
    queue = [root_pid]
    while queue:
        current = queue.pop(0)
        for child in children.get(current, []):
            if child not in result:
                result.append(child)
                queue.append(child)
    return result


def thread_counts() -> dict[int, int]:
    snapshot = kernel32.CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0)
    if snapshot == INVALID_HANDLE_VALUE or not snapshot:
        return {}
    counts: dict[int, int] = {}
    try:
        entry = THREADENTRY32()
        entry.dwSize = ctypes.sizeof(THREADENTRY32)
        ok = kernel32.Thread32First(snapshot, ctypes.byref(entry))
        while ok:
            owner = int(entry.th32OwnerProcessID)
            counts[owner] = counts.get(owner, 0) + 1
            ok = kernel32.Thread32Next(snapshot, ctypes.byref(entry))
    finally:
        kernel32.CloseHandle(snapshot)
    return counts


def tree_snapshot(root_pid: int) -> dict[str, float | int]:
    pids = process_tree(root_pid)
    counts = thread_counts()
    private_bytes = 0
    working_set = 0
    cpu_seconds = 0.0
    threads = 0
    live_pids: list[int] = []
    for pid in pids:
        snap = process_snapshot(pid)
        if snap is None:
            continue
        live_pids.append(pid)
        private_bytes += int(snap["private_bytes"])
        working_set += int(snap["working_set_bytes"])
        cpu_seconds += float(snap["cpu_seconds"])
        threads += counts.get(pid, 0)
    return {
        "process_count": len(live_pids),
        "private_bytes": private_bytes,
        "working_set_bytes": working_set,
        "cpu_seconds": cpu_seconds,
        "thread_count": threads,
    }


def visible_window_exists(pids: Iterable[int]) -> bool:
    wanted = set(int(pid) for pid in pids)
    found = ctypes.c_bool(False)

    enum_proc_type = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)

    def callback(hwnd: int, lparam: int) -> bool:
        pid = wintypes.DWORD()
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
        if int(pid.value) in wanted and user32.IsWindowVisible(hwnd):
            # A zero-length title can be a transient/helper window. Slint's shell has a title.
            if user32.GetWindowTextLengthW(hwnd) > 0:
                found.value = True
                return False
        return True

    callback_ref = enum_proc_type(callback)
    user32.EnumWindows(callback_ref, 0)
    return bool(found.value)


def terminate_tree(root_pid: int) -> None:
    # Children first, then the root. This only terminates processes this script launched.
    for pid in reversed(process_tree(root_pid)):
        handle = kernel32.OpenProcess(PROCESS_TERMINATE, False, pid)
        if handle:
            try:
                kernel32.TerminateProcess(handle, 1)
            finally:
                kernel32.CloseHandle(handle)


def parse_env_file(path: Path) -> dict[str, str]:
    values: dict[str, str] = {}
    if not path or not path.is_file():
        return values
    for raw_line in path.read_text(encoding="utf-8", errors="replace").splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        if line.startswith("export "):
            line = line[len("export ") :].strip()
        key, value = line.split("=", 1)
        key = key.strip()
        value = value.strip().strip('"').strip("'")
        if key:
            values[key] = value
    return values


def percentile(values: list[float], percent: float) -> float:
    if not values:
        return 0.0
    ordered = sorted(values)
    index = min(len(ordered) - 1, max(0, round((percent / 100.0) * (len(ordered) - 1))))
    return ordered[index]


def mib(value: float | int) -> float:
    return float(value) / (1024.0 * 1024.0)


def summarize(
    samples: list[dict[str, Any]],
    visible_ms: float | None,
    analysis_start_s: float | None = None,
) -> dict[str, Any]:
    if not samples:
        return {}
    analysis_samples = samples
    if analysis_start_s is not None:
        filtered = [sample for sample in samples if sample["elapsed_s"] >= analysis_start_s]
        if filtered:
            analysis_samples = filtered
    intervals = [
        sample["cpu_percent_since_previous"]
        for sample in analysis_samples[1:]
        if sample["cpu_percent_since_previous"] is not None
    ]
    first = analysis_samples[0]
    last = analysis_samples[-1]
    wall = max(0.001, last["elapsed_s"] - first["elapsed_s"])
    cpu_avg = max(0.0, (last["cpu_seconds"] - first["cpu_seconds"]) / wall * 100.0)
    return {
        "sample_count": len(samples),
        "process_count_end": last["process_count"],
        "thread_count_end": last["thread_count"],
        "thread_count_max": max(sample["thread_count"] for sample in samples),
        "time_to_window_visible_ms": visible_ms,
        "idle_cpu_percent_avg_one_core": cpu_avg,
        "idle_cpu_percent_p95_one_core": percentile(intervals, 95),
        "private_bytes_end": last["private_bytes"],
        "private_mib_end": mib(last["private_bytes"]),
        "private_bytes_max": max(sample["private_bytes"] for sample in samples),
        "private_mib_max": mib(max(sample["private_bytes"] for sample in samples)),
        "working_set_bytes_end": last["working_set_bytes"],
        "working_set_mib_end": mib(last["working_set_bytes"]),
        "working_set_mib_max": mib(max(sample["working_set_bytes"] for sample in samples)),
        "cpu_seconds_total": last["cpu_seconds"],
        "memory_growth_mib_first_to_last": mib(last["private_bytes"] - first["private_bytes"]),
        "analysis_sample_count": len(analysis_samples),
        "analysis_start_s": analysis_start_s,
    }


def default_exe() -> Path:
    return Path(__file__).resolve().parents[2] / "target" / "release" / "khitmee-desktop.exe"


def default_env_file() -> Path:
    external = Path(r"E:\Khitmee-ERPNext\desktop-frontend\dist\Khitmee-Desktop-win64\khitmee.env")
    if external.is_file():
        return external
    return Path(__file__).resolve().parents[2] / "dist" / "Khitmee-Desktop-win64" / "khitmee.env"


def screen_id(value: str | None) -> int | None:
    if value is None:
        return None
    lowered = value.strip().lower()
    if lowered in SCREEN_IDS:
        return SCREEN_IDS[lowered]
    return int(lowered)


def measure_native(args: argparse.Namespace) -> dict[str, Any]:
    exe = Path(args.exe).resolve()
    if not exe.is_file():
        raise SystemExit(f"native executable not found: {exe}")
    env = os.environ.copy()
    env_file = Path(args.env_file).resolve() if args.env_file else default_env_file()
    env_values = parse_env_file(env_file)
    env.update(env_values)
    if args.screen is not None:
        env["KHITMEE_INITIAL_SCREEN"] = str(screen_id(args.screen))
    if args.backend:
        env["SLINT_BACKEND"] = args.backend
    for assignment in args.set or []:
        key, sep, value = assignment.partition("=")
        if not sep or not key:
            raise SystemExit(f"--set must be KEY=VALUE, got {assignment!r}")
        env[key] = value

    creationflags = getattr(subprocess, "CREATE_NEW_PROCESS_GROUP", 0)
    start = time.perf_counter()
    proc = subprocess.Popen(
        [str(exe), *args.app_args],
        env=env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        creationflags=creationflags,
    )
    visible_ms: float | None = None
    samples: list[dict[str, Any]] = []
    error: str | None = None
    try:
        deadline = start + args.window_timeout
        while time.perf_counter() < deadline:
            if proc.poll() is not None:
                error = f"process exited before a visible window (exit {proc.returncode})"
                break
            tree = process_tree(proc.pid)
            snap = tree_snapshot(proc.pid)
            now = time.perf_counter()
            sample = {
                "elapsed_s": now - start,
                **snap,
                "cpu_percent_since_previous": None,
                "window_visible": visible_window_exists(tree),
            }
            if sample["window_visible"] and visible_ms is None:
                visible_ms = sample["elapsed_s"] * 1000.0
            samples.append(sample)
            if visible_ms is not None:
                break
            time.sleep(args.sample_interval)

        if visible_ms is None and error is None:
            error = f"no visible titled window within {args.window_timeout:.1f}s"

        idle_end = time.perf_counter() + args.settle_seconds + args.idle_seconds
        while time.perf_counter() < idle_end and proc.poll() is None:
            time.sleep(args.sample_interval)
            now = time.perf_counter()
            tree = process_tree(proc.pid)
            snap = tree_snapshot(proc.pid)
            sample = {
                "elapsed_s": now - start,
                **snap,
                "cpu_percent_since_previous": None,
                "window_visible": visible_window_exists(tree),
            }
            samples.append(sample)

        for previous, current in zip(samples, samples[1:]):
            elapsed = current["elapsed_s"] - previous["elapsed_s"]
            if elapsed > 0:
                current["cpu_percent_since_previous"] = max(
                    0.0,
                    (current["cpu_seconds"] - previous["cpu_seconds"]) / elapsed * 100.0,
                )
        if proc.poll() is not None and error is None:
            error = f"process exited during measurement (exit {proc.returncode})"
    finally:
        if proc.poll() is None:
            terminate_tree(proc.pid)
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()

    return {
        "kind": "native",
        "exe": str(exe),
        "env_file": str(env_file) if env_file.is_file() else None,
        "screen": args.screen,
        "backend": args.backend or env.get("SLINT_BACKEND") or "default",
        "started_at": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
        "error": error,
        "summary": summarize(
            samples,
            visible_ms,
            (visible_ms / 1000.0 + args.settle_seconds) if visible_ms is not None else None,
        ),
        "samples": samples if args.include_samples else [],
    }


def browser_processes_with_psutil(profile_dir: str) -> list[Any]:
    try:
        import psutil  # type: ignore
    except ImportError as exc:
        raise SystemExit("--web requires psutil for browser process discovery (pip install psutil)") from exc
    needle = os.path.normcase(profile_dir)
    matches = []
    for proc in psutil.process_iter(["pid", "cmdline"]):
        try:
            cmdline = os.path.normcase(" ".join(proc.info.get("cmdline") or []))
            if needle in cmdline:
                matches.append(proc)
        except (psutil.NoSuchProcess, psutil.AccessDenied):
            continue
    return matches


def measure_web(args: argparse.Namespace) -> dict[str, Any]:
    try:
        from playwright.sync_api import sync_playwright  # type: ignore
    except ImportError as exc:
        raise SystemExit("--web requires Playwright (pip install playwright)") from exc
    try:
        import psutil  # type: ignore
    except ImportError as exc:
        raise SystemExit("--web requires psutil for process-tree measurement (pip install psutil)") from exc

    env_file = Path(args.env_file).resolve() if args.env_file else default_env_file()
    env_values = parse_env_file(env_file)
    base_url = (args.url or env_values.get("KHITMEE_ERP_URL") or "http://127.0.0.1:18087").rstrip("/")
    route = args.route if args.route.startswith("/") else "/" + args.route
    url = base_url + route
    start = time.perf_counter()
    samples: list[dict[str, Any]] = []
    visible_ms: float | None = None
    error: str | None = None

    with tempfile.TemporaryDirectory(prefix="khitmee-web-perf-") as profile:
        with sync_playwright() as playwright:
            channel = None if args.browser == "chromium" else args.browser
            context = playwright.chromium.launch_persistent_context(
                profile,
                headless=False,
                channel=channel,
                viewport={"width": args.width, "height": args.height},
            )
            try:
                page = context.pages[0] if context.pages else context.new_page()
                page.goto(url, wait_until="domcontentloaded", timeout=args.window_timeout * 1000)
                visible_ms = (time.perf_counter() - start) * 1000.0
                # Best effort sign-in without ever printing credentials. Frappe's login input
                # names/ids have changed across versions, so try the common selectors in order.
                try:
                    password_boxes = page.locator("input[type='password']")
                    if password_boxes.count() and env_values.get("KHITMEE_ERP_USER"):
                        user_box = page.locator("input[name='usr'], input#login_email, input[type='email'], input[name='email']").first
                        user_box.fill(env_values.get("KHITMEE_ERP_USER", ""), timeout=1500)
                        password_boxes.first.fill(env_values.get("KHITMEE_ERP_PASS", ""), timeout=1500)
                        password_boxes.first.press("Enter")
                        page.wait_for_load_state("domcontentloaded", timeout=10000)
                        page.goto(url, wait_until="domcontentloaded", timeout=10000)
                except Exception:
                    pass

                end = time.perf_counter() + args.settle_seconds + args.idle_seconds
                while time.perf_counter() < end:
                    procs = browser_processes_with_psutil(profile)
                    private_bytes = 0
                    working_set = 0
                    cpu_seconds = 0.0
                    threads = 0
                    for proc in procs:
                        try:
                            mem = proc.memory_info_ex()
                            times = proc.cpu_times()
                            private_bytes += getattr(mem, "private", 0)
                            working_set += getattr(mem, "rss", 0)
                            cpu_seconds += float(times.user) + float(times.system)
                            threads += proc.num_threads()
                        except (psutil.NoSuchProcess, psutil.AccessDenied):
                            continue
                    samples.append(
                        {
                            "elapsed_s": time.perf_counter() - start,
                            "process_count": len(procs),
                            "private_bytes": private_bytes,
                            "working_set_bytes": working_set,
                            "cpu_seconds": cpu_seconds,
                            "thread_count": threads,
                            "cpu_percent_since_previous": None,
                            "window_visible": True,
                        }
                    )
                    time.sleep(args.sample_interval)
                for previous, current in zip(samples, samples[1:]):
                    elapsed = current["elapsed_s"] - previous["elapsed_s"]
                    if elapsed > 0:
                        current["cpu_percent_since_previous"] = max(
                            0.0,
                            (current["cpu_seconds"] - previous["cpu_seconds"]) / elapsed * 100.0,
                        )
            except Exception as exc:
                error = f"web measurement failed: {exc}"
            finally:
                context.close()

    return {
        "kind": "web",
        "url": url,
        "browser": args.browser,
        "route": route,
        "started_at": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
        "error": error,
        "summary": summarize(
            samples,
            visible_ms,
            (visible_ms / 1000.0 + args.settle_seconds) if visible_ms is not None else None,
        ),
        "samples": samples if args.include_samples else [],
    }


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--web", action="store_true", help="measure Chromium/Edge through Playwright instead of the native app")
    parser.add_argument("--exe", default=str(default_exe()), help="native executable path")
    parser.add_argument("--env-file", default=str(default_env_file()), help="dotenv-style launch environment file (values are never printed)")
    parser.add_argument("--screen", default="home", help="KHITMEE_INITIAL_SCREEN name or number")
    parser.add_argument("--backend", help="SLINT_BACKEND value for native mode, e.g. software, femtovg, skia")
    parser.add_argument("--set", action="append", help="additional KEY=VALUE environment override; may be repeated")
    parser.add_argument("--idle-seconds", type=float, default=60.0, help="idle sampling duration after the settle period")
    parser.add_argument("--settle-seconds", type=float, default=10.0, help="post-paint startup time excluded from idle CPU/memory-growth summaries")
    parser.add_argument("--window-timeout", type=float, default=30.0, help="maximum wait for the first visible native window or web DOM content")
    parser.add_argument("--sample-interval", type=float, default=0.5, help="seconds between process samples")
    parser.add_argument("--include-samples", action="store_true", help="include the full time series in JSON output")
    parser.add_argument("--output", help="write JSON to this path instead of stdout")
    parser.add_argument("--app-args", nargs=argparse.REMAINDER, default=[], help="arguments passed to the native executable after --app-args")
    parser.add_argument("--url", help="web base URL (defaults to KHITMEE_ERP_URL or the local perf bench)")
    parser.add_argument("--route", default="/app", help="web route to measure")
    parser.add_argument("--browser", default="msedge", choices=["msedge", "chrome", "chromium"], help="browser channel for --web")
    parser.add_argument("--width", type=int, default=1366)
    parser.add_argument("--height", type=int, default=768)
    return parser


def main() -> int:
    args = build_parser().parse_args()
    result = measure_web(args) if args.web else measure_native(args)
    payload = json.dumps(result, indent=2, sort_keys=True)
    if args.output:
        output = Path(args.output)
        output.parent.mkdir(parents=True, exist_ok=True)
        output.write_text(payload + "\n", encoding="utf-8")
    else:
        print(payload)
    return 1 if result.get("error") else 0


if __name__ == "__main__":
    raise SystemExit(main())
