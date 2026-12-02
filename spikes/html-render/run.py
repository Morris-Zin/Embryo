#!/usr/bin/env python3
"""Render every fixture with Edge and each spike engine, then score and measure.

    python run.py [--engines baseline blitz litehtml litehtml-stock] [--skip-memory]

Needs out/bin/<variant>.exe from build.sh and fixtures from make_fixtures.py.
"""
from __future__ import annotations

import argparse
import ctypes
import json
import statistics
import subprocess
import sys
import time
from ctypes import wintypes
from pathlib import Path

from PIL import Image
from playwright.sync_api import sync_playwright

HERE = Path(__file__).resolve().parent
OUT = HERE / "out"
SSIM = HERE.parents[1] / "desktop-frontend/tools/oracle/ssim_compare.py"
ASSETS = HERE / "fixtures/assets"
BASE = "http://erp.invalid/"
WIDTHS = (1366, 1920)
FIXTURES = {
    "invoice": "fixtures/private/invoice.html",
    "invoice_inter": "fixtures/private/invoice_inter.html",
    "long": "fixtures/private/long.html",
    "rich": "fixtures/rich.html",
    "rich_inter": "fixtures/private/rich_inter.html",
    "invoice_shim": "fixtures/private/invoice_shim.html",
    "long_shim": "fixtures/private/long_shim.html",
}
# Pre-processed variants are scored against Edge's rendering of the original.
REFERENCE = {"invoice_shim": "invoice", "long_shim": "long"}
PAGE_COLUMN = 797  # .print-format max-width 8.3in
EXE = {"baseline": "baseline", "blitz": "blitz", "litehtml": "litehtml", "litehtml-stock": "litehtml"}


class MemCounters(ctypes.Structure):
    _fields_ = [("cb", wintypes.DWORD), ("PageFaultCount", wintypes.DWORD)] + [
        (n, ctypes.c_size_t)
        for n in (
            "PeakWorkingSetSize", "WorkingSetSize", "QuotaPeakPagedPoolUsage", "QuotaPagedPoolUsage",
            "QuotaPeakNonPagedPoolUsage", "QuotaNonPagedPoolUsage", "PagefileUsage", "PeakPagefileUsage",
            "PrivateUsage", "PrivateWorkingSetSize",
        )
    ] + [("SharedCommitUsage", ctypes.c_ulonglong)]


def process_memory(pid: int) -> tuple[float, float]:
    k32 = ctypes.WinDLL("kernel32")
    k32.OpenProcess.restype = wintypes.HANDLE
    handle = k32.OpenProcess(0x1000, False, pid)
    if not handle:
        return 0.0, 0.0
    c = MemCounters()
    c.cb = ctypes.sizeof(c)
    k32.K32GetProcessMemoryInfo.argtypes = [wintypes.HANDLE, ctypes.c_void_p, wintypes.DWORD]
    k32.K32GetProcessMemoryInfo(handle, ctypes.byref(c), c.cb)
    k32.CloseHandle(wintypes.HANDLE(handle))
    return c.PrivateUsage / 2**20, c.PrivateWorkingSetSize / 2**20


def edge_references(results: dict) -> None:
    (OUT / "edge").mkdir(parents=True, exist_ok=True)
    with sync_playwright() as p:
        for name, rel in FIXTURES.items():
            if name in REFERENCE:
                continue
            html = (HERE / rel).read_text(encoding="utf-8")
            for width in WIDTHS:
                # A fresh browser per case so timing and memory are comparable.
                browser = p.chromium.launch(channel="msedge", headless=True)
                page = browser.new_page(viewport={"width": width, "height": 900}, device_scale_factor=1)

                def serve(route):
                    path = route.request.url.removeprefix(BASE)
                    if path == "page.html":
                        return route.fulfill(body=html, content_type="text/html; charset=utf-8")
                    asset = ASSETS / path
                    if asset.is_file():
                        return route.fulfill(body=asset.read_bytes(), content_type="image/png")
                    return route.fulfill(status=404, body="")

                page.route(BASE + "**", serve)
                start = time.perf_counter()
                page.goto(BASE + "page.html", wait_until="load")
                page.evaluate("document.fonts.ready.then(() => 0)")
                loaded = time.perf_counter()
                page.screenshot(path=str(OUT / f"edge/{name}_{width}.png"), full_page=True)
                shot = time.perf_counter()
                cdp = browser.new_browser_cdp_session()
                procs = cdp.send("SystemInfo.getProcessInfo")["processInfo"]
                mem = [process_memory(int(x["id"])) for x in procs]
                results["edge"][f"{name}_{width}"] = {
                    "load_ms": round((loaded - start) * 1000, 1),
                    "screenshot_ms": round((shot - loaded) * 1000, 1),
                    "private_mib": round(sum(m[0] for m in mem), 1),
                    "private_ws_mib": round(sum(m[1] for m in mem), 1),
                    "processes": len(procs),
                    "size": Image.open(OUT / f"edge/{name}_{width}.png").size,
                }
                # Floor: the same page with all content hidden.
                hide = ".print-format *{visibility:hidden!important}" if "print-format" in html else "body *{visibility:hidden!important}"
                page.add_style_tag(content=hide)
                page.screenshot(path=str(OUT / f"edge/{name}_{width}_empty.png"), full_page=True)
                browser.close()


