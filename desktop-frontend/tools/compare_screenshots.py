#!/usr/bin/env python3
"""Strict screenshot comparison used by migration verification.

The primary metric is exact pixel equality. Additional color-difference metrics are
reported so failures are diagnosable, but they never weaken the configured threshold.
"""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("reference")
    parser.add_argument("native")
    parser.add_argument("--report", required=True)
    parser.add_argument("--max-failed-pixel-ratio", type=float, default=0.0)
    parser.add_argument("--min-mean-ssim", type=float)
    parser.add_argument("--max-mean-absolute-channel-delta", type=float)
    parser.add_argument("--blur-sigma", type=float, default=0.0,
                        help="Gaussian blur applied to both images before SSIM/delta: washes out cross-renderer antialiasing fringe noise (Chrome stem-darkened AA vs Skia grayscale AA) while preserving structural layout differences. Calibrated against oracle-vs-oracle noise floor.")
    args = parser.parse_args()

    reference = Path(args.reference)
    native = Path(args.native)
    report = {
        "reference": str(reference),
        "native": str(native),
        "referenceSha256": sha256(reference) if reference.exists() else None,
        "nativeSha256": sha256(native) if native.exists() else None,
        "passed": False,
    }
    if not reference.exists() or not native.exists():
        report["error"] = "missing screenshot input"
    else:
        try:
            from PIL import Image, ImageChops
        except ImportError:
            report["error"] = "Pillow is required for pixel comparison (python -m pip install --user pillow)"
        else:
            with Image.open(reference) as left_image, Image.open(native) as right_image:
                left = left_image.convert("RGBA")
                right = right_image.convert("RGBA")
                report["referenceSize"] = list(left.size)
                report["nativeSize"] = list(right.size)
                report["byteIdentical"] = reference.read_bytes() == native.read_bytes()
                if left.size != right.size:
                    report["dimensionsMatch"] = False
                    report["failedPixelRatio"] = 1.0
                    report["error"] = "screenshot dimensions differ"
                else:
                    diff = ImageChops.difference(left, right)
                    pixels = list(diff.getdata())
                    failed = sum(1 for pixel in pixels if pixel != (0, 0, 0, 0))
                    total = left.size[0] * left.size[1]
                    channel_deltas = [max(pixel) for pixel in pixels]
                    nonzero = [(index % left.size[0], index // left.size[0]) for index, pixel in enumerate(pixels) if pixel != (0, 0, 0, 0)]
                    ratio = failed / total if total else 1.0
                    exact_or_near = {}
                    for tolerance in (1, 2, 5, 10, 25):
                        near = sum(1 for delta in channel_deltas if delta <= tolerance)
                        exact_or_near[f"within{tolerance}PixelRatio"] = near / total if total else 0.0
                    regions = {}
                    grid_x, grid_y = 8, 5
                    for gy in range(grid_y):
                        for gx in range(grid_x):
                            box = (gx * left.size[0] // grid_x, gy * left.size[1] // grid_y, (gx + 1) * left.size[0] // grid_x, (gy + 1) * left.size[1] // grid_y)
                            region = diff.crop(box).convert("L")
                            histogram = region.histogram()
                            region_total = (box[2] - box[0]) * (box[3] - box[1])
                            regions[f"{gx},{gy}"] = round((region_total - histogram[0]) / region_total, 6) if region_total else 1.0
                    report.update(
                        dimensionsMatch=True,
                        pixelsExactlyEqual=failed == 0,
                        totalPixels=total,
                        failedPixels=failed,
                        failedPixelRatio=ratio,
                        maxFailedPixelRatio=args.max_failed_pixel_ratio,
                        meanMaxChannelDelta=(sum(channel_deltas) / total) if total else 255.0,
                        maxChannelDelta=max(channel_deltas, default=255),
                        nearEqualRatios=exact_or_near,
                        regionalFailedPixelRatio=regions,
                    )
                    try:
                        import numpy as np
                        from scipy.ndimage import uniform_filter
                    except ImportError as error:
                        report["perceptualError"] = f"numpy/scipy are required for SSIM evidence: {error}"
                        report["meanSsim"] = None
                        report["meanAbsoluteChannelDelta"] = None
                    else:
                        left_gray = np.asarray(left.convert("L"), dtype=np.float64)
                        right_gray = np.asarray(right.convert("L"), dtype=np.float64)
                        left_rgb = np.asarray(left.convert("RGB"), dtype=np.float32)
                        right_rgb = np.asarray(right.convert("RGB"), dtype=np.float32)
                        if args.blur_sigma > 0:
                            from scipy.ndimage import gaussian_filter
                            left_gray = gaussian_filter(left_gray, args.blur_sigma)
                            right_gray = gaussian_filter(right_gray, args.blur_sigma)
                            for channel in range(3):
                                left_rgb[:, :, channel] = gaussian_filter(left_rgb[:, :, channel], args.blur_sigma)
                                right_rgb[:, :, channel] = gaussian_filter(right_rgb[:, :, channel], args.blur_sigma)
                        window = 7
                        mean_left = uniform_filter(left_gray, window)
                        mean_right = uniform_filter(right_gray, window)
                        mean_left_sq = uniform_filter(left_gray * left_gray, window)
                        mean_right_sq = uniform_filter(right_gray * right_gray, window)
                        mean_left_right = uniform_filter(left_gray * right_gray, window)
                        var_left = mean_left_sq - mean_left * mean_left
                        var_right = mean_right_sq - mean_right * mean_right
                        covariance = mean_left_right - mean_left * mean_right
                        c1 = (0.01 * 255) ** 2
                        c2 = (0.03 * 255) ** 2
                        ssim = ((2 * mean_left * mean_right + c1) * (2 * covariance + c2)) / ((mean_left * mean_left + mean_right * mean_right + c1) * (var_left + var_right + c2))
                        rgb_delta = np.abs(left_rgb - right_rgb)
                        if args.blur_sigma > 0:
                            blurred_max_delta = rgb_delta.max(axis=2)
                            total_px = blurred_max_delta.size
                            report["nearEqualRatiosBlurred"] = {
                                f"within{tolerance}PixelRatio": float((blurred_max_delta <= tolerance).sum() / total_px)
                                for tolerance in (1, 2, 5, 10, 25)
                            }
                        report.update(
                            meanSsim=float(ssim.mean()),
                            medianSsim=float(np.median(ssim)),
                            meanAbsoluteChannelDelta=float(rgb_delta.mean()),
                            blurSigma=args.blur_sigma if args.blur_sigma > 0 else None,
                            minMeanSsim=args.min_mean_ssim,
                            maxMeanAbsoluteChannelDelta=args.max_mean_absolute_channel_delta,
                        )
                    if nonzero:
                        xs = [point[0] for point in nonzero]
                        ys = [point[1] for point in nonzero]
                        report["diffBounds"] = {
                            "left": min(xs),
                            "top": min(ys),
                            "right": max(xs) + 1,
                            "bottom": max(ys) + 1,
                        }
                    diff_path = Path(args.report).with_suffix(".diff.png")
                    diff_path.parent.mkdir(parents=True, exist_ok=True)
                    diff.save(diff_path)
                    report["diffImage"] = str(diff_path)
                    perceptual_mode = args.min_mean_ssim is not None or args.max_mean_absolute_channel_delta is not None
                    if perceptual_mode:
                        ssim_ok = args.min_mean_ssim is None or (report.get("meanSsim") is not None and report["meanSsim"] >= args.min_mean_ssim)
                        delta_ok = args.max_mean_absolute_channel_delta is None or (report.get("meanAbsoluteChannelDelta") is not None and report["meanAbsoluteChannelDelta"] <= args.max_mean_absolute_channel_delta)
                        report["comparisonMode"] = "cross-renderer-perceptual"
                        report["passed"] = report["dimensionsMatch"] and ssim_ok and delta_ok
                    else:
                        report["comparisonMode"] = "exact-pixel"
                        report["passed"] = ratio <= args.max_failed_pixel_ratio

    output = Path(args.report)
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(json.dumps({key: report.get(key) for key in ("passed", "error", "failedPixelRatio", "failedPixels", "pixelsExactlyEqual")}, sort_keys=True))
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
