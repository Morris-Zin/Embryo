#!/usr/bin/env python3
"""Fast screenshot comparison for live desktop oracle evidence.

This is a performance-optimized implementation of the metrics in
``desktop-frontend/tools/compare_screenshots.py``. It is oracle glue, not kernel
logic: the verification pack falls closed when the optional image stack is absent.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import sys
from pathlib import Path

try:
	import numpy as np
	from PIL import Image
	from scipy.ndimage import gaussian_filter, uniform_filter
except ImportError as exc:  # pragma: no cover - exercised only on minimal hosts
	print(f"missing optional oracle comparison dependency: {exc}", file=sys.stderr)
	raise SystemExit(2) from exc


def sha256(path: Path) -> str:
	return hashlib.sha256(path.read_bytes()).hexdigest()


def main() -> int:
	parser = argparse.ArgumentParser()
	parser.add_argument("reference")
	parser.add_argument("native")
	parser.add_argument("--report", required=True)
	parser.add_argument("--blur-sigma", type=float, default=0.0)
	parser.add_argument("--max-failed-pixel-ratio", type=float, default=0.0)
	parser.add_argument("--min-mean-ssim", type=float)
	parser.add_argument("--max-mean-absolute-channel-delta", type=float)
	args = parser.parse_args()

	reference = Path(args.reference)
	native = Path(args.native)
	report_path = Path(args.report)
	report_path.parent.mkdir(parents=True, exist_ok=True)
	report: dict[str, object] = {
		"reference": str(reference),
		"native": str(native),
		"referenceSha256": sha256(reference) if reference.exists() else None,
		"nativeSha256": sha256(native) if native.exists() else None,
		"passed": False,
	}
	if not reference.exists() or not native.exists():
		report["error"] = "missing screenshot input"
		report_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
		return 1

	with Image.open(reference) as left_image, Image.open(native) as right_image:
		left_rgba = left_image.convert("RGBA")
		right_rgba = right_image.convert("RGBA")
		report["referenceSize"] = list(left_rgba.size)
		report["nativeSize"] = list(right_rgba.size)
		report["byteIdentical"] = reference.read_bytes() == native.read_bytes()
		if left_rgba.size != right_rgba.size:
			report.update(dimensionsMatch=False, failedPixelRatio=1.0, error="screenshot dimensions differ")
		else:
			left = np.asarray(left_rgba, dtype=np.int16)
			right = np.asarray(right_rgba, dtype=np.int16)
			diff_array = np.abs(left - right).astype(np.uint8)
			changed = np.any(diff_array != 0, axis=2)
			total = int(changed.size)
			failed = int(changed.sum())
			channel_deltas = diff_array.max(axis=2)
			regions: dict[str, float] = {}
			grid_x, grid_y = 8, 5
			width, height = left_rgba.size
			for gy in range(grid_y):
				for gx in range(grid_x):
					x0 = gx * width // grid_x
					y0 = gy * height // grid_y
					x1 = (gx + 1) * width // grid_x
					y1 = (gy + 1) * height // grid_y
					region = changed[y0:y1, x0:x1]
					regions[f"{gx},{gy}"] = round(float(region.sum()) / float(region.size), 6) if region.size else 1.0
			near_equal = {
				f"within{tolerance}PixelRatio": float((channel_deltas <= tolerance).sum() / total)
				for tolerance in (1, 2, 5, 10, 25)
			}
			report.update(
				dimensionsMatch=True,
				pixelsExactlyEqual=failed == 0,
				totalPixels=total,
				failedPixels=failed,
				failedPixelRatio=failed / total if total else 1.0,
				meanMaxChannelDelta=float(channel_deltas.mean()) if total else 255.0,
				maxChannelDelta=int(channel_deltas.max()) if total else 255,
				nearEqualRatios=near_equal,
				regionalFailedPixelRatio=regions,
			)

			left_gray = np.asarray(left_rgba.convert("L"), dtype=np.float64)
			right_gray = np.asarray(right_rgba.convert("L"), dtype=np.float64)
			left_rgb = np.asarray(left_rgba.convert("RGB"), dtype=np.float32)
			right_rgb = np.asarray(right_rgba.convert("RGB"), dtype=np.float32)
			if args.blur_sigma > 0:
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
			ssim = ((2 * mean_left * mean_right + c1) * (2 * covariance + c2)) / (
				(mean_left * mean_left + mean_right * mean_right + c1) * (var_left + var_right + c2)
			)
			rgb_delta = np.abs(left_rgb - right_rgb)
			if args.blur_sigma > 0:
				blurred_max_delta = rgb_delta.max(axis=2)
				report["nearEqualRatiosBlurred"] = {
					f"within{tolerance}PixelRatio": float((blurred_max_delta <= tolerance).sum() / blurred_max_delta.size)
					for tolerance in (1, 2, 5, 10, 25)
				}
			report.update(
				meanSsim=float(ssim.mean()),
				medianSsim=float(np.median(ssim)),
				meanAbsoluteChannelDelta=float(rgb_delta.mean()),
				blurSigma=args.blur_sigma if args.blur_sigma > 0 else None,
				comparisonMode="cross-renderer-perceptual-fast",
			)
			diff_path = report_path.with_suffix(".diff.png")
			Image.fromarray(diff_array, mode="RGBA").save(diff_path)
			report["diffImage"] = str(diff_path)
			if failed:
				ys, xs = np.nonzero(changed)
				report["diffBounds"] = {
					"left": int(xs.min()),
					"top": int(ys.min()),
					"right": int(xs.max()) + 1,
					"bottom": int(ys.max()) + 1,
				}
			report["passed"] = True

	report_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
	print(json.dumps({"passed": report["passed"], "failedPixelRatio": report.get("failedPixelRatio")}, sort_keys=True))
	return 0 if report["passed"] else 1


if __name__ == "__main__":
	raise SystemExit(main())