def run_exe(engine: str, fixture: str, width: int, *extra: str) -> dict:
    exe = OUT / "bin" / f"{EXE[engine]}.exe"
    cmd = [str(exe), engine, str(HERE / FIXTURES[fixture]), str(width), "--assets", str(ASSETS), *extra]
    done = subprocess.run(cmd, capture_output=True, text=True, timeout=300)
    if done.returncode != 0:
        return {"error": (done.stderr or f"exit {done.returncode}")[-600:]}
    out = json.loads(done.stdout.strip().splitlines()[-1])
    if done.stderr.strip():
        out["stderr"] = done.stderr.strip()[-600:]
    return out


def pad(path: Path, size: tuple[int, int], dest: Path, crop: tuple[int, int] | None = None) -> None:
    image = Image.open(path).convert("RGBA")
    canvas = Image.new("RGBA", size, (255, 255, 255, 255))
    canvas.paste(image, (0, 0))
    if crop:
        canvas = canvas.crop((crop[0], 0, crop[1], size[1]))
    canvas.save(dest)


def score(reference: Path, candidate: Path, tag: str, column: bool) -> dict:
    a, b = Image.open(reference).size, Image.open(candidate).size
    size = (a[0], max(a[1], b[1]))
    result = {"edge_height": a[1], "height": b[1]}
    crops = {"full": None}
    if column:
        left = (a[0] - PAGE_COLUMN) // 2
        crops["page"] = (left, left + PAGE_COLUMN)
    for kind, crop in crops.items():
        ref, cand = OUT / "cmp" / f"{tag}_{kind}_ref.png", OUT / "cmp" / f"{tag}_{kind}_cand.png"
        pad(reference, size, ref, crop)
        pad(candidate, size, cand, crop)
        for blur in (0, 1):
            report = OUT / "cmp" / f"{tag}_{kind}_b{blur}.json"
            subprocess.run([sys.executable, str(SSIM), str(ref), str(cand), "--report", str(report), "--blur-sigma", str(blur)], capture_output=True, check=True)
            data = json.loads(report.read_text())
            result[f"ssim_{kind}" + ("_blur1" if blur else "")] = round(data["meanSsim"], 4)
    return result


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--engines", nargs="+", default=["baseline", "blitz", "litehtml", "litehtml-stock"])
    parser.add_argument("--skip-memory", action="store_true")
    parser.add_argument("--skip-edge", action="store_true")
    args = parser.parse_args()
    (OUT / "cmp").mkdir(parents=True, exist_ok=True)
    path = OUT / "results.json"
    results = json.loads(path.read_text()) if path.exists() else {}
    for key in ("edge", "render", "ssim", "memory", "size"):
        results.setdefault(key, {})

    if not args.skip_edge:
        edge_references(results)
    for name, rel in FIXTURES.items():
        column = "print-format" in (HERE / rel).read_text(encoding="utf-8")
        for width in WIDTHS:
            tag = f"{name}_{width}"
            ref = f"{REFERENCE.get(name, name)}_{width}"
            if name not in REFERENCE:
                results["ssim"][f"empty_{tag}"] = score(OUT / f"edge/{ref}.png", OUT / f"edge/{ref}_empty.png", f"empty_{tag}", column)
            for engine in args.engines:
                if engine == "baseline":
                    continue
                png = OUT / f"{engine}_{tag}.png"
                png.unlink(missing_ok=True)
                run = run_exe(engine, name, width, "--repeat", "8", "--out", str(png))
                results["render"][f"{engine}_{tag}"] = run
                if png.exists():
                    results["ssim"][f"{engine}_{tag}"] = score(OUT / f"edge/{ref}.png", png, f"{engine}_{tag}", column)
                print(engine, tag, json.dumps(run)[:300], results["ssim"].get(f"{engine}_{tag}"), flush=True)
    path.write_text(json.dumps(results, indent=2))

    if not args.skip_memory:
        for name in ("invoice", "long"):
            for width in WIDTHS:
                heights = {}
                for engine in sorted(args.engines, key=lambda e: e == "baseline"):
                    variants = [engine] if engine != "baseline" else ["baseline"]
                    for variant in variants:
                        for retain in (False, True):
                            extra = ["--ui-ms", "8000"] + (["--retain"] if retain else [])
                            if engine == "baseline":
                                extra += ["--height", str(heights.get(retain, 1400))]
                            if not retain:
                                extra += ["--snapshot", str(OUT / f"window_{engine}_{name}_{width}.png")]
                            runs = [run_exe(variant, name, width, *extra) for _ in range(3)]
                            good = [r for r in runs if r.get("ui_idle")]
                            if not good:
                                results["memory"][f"{engine}_{name}_{width}_{retain}"] = runs[0]
                                continue
                            summary = {k: round(statistics.median(r["ui_idle"][k] for r in good), 2) for k in good[0]["ui_idle"]}
                            summary["peak_private_mib"] = round(statistics.median(r["peak_private_mib"] for r in good), 1)
                            summary["cold_ms"] = round(statistics.median(r["cold_ms"] for r in good), 1)
                            summary["height"] = good[0]["height"]
                            heights[retain] = good[0]["height"]
                            results["memory"][f"{engine}_{name}_{width}_{retain}"] = summary
                            print(engine, name, width, "retain" if retain else "drop", summary, flush=True)
    for exe in (OUT / "bin").glob("*.exe"):
        results["size"][exe.stem] = exe.stat().st_size
    path.write_text(json.dumps(results, indent=2))
    for key, value in results["edge"].items():
        print("edge", key, value)
    print(results["size"])


if __name__ == "__main__":
    main()
