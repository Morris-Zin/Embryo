#!/usr/bin/env python3
"""Render every fixture with Edge and each spike engine, then score and measure.

    python run.py [--engines baseline blitz litehtml litehtml-stock] [--skip-memory]

Needs out/bin/<variant>.exe from build.sh and fixtures from make_fixtures.py.
"""
from __future__ import annotations

import argparse
import ctypes
import json
import mimetypes
import re
import statistics
import subprocess
import sys
import time
from ctypes import wintypes
from pathlib import Path
from urllib.parse import urlsplit

import psutil
from PIL import Image
from playwright.sync_api import sync_playwright

HERE = Path(__file__).resolve().parent
OUT = HERE / "out"
SSIM = HERE.parents[1] / "desktop-frontend/tools/oracle/ssim_compare.py"
ASSETS = HERE / "fixtures/private/assets"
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
    "paged": "fixtures/private/paged.html",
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
        raise ctypes.WinError()
    c = MemCounters()
    c.cb = ctypes.sizeof(c)
    k32.K32GetProcessMemoryInfo.argtypes = [wintypes.HANDLE, ctypes.c_void_p, wintypes.DWORD]
    try:
        if not k32.K32GetProcessMemoryInfo(handle, ctypes.byref(c), c.cb):
            raise ctypes.WinError()
    finally:
        k32.CloseHandle(wintypes.HANDLE(handle))
    return c.PrivateUsage / 2**20, c.PrivateWorkingSetSize / 2**20


def edge_references(results: dict, fixtures: list[str]) -> None:
    (OUT / "edge").mkdir(parents=True, exist_ok=True)
    with sync_playwright() as p:
        for name in dict.fromkeys(REFERENCE.get(f, f) for f in fixtures):
            html = (HERE / FIXTURES[name]).read_text(encoding="utf-8")
            for width in WIDTHS:
                # A fresh browser per case so timing and memory are comparable.
                browser = p.chromium.launch(channel="msedge", headless=True)
                page = browser.new_page(
                    viewport={"width": width, "height": 900},
                    device_scale_factor=1,
                    java_script_enabled=False,
                )
                hidden = False
                selector = ".print-format *" if "print-format" in html else "body *"
                hide = f"<style>{selector}{{visibility:hidden!important}}</style>"

                def serve(route):
                    path = route.request.url.removeprefix(BASE)
                    if path == "page.html":
                        body = html.replace("</head>", hide + "</head>", 1) if hidden else html
                        return route.fulfill(body=body, content_type="text/html; charset=utf-8")
                    asset = (ASSETS / urlsplit(path).path).resolve()
                    if route.request.url.startswith(BASE) and asset.is_relative_to(ASSETS) and asset.is_file():
                        return route.fulfill(path=asset, content_type=mimetypes.guess_type(asset)[0])
                    return route.fulfill(status=404, body="")

                page.route("**/*", serve)
                start = time.perf_counter()
                page.goto(BASE + "page.html", wait_until="load")
                fonts = page.evaluate("""async () => {
                    await document.fonts.ready;
                    return Array.from(document.fonts, ({family, status}) => ({family, status}));
                }""")
                loaded = time.perf_counter()
                page.screenshot(path=str(OUT / f"edge/{name}_{width}.png"), full_page=True)
                shot = time.perf_counter()
                procs = [p for p in psutil.Process().children(recursive=True) if p.name().lower() == "msedge.exe"]
                mem = [process_memory(p.pid) for p in procs]
                results["edge"][f"{name}_{width}"] = {
                    "load_ms": round((loaded - start) * 1000, 1),
                    "screenshot_ms": round((shot - loaded) * 1000, 1),
                    "private_mib": round(sum(m[0] for m in mem), 1),
                    "private_ws_mib": round(sum(m[1] for m in mem), 1),
                    "processes": len(procs),
                    "fonts": fonts,
                    "size": Image.open(OUT / f"edge/{name}_{width}.png").size,
                }
                # Floor: the same page with all content hidden.
                hidden = True
                page.reload(wait_until="load")
                page.screenshot(path=str(OUT / f"edge/{name}_{width}_empty.png"), full_page=True)
                if name == "paged":
                    hidden = False
                    page.reload(wait_until="load")
                    pdf = page.pdf(path=str(OUT / f"edge/paged_{width}.pdf"), prefer_css_page_size=True)
                    results["edge"][f"{name}_{width}"]["printed_pages"] = len(re.findall(rb"/Type /Page\b", pdf))
                print("edge", name, width, results["edge"][f"{name}_{width}"], flush=True)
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


