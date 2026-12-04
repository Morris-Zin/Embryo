"""Visual comparison helpers for the desktop verification pack.

The heavy evidence path invokes ``desktop-frontend/tools/compare_screenshots.py`` so exact
pixel diagnostics, diff images and regional failure ratios come from the existing verifier.
The small stdlib SSIM implementation below is a fallback for environments without the
optional numpy/scipy stack used by that script; it is also what makes tiny offline fixtures
fast and deterministic.
"""

from __future__ import annotations

import importlib.util
import json
import math
import re
import subprocess
import sys
import tempfile
from contextlib import nullcontext
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from verify.packs.desktop.image import crop_rgb, png_dimensions, read_png_rgb, write_rgb_png

REPO_ROOT = Path(__file__).resolve().parents[4]
COMPARE_SCRIPT = REPO_ROOT / "desktop-frontend" / "tools" / "compare_screenshots.py"
FAST_COMPARE_SCRIPT = REPO_ROOT / "desktop-frontend" / "tools" / "oracle" / "ssim_compare.py"
CALIBRATION_PATH = Path(__file__).resolve().parent / "calibration" / "visual_ssim.json"
EMBEDDED_SSIM_MAX_PIXELS = 300_000
CROSS_RENDERER_TILE = 32
CROSS_RENDERER_COLOR_SCALE = 128.0
REFERENCE_MUTATIONS = ("shift-4px", "wrong-colour", "missing-element", "truncated-text", "swapped-columns")


@dataclass(frozen=True)
class VisualComparison:
	mean_ssim: float
	failed_pixel_ratio: float
	mean_absolute_channel_delta: float | None
	diff_image: str
	report_path: str
	failing_regions: tuple[str, ...]
	used_embedded_ssim: bool
	tool_error: str = ""
	cross_renderer_score: float | None = None
	old_mean_ssim: float | None = None


class VisualCalibration:
	"""Committed Slint-versus-Edge reference equivalence measurements."""

	def __init__(self, payload: dict[str, Any], path: Path = CALIBRATION_PATH) -> None:
		if payload.get("schemaVersion") != 2:
			raise ValueError("visual calibration schemaVersion must be 2")
		self.path = path
		self.blur_sigma = float(payload.get("blurSigma", 0))
		self.margin = float(payload.get("margin", 0))
		if not (0 < self.blur_sigma < 4 and 0 < self.margin < 0.2):
			raise ValueError("visual calibration blurSigma/margin are outside valid bounds")
		routes = payload.get("routes")
		if not isinstance(routes, dict):
			raise ValueError("visual calibration routes must be an object")
		self.routes = routes
		method = payload.get("method", {})
		self.latest_invoice = str(method.get("latestSalesInvoice", ""))

	@classmethod
	def load(cls, path: Path = CALIBRATION_PATH) -> VisualCalibration:
		try:
			payload = json.loads(path.read_text(encoding="utf-8"))
		except (OSError, json.JSONDecodeError) as exc:
			raise RuntimeError(f"cannot load visual SSIM calibration {path}: {exc}") from exc
		try:
			return cls(payload, path)
		except (TypeError, ValueError) as exc:
			raise RuntimeError(f"invalid visual SSIM calibration {path}: {exc}") from exc

	def threshold(self, route: str, width: int, height: int, theme: str) -> float:
		size = f"{width}x{height}"
		try:
			entry = self.routes[route][size][theme]
		except KeyError as exc:
			raise RuntimeError(f"no measured cross-renderer SSIM calibration for {route} {size} {theme}") from exc
		try:
			scores = entry["equivalentScores"]
			captures = entry["captureSha256"]
			mutations = entry["mutatedScores"]
			noise_floor = entry["noiseFloor"]
			threshold = entry["threshold"]
			valid = (
				len(scores) >= 3 and len(captures) == len(scores)
				and all(0 <= score <= 1 for score in scores)
				and all(len(pair) == 2 and pair[0] != pair[1]
					and all(re.fullmatch(r"[0-9a-f]{64}", digest) for digest in pair) for pair in captures)
				and 0 < threshold <= noise_floor == min(scores)
				and abs(noise_floor - self.margin - threshold) <= 0.000001
				and set(mutations) == set(REFERENCE_MUTATIONS)
				and all(0 <= score < threshold for score in mutations.values())
			)
		except (KeyError, TypeError, ValueError):
			valid = False
		if not valid:
			raise RuntimeError(f"inconsistent cross-renderer SSIM evidence for {route} {size} {theme}")
		return threshold


