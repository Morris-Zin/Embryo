"""Compare matching header states using the desktop screenshot verifier."""

import json
import os
from pathlib import Path
import subprocess
import sys


COMPARATOR = Path(__file__).resolve().parents[1] / "tools" / "compare_screenshots.py"
HEADER_SIZE = (900, 56)


def capture_header(driver, directory, stem):
    from PIL import Image

    full = directory / f"{stem}.png"
    crop = directory / f"{stem}-header.png"
    box = tuple(round(value) for value in driver.header(full))
    with Image.open(full) as image:
        left, top, right, bottom = box
        if not (0 <= left < right <= image.width and 0 <= top < bottom <= image.height):
            raise ValueError(f"Header bounds {box} outside screenshot {image.size}")
        image.crop(box).resize(HEADER_SIZE, Image.Resampling.LANCZOS).save(crop)
    return {"crop": str(crop), "screenshot": str(full), "bounds": box}


def compare(reference, candidate, directory, stem, threshold):
    report = directory / f"{stem}.json"
    result = subprocess.run([
        sys.executable, str(COMPARATOR), reference["crop"], candidate["crop"],
        "--min-mean-ssim", str(threshold), "--blur-sigma", "0.8", "--report", str(report),
    ], capture_output=True, text=True, encoding="utf-8", timeout=30,
        env={**os.environ, "OPENBLAS_NUM_THREADS": "1"})
    if result.returncode not in (0, 1) or not report.is_file():
        detail = result.stderr.strip().splitlines()
        raise RuntimeError(f"Desktop screenshot verifier failed: {detail[-1] if detail else result.returncode}")
    metrics = json.loads(report.read_text(encoding="utf-8"))
    if metrics.get("meanSsim") is None:
        raise RuntimeError(metrics.get("perceptualError") or metrics.get("error") or "Missing SSIM")
    return {**metrics, "report": str(report), "cropBounds": candidate["bounds"]}
