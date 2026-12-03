#!/usr/bin/env python3
"""Measure Windows first-launch shell paint, including the portable setup flow."""

from __future__ import annotations

import argparse
import ctypes
import json
import math
import os
import shutil
import subprocess
import tempfile
import time
from pathlib import Path

from measure import FILETIME, PROCESS_QUERY_INFORMATION, kernel32


SHELL_BUDGET_MS = 400
UNIX_EPOCH_FILETIME = 116_444_736_000_000_000
PORTABLE_EXE = "khitmee-desktop.exe"
SHORTCUT_INSTALLER = "Install Start Menu Shortcut.ps1"


def process_creation_ns(pid: int) -> int:
    handle = kernel32.OpenProcess(PROCESS_QUERY_INFORMATION, False, pid)
    if not handle:
        raise ctypes.WinError()
    try:
        created, exited, kernel, user = (FILETIME() for _ in range(4))
        if not kernel32.GetProcessTimes(
            handle, ctypes.byref(created), ctypes.byref(exited), ctypes.byref(kernel), ctypes.byref(user),
        ):
            raise ctypes.WinError()
        ticks = (created.dwHighDateTime << 32) | created.dwLowDateTime
        return (ticks - UNIX_EPOCH_FILETIME) * 100
    finally:
        kernel32.CloseHandle(handle)


def startup_events(trace: Path) -> dict[str, float]:
    try:
        contents = trace.read_bytes()
    except FileNotFoundError:
        return {}
    events = {}
    # The renderer may still be writing the last line.
    for line in contents.split(b"\n")[:-1]:
        entry = json.loads(line)
        if entry["event"] in {"main_entered", "shell_frame"}:
            events[entry["event"]] = float(entry["ms"])
    return events


def isolated_environment(profile: Path, source_dir: Path, backend: str) -> dict[str, str]:
    profile.mkdir()
    env = {key: value for key, value in os.environ.items() if not key.upper().startswith(("KHITMEE_", "SLINT_"))}
    env.update(
        APPDATA=str(profile / "roaming"),
        LOCALAPPDATA=str(profile / "local"),
        KHITMEE_NATIVE_DATA_DIR=str(profile / "data"),
        KHITMEE_STATE_DIR=str(profile / "state"),
        KHITMEE_ALLOW_MULTIPLE_INSTANCES="1",
        KHITMEE_PERF_TRACE=str(profile / "startup.jsonl"),
        SLINT_BACKEND=backend,
        PATH=os.pathsep.join((str(source_dir), env.get("PATH", ""))),
    )
    return env


def launch(
    exe: Path, source_dir: Path, profile: Path, backend: str, *, launch_args: tuple[str, ...] = ("/app/home",),
) -> dict[str, float]:
    trace = profile / "startup.jsonl"
    env = isolated_environment(profile, source_dir, backend)
    started = time.perf_counter_ns()
    # Use the same clock domain as the Windows creation FILETIME. The renderer
    # uses a monotonic clock after main, measured from this same creation time.
    launch_wall = time.time_ns()
    with subprocess.Popen(
        [str(exe), *launch_args], cwd=source_dir, env=env,
        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    ) as process:
        spawn_ms = (time.perf_counter_ns() - started) / 1e6
        try:
            created_ms = (process_creation_ns(process.pid) - launch_wall) / 1e6
            while time.perf_counter_ns() - started < 15_000_000_000:
                if process.poll() is not None:
                    raise RuntimeError(f"desktop exited before shell paint (exit {process.returncode})")
                events = startup_events(trace)
                if {"main_entered", "shell_frame"} <= events.keys():
                    main_ms, shell_ms = (events[event] + created_ms for event in ("main_entered", "shell_frame"))
                    if not (0 <= main_ms <= shell_ms and math.isfinite(shell_ms)):
                        raise RuntimeError("desktop startup trace has invalid timestamps")
                    return {"spawn_ms": spawn_ms, "main_ms": main_ms, "shell_ms": shell_ms}
                time.sleep(0.005)
            raise RuntimeError("desktop shell did not paint within 15 seconds")
        finally:
            if process.poll() is None:
                process.kill()