def weasy_render(
    exe: Path, fixture: str, width: int, png: Path, height: int | None = None
) -> dict:
    """Screen approximation uses a single tall PDF page, sized from Edge."""
    import pypdfium2 as pdfium

    css = png.with_suffix(".css")
    pdf_path = png.with_suffix(".pdf")
    extra = []
    if height is not None:
        css.write_text(f"@page {{ size: {width}px {height}px; margin: 0; }}", encoding="utf-8")
        extra = ["--media-type", "screen", "--stylesheet", str(css)]
    cmd = [
        str(exe), "--allowed-protocols", "file,data", "--base-url", ASSETS.as_uri() + "/",
        *extra, str(HERE / FIXTURES[fixture]), str(pdf_path),
    ]
    start = time.perf_counter()
    peak = 0.0
    with subprocess.Popen(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as proc:
        while proc.poll() is None:
            try:
                peak = max(peak, process_memory(proc.pid)[0])
            except OSError:
                pass  # process may exit between poll and OpenProcess
            if time.perf_counter() - start > 90:
                proc.kill()
                raise TimeoutError("WeasyPrint exceeded 90 seconds")
            time.sleep(0.02)
        if proc.returncode:
            raise RuntimeError(f"WeasyPrint exited with code {proc.returncode}")
    with pdfium.PdfDocument(pdf_path) as pdf:
        pages = len(pdf)
        if height is None:
            return {"printed_pages": pages, "peak_cli_private_mib": round(peak, 2)}
        canvas = Image.new("RGBA", (width, height * pages), "white")
        for i in range(pages):
            page = pdf[i]
            try:
                bitmap = page.render(scale=96 / 72)
                canvas.paste(bitmap.to_pil(), (0, height * i))
                bitmap.close()
            finally:
                page.close()
    elapsed = (time.perf_counter() - start) * 1000
    canvas.save(png)
    return {"cold_ms": round(elapsed, 1), "pages": pages, "peak_cli_private_mib": round(peak, 2)}


def pad(path: Path, size: tuple[int, int], dest: Path, crop: tuple[int, int] | None = None) -> None:
    image = Image.open(path).convert("RGBA")
    canvas = Image.new("RGBA", size, (255, 255, 255, 255))
    canvas.paste(image, (0, 0))
    if crop:
        canvas = canvas.crop((crop[0], 0, crop[1], size[1]))
    canvas.save(dest)


def score(reference: Path, candidate: Path, tag: str, column: bool, blur: bool) -> dict:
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
        for sigma in ((0, 1) if blur else (0,)):
            report = OUT / "cmp" / f"{tag}_{kind}_b{sigma}.json"
            subprocess.run([sys.executable, str(SSIM), str(ref), str(cand), "--report", str(report), "--blur-sigma", str(sigma)], capture_output=True, check=True)
            data = json.loads(report.read_text())
            result[f"ssim_{kind}" + ("_blur1" if sigma else "")] = round(data["meanSsim"], 4)
    return result


def memory_runs(engine: str, fixture: str, width: int, idle_ms: int, height: int | None = None) -> dict:
    opts = ["--ui-ms", str(idle_ms)]
    if height is not None:
        opts += ["--height", str(height)]
    snapshot = OUT / f"window_{engine}_{fixture}_{width}.png"
    runs = [run_exe(engine, fixture, width, *opts, "--snapshot", str(snapshot))]
    runs.extend(run_exe(engine, fixture, width, *opts) for _ in range(2))
    good = [r for r in runs if r.get("ui_idle")]
    if not good:
        return runs[0]
    summary = {key: round(statistics.median(r["ui_idle"][key] for r in good), 2) for key in good[0]["ui_idle"]}
    for metric in ("peak_private_mib", "cold_ms", "after_render_private_mib"):
        summary[metric] = round(statistics.median(r[metric] for r in good), 2)
    summary["height"] = good[0]["height"]
    return summary


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--engines", nargs="+", default=["baseline", "blitz", "litehtml", "litehtml-stock"])
    parser.add_argument("--skip-memory", action="store_true")
    parser.add_argument("--skip-edge", action="store_true")
    parser.add_argument("--edge-only", action="store_true")
    parser.add_argument("--skip-render", action="store_true")
    parser.add_argument("--fixtures", nargs="+", choices=FIXTURES, default=list(FIXTURES))
    parser.add_argument("--weasyprint", type=Path, help="Optional WeasyPrint onedir executable")
    parser.add_argument("--blur", action="store_true", help="Also score with blur sigma 1")
    parser.add_argument("--idle-ms", type=int, default=3000)
    parser.add_argument("--memory-fixtures", nargs="+", choices=FIXTURES, default=["invoice", "long"])
    args = parser.parse_args()
    (OUT / "cmp").mkdir(parents=True, exist_ok=True)
    path = OUT / "results.json"
    results = json.loads(path.read_text()) if path.exists() else {}
    for key in ("edge", "render", "ssim", "memory", "size", "pagination"):
        results.setdefault(key, {})

    if not args.skip_edge:
        edge_references(results, args.fixtures)
        path.write_text(json.dumps(results, indent=2))
    if args.edge_only:
        return
    for name in [] if args.skip_render else args.fixtures:
        column = "print-format" in (HERE / FIXTURES[name]).read_text(encoding="utf-8")
        for width in WIDTHS:
            tag = f"{name}_{width}"
            ref = f"{REFERENCE.get(name, name)}_{width}"
            if name not in REFERENCE:
                results["ssim"][f"empty_{tag}"] = score(OUT / f"edge/{ref}.png", OUT / f"edge/{ref}_empty.png", f"empty_{tag}", column, args.blur)
            for engine in args.engines + (["weasyprint"] if args.weasyprint else []):
                if engine == "baseline":
                    continue
                png = OUT / f"{engine}_{tag}.png"
                png.unlink(missing_ok=True)
                if engine == "weasyprint":
                    height = results["edge"][ref]["size"][1]
                    run = weasy_render(args.weasyprint.resolve(), name, width, png, height)
                else:
                    run = run_exe(engine, name, width, "--repeat", "8", "--out", str(png))
                results["render"][f"{engine}_{tag}"] = run
                if png.exists():
                    results["ssim"][f"{engine}_{tag}"] = score(OUT / f"edge/{ref}.png", png, f"{engine}_{tag}", column, args.blur)
                print(engine, tag, json.dumps(run)[:300], results["ssim"].get(f"{engine}_{tag}"), flush=True)
                path.write_text(json.dumps(results, indent=2))
    path.write_text(json.dumps(results, indent=2))

    if not args.skip_memory:
        for name in args.memory_fixtures:
            for width in WIDTHS:
                for engine in (e for e in args.engines if e != "baseline"):
                    summary = memory_runs(engine, name, width, args.idle_ms)
                    tag = f"{engine}_{name}_{width}"
                    if "height" in summary:
                        height = summary["height"]
                        baseline_key = f"baseline_{width}x{height}"
                        if baseline_key not in results["memory"]:
                            results["memory"][baseline_key] = memory_runs("baseline", name, width, args.idle_ms, height)
                        for metric in ("private_mib", "private_ws_mib", "peak_private_mib"):
                            summary[f"delta_{metric}"] = round(summary[metric] - results["memory"][baseline_key][metric], 2)
                    results["memory"][tag] = summary
                    print(tag, summary, flush=True)
                    path.write_text(json.dumps(results, indent=2))
    for exe in (OUT / "bin").glob("*.exe"):
        results["size"][exe.stem] = exe.stat().st_size
    if args.weasyprint:
        import pypdfium2_raw

        dll = Path(pypdfium2_raw.__file__).with_name("pdfium.dll")
        results["size"]["weasyprint_with_pdfium"] = dll.stat().st_size + sum(
            path.stat().st_size for path in args.weasyprint.resolve().parent.rglob("*") if path.is_file()
        )
        if "paged" in args.fixtures:
            results["pagination"]["weasyprint"] = weasy_render(
                args.weasyprint.resolve(), "paged", WIDTHS[0], OUT / "weasyprint_paged_print.png"
            )
    if "paged" in args.fixtures and not args.skip_render:
        for engine in (e for e in args.engines if e in ("blitz", "litehtml")):
            png = OUT / f"{engine}_paged_print.png"
            results["pagination"][engine] = run_exe(engine, "paged", WIDTHS[0], "--print-media", "--out", str(png))
    path.write_text(json.dumps(results, indent=2))
    for key, value in results["edge"].items():
        print("edge", key, value)
    print(results["size"])


if __name__ == "__main__":
    main()