def _reflect(index: int, length: int) -> int:
	if length == 1:
		return 0
	while index < 0 or index >= length:
		if index < 0:
			index = -index - 1
		if index >= length:
			index = 2 * length - index - 1
	return index


def _luminance(width: int, height: int, pixels: bytes) -> list[float]:
	out = [0.0] * (width * height)
	for index in range(width * height):
		base = index * 3
		out[index] = (19595 * pixels[base] + 38470 * pixels[base + 1] + 7471 * pixels[base + 2] + 32768) >> 16
	return out


def _gaussian_kernel(sigma: float) -> tuple[float, ...]:
	if sigma <= 0:
		return (1.0,)
	radius = max(1, int(4.0 * sigma + 0.5))
	weights = [math.exp(-((offset * offset) / (2 * sigma * sigma))) for offset in range(-radius, radius + 1)]
	total = sum(weights)
	return tuple(weight / total for weight in weights)


def _convolve(values: list[float], width: int, height: int, kernel: tuple[float, ...], *, horizontal: bool) -> list[float]:
	radius = len(kernel) // 2
	out = [0.0] * (width * height)
	for y in range(height):
		for x in range(width):
			total = 0.0
			for offset, weight in enumerate(kernel):
				delta = offset - radius
				xx = _reflect(x + delta, width) if horizontal else x
				yy = y if horizontal else _reflect(y + delta, height)
				total += weight * values[yy * width + xx]
			out[y * width + x] = total
	return out


def _blur(values: list[float], width: int, height: int, sigma: float) -> list[float]:
	if sigma <= 0:
		return values
	kernel = _gaussian_kernel(sigma)
	return _convolve(_convolve(values, width, height, kernel, horizontal=True), width, height, kernel, horizontal=False)


def _uniform(values: list[float], width: int, height: int, window: int = 7) -> list[float]:
	kernel = (1.0 / window,) * window
	return _convolve(_convolve(values, width, height, kernel, horizontal=True), width, height, kernel, horizontal=False)


def _ssim_values(width: int, height: int, left_rgb: bytes, right_rgb: bytes, *, blur_sigma: float) -> list[float]:

	if len(left_rgb) != width * height * 3 or len(right_rgb) != width * height * 3:
		raise ValueError("SSIM input buffers do not match dimensions")
	if width * height > EMBEDDED_SSIM_MAX_PIXELS:
		raise RuntimeError(
			"embedded SSIM fallback is limited to small fixtures; oracle numpy/scipy comparison is required"
		)
	left = _blur(_luminance(width, height, left_rgb), width, height, blur_sigma)
	right = _blur(_luminance(width, height, right_rgb), width, height, blur_sigma)
	mean_left = _uniform(left, width, height)
	mean_right = _uniform(right, width, height)
	left_sq = [value * value for value in left]
	right_sq = [value * value for value in right]
	left_right = [left[index] * right[index] for index in range(width * height)]
	mean_left_sq = _uniform(left_sq, width, height)
	mean_right_sq = _uniform(right_sq, width, height)
	mean_left_right = _uniform(left_right, width, height)
	c1 = (0.01 * 255) ** 2
	c2 = (0.03 * 255) ** 2
	values = []
	for index in range(width * height):
		var_left = mean_left_sq[index] - mean_left[index] * mean_left[index]
		var_right = mean_right_sq[index] - mean_right[index] * mean_right[index]
		covariance = mean_left_right[index] - mean_left[index] * mean_right[index]
		numerator = (2 * mean_left[index] * mean_right[index] + c1) * (2 * covariance + c2)
		denominator = (mean_left[index] ** 2 + mean_right[index] ** 2 + c1) * (var_left + var_right + c2)
		values.append(numerator / denominator)
	return values