def measure_first_launch(exe: Path, trials: int, backend: str = "software") -> dict:
    exe = exe.resolve(strict=True)
    samples = []
    for _ in range(trials):
        with tempfile.TemporaryDirectory(prefix="khitmee-first-launch-") as directory:
            root = Path(directory)
            installed = root / exe.name
            shutil.copy2(exe, installed)
            first = launch(installed, exe.parent, root / "first-profile", backend)
            repeat = launch(installed, exe.parent, root / "repeat-profile", backend)
            samples.append({"first": first, "repeat": repeat})
    worst_ms = max(sample["first"]["shell_ms"] for sample in samples)
    return {
        "exe_bytes": exe.stat().st_size,
        "backend": backend,
        "samples": samples,
        "first_execution_shell_ms": worst_ms,
        "shell_budget_ms": SHELL_BUDGET_MS,
        "within_budget": worst_ms <= SHELL_BUDGET_MS,
    }


def install_shortcut(portable_dir: Path, profile: Path, backend: str) -> float:
    env = isolated_environment(profile, portable_dir, backend)
    programs = profile.parent / "Programs"
    started = time.perf_counter_ns()
    result = subprocess.run(
        [
            "powershell.exe", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass",
            "-File", str(portable_dir / SHORTCUT_INSTALLER), "-ProgramsDirectory", str(programs),
        ],
        cwd=portable_dir, env=env, stdin=subprocess.DEVNULL, capture_output=True, text=True,
        creationflags=subprocess.CREATE_NO_WINDOW, timeout=45,
    )
    setup_ms = (time.perf_counter_ns() - started) / 1e6
    if result.returncode or not (programs / "Khitmee Desktop.lnk").is_file():
        raise RuntimeError(f"portable shortcut setup failed (exit {result.returncode}): {result.stderr.strip()}")
    # Creating a shortcut can initialize Windows' own shell cache in LOCALAPPDATA.
    if any((profile / name).exists() for name in ("startup.jsonl", "state", "data")):
        raise RuntimeError("warm-up initialized desktop application state")
    return setup_ms


def measure_portable_setup(portable_dir: Path, trials: int, backend: str) -> dict:
    portable_dir = portable_dir.resolve(strict=True)
    package_files = [portable_dir / PORTABLE_EXE, portable_dir / SHORTCUT_INSTALLER, *portable_dir.glob("*.dll")]
    samples = []
    for trial in range(trials):
        with tempfile.TemporaryDirectory(prefix="khitmee-first-launch-") as directory:
            root = Path(directory)
            sample = {}
            # Alternate to reduce any bias from running one flow first every time.
            flows = ("without_setup", "after_setup")
            for flow in (flows if trial % 2 == 0 else reversed(flows)):
                staged = root / flow
                staged.mkdir()
                for path in package_files:
                    shutil.copy2(path, staged / path.name)
                if flow == "after_setup":
                    sample["setup_ms"] = install_shortcut(staged, root / "setup-profile", backend)
                # Launch the same executable and working directory as the shortcut
                # with fresh state and no route or sign-in credentials.
                sample[flow] = launch(staged / PORTABLE_EXE, staged, root / f"{flow}-profile", backend, launch_args=())
            samples.append(sample)
    worst_ms = max(sample["after_setup"]["shell_ms"] for sample in samples)
    return {
        "exe_bytes": package_files[0].stat().st_size,
        "backend": backend,
        "samples": samples,
        "post_setup_first_launch_shell_ms": worst_ms,
        "shell_budget_ms": SHELL_BUDGET_MS,
        "within_budget": worst_ms <= SHELL_BUDGET_MS,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--exe", type=Path, help="measure a fresh EXE copy before and after its first execution")
    source.add_argument("--portable-dir", type=Path, help="compare fresh portable copies with and without shortcut setup")
    parser.add_argument("--trials", type=int, default=5)
    parser.add_argument("--backend", default="software")
    args = parser.parse_args()
    if args.trials < 1:
        parser.error("--trials must be positive")
    try:
        if args.portable_dir is not None:
            evidence = measure_portable_setup(args.portable_dir, args.trials, args.backend)
        else:
            evidence = measure_first_launch(args.exe, args.trials, args.backend)
    except (OSError, ValueError, RuntimeError, subprocess.TimeoutExpired) as error:
        print(json.dumps({"error": str(error)}, indent=2))
        return 2
    print(json.dumps(evidence, indent=2))
    return 0 if evidence["within_budget"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