def mean_ssim(width: int, height: int, left_rgb: bytes, right_rgb: bytes, *, blur_sigma: float) -> float:
	"""Mean 7x7 windowed SSIM for small offline fixture captures."""
	return sum(_ssim_values(width, height, left_rgb, right_rgb, blur_sigma=blur_sigma)) / (width * height)


def _tile_starts(length: int, tile: int) -> tuple[int, ...]:
	return (*range(0, length - tile, CROSS_RENDERER_TILE // 2), length - tile)


def _embedded_cross_renderer(width: int, height: int, left: bytes, right: bytes, sigma: float) -> tuple[float, float]:
	structure = _ssim_values(width, height, left, right, blur_sigma=sigma)
	channels = [
		_blur([left[index] - right[index] for index in range(channel, len(left), 3)], width, height, sigma)
		for channel in range(3)
	]
	tile_width, tile_height = min(width, CROSS_RENDERER_TILE), min(height, CROSS_RENDERER_TILE)
	area = tile_width * tile_height
	score = 1.0
	for y in _tile_starts(height, tile_height):
		for x in _tile_starts(width, tile_width):
			rows = [(row * width + x, row * width + x + tile_width) for row in range(y, y + tile_height)]
			ssim, *colour = [sum(sum(values[start:end]) for start, end in rows) / area
				for values in (structure, *channels)]
			score = min(score, ssim, 1 - max(map(abs, colour)) / CROSS_RENDERER_COLOR_SCALE)
	return max(0.0, score), sum(structure) / (width * height)


def _crop_to_content(path: str, region: tuple[int, int, int, int] | None, output: Path) -> Path:
	if region is None:
		return Path(path)
	width, height = png_dimensions(path)
	if tuple(region) == (0, 0, width, height):
		return Path(path)
	if not (0 <= region[0] < region[2] <= width and 0 <= region[1] < region[3] <= height):
		raise ValueError("crop box is outside the image")
	if importlib.util.find_spec("PIL") is not None:
		from PIL import Image
		with Image.open(path) as image:
			image.crop(region).save(output)
	else:
		width, height, pixels = read_png_rgb(path)
		width, height, pixels = crop_rgb(width, height, pixels, region)
		write_rgb_png(output, width, height, pixels)
	return output


def _fast_compare_available() -> bool:
	return FAST_COMPARE_SCRIPT.exists() and all(
		importlib.util.find_spec(module) is not None for module in ("numpy", "scipy", "PIL")
	)


def _run_oracle_compare(reference: Path, native: Path, report: Path, blur_sigma: float, *, cross_renderer: bool) -> dict[str, Any]:
	fast_available = _fast_compare_available()
	if cross_renderer and not fast_available:
		raise RuntimeError("cross-renderer screenshot comparison requires Pillow, NumPy and SciPy")
	script = FAST_COMPARE_SCRIPT if fast_available else COMPARE_SCRIPT
	if not script.exists():
		raise RuntimeError(f"existing screenshot comparison tool is missing: {script}")
	command = [
		sys.executable,
		str(script),
		str(reference),
		str(native),
		"--report",
		str(report),
		"--min-mean-ssim",
		"0",
		"--blur-sigma",
		str(blur_sigma),
	]
	if cross_renderer:
		command.append("--cross-renderer")
	report.unlink(missing_ok=True)
	completed = subprocess.run(
		command,
		cwd=REPO_ROOT,
		stdin=subprocess.DEVNULL,
		capture_output=True,
		text=True,
		timeout=30,
		check=False,
	)
	if not report.exists():
		detail = (completed.stderr or completed.stdout).strip().splitlines()
		raise RuntimeError(f"compare_screenshots.py produced no report: {detail[-1] if detail else 'no output'}")
	try:
		return json.loads(report.read_text(encoding="utf-8"))
	except json.JSONDecodeError as exc:
		raise RuntimeError(f"compare_screenshots.py wrote malformed JSON: {exc}") from exc


def _region_boxes(report: dict[str, Any], width: int, height: int) -> tuple[str, ...]:
	regions = report.get("regionalFailedPixelRatio")
	if not isinstance(regions, dict):
		return ()
	ranked = sorted(
		((str(key), float(value)) for key, value in regions.items() if float(value) > 0),
		key=lambda item: (-item[1], item[0]),
	)
	boxes = []
	for key, ratio in ranked[:8]:
		try:
			gx_text, gy_text = key.split(",", 1)
			gx, gy = int(gx_text), int(gy_text)
		except (ValueError, AttributeError):
			continue
		left = gx * width // 8
		top = gy * height // 5
		right = (gx + 1) * width // 8
		bottom = (gy + 1) * height // 5
		boxes.append(f"{key} ratio={ratio:.6f} box=({left},{top})-({right},{bottom})")
	return tuple(boxes)


def compare_images(
	reference_path: str,
	native_path: str,
	*,
	reference_region: tuple[int, int, int, int] | None = None,
	native_region: tuple[int, int, int, int] | None = None,
	blur_sigma: float,
	cross_renderer: bool = False,
	use_oracle_tool: bool = True,
	evidence_dir: Path | None = None,
) -> VisualComparison:
	"""Compare two content-region screenshots and return SSIM plus failure regions."""

	location = nullcontext(evidence_dir) if evidence_dir else tempfile.TemporaryDirectory(prefix="desktop-visual-compare-")
	with location as directory:
		work = Path(directory)
		work.mkdir(parents=True, exist_ok=True)
		reference = _crop_to_content(reference_path, reference_region, work / "reference-crop.png")
		native = _crop_to_content(native_path, native_region, work / "native-crop.png")
		width, height = png_dimensions(reference)
		native_width, native_height = png_dimensions(native)
		if (width, height) != (native_width, native_height):
			raise RuntimeError(f"content screenshot dimensions differ: web {width}x{height}, native {native_width}x{native_height}")
		report: dict[str, Any] = {}
		report_path = work / "compare-report.json"
		if use_oracle_tool and (cross_renderer or width * height > EMBEDDED_SSIM_MAX_PIXELS):
			report = _run_oracle_compare(reference, native, report_path, blur_sigma, cross_renderer=cross_renderer)
		ssim_value = report.get("meanSsim") if isinstance(report.get("meanSsim"), (int, float)) else None
		embedded = ssim_value is None
		cross_evidence = report.get("crossRenderer", {})
		score = cross_evidence.get("score")
		if cross_renderer and use_oracle_tool and (not isinstance(score, (int, float)) or not 0 <= score <= 1):
			raise RuntimeError("oracle comparison omitted a valid cross-renderer score")
		if embedded:
			_width, _height, left_pixels = read_png_rgb(reference)
			_native_width, _native_height, right_pixels = read_png_rgb(native)
			if cross_renderer:
				score, ssim_value = _embedded_cross_renderer(width, height, left_pixels, right_pixels, blur_sigma)
			else:
				ssim_value = mean_ssim(width, height, left_pixels, right_pixels, blur_sigma=blur_sigma)
		failed_ratio = float(report.get("failedPixelRatio", 0.0)) if report else 0.0
		delta = report.get("meanAbsoluteChannelDelta") if isinstance(report.get("meanAbsoluteChannelDelta"), (int, float)) else None
		regions = _region_boxes(report, width, height) if report else ()
		if cross_evidence:
			regions = tuple(
				f"score={region['score']:.6f} SSIM={region['ssim']:.6f} colourDelta={region['colourDelta']:.3f} "
				f"box={tuple(region['box'][:2])}-{tuple(region['box'][2:])}"
				for region in cross_evidence["regions"] if region["score"] < 1
			)
		return VisualComparison(
			mean_ssim=float(ssim_value),
			failed_pixel_ratio=failed_ratio,
			mean_absolute_channel_delta=None if delta is None else float(delta),
			diff_image=str(report.get("diffImage", "")) if report else "",
			report_path=str(report_path) if report else "",
			failing_regions=regions,
			used_embedded_ssim=embedded,
			cross_renderer_score=score,
			old_mean_ssim=report.get("oldMeanSsim"),
			tool_error=str(report.get("perceptualError", report.get("error", ""))) if report else "",
		)
