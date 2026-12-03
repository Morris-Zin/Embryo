"""Blurred SSIM and local colour agreement for cross-renderer comparisons."""

from __future__ import annotations

import numpy as np
from scipy.ndimage import gaussian_filter, uniform_filter

TILE = 32
STRIDE = TILE // 2
# A persistent local channel difference of 128 levels exhausts the colour score.
# Average each channel before taking its magnitude to suppress text edge noise.
COLOR_SCALE = 128.0
OLD_SIGMA = 1.5


def ssim_map(left, right, sigma):
	left = np.asarray(left, dtype=np.float64)
	right = np.asarray(right, dtype=np.float64)
	if sigma:
		left = gaussian_filter(left, sigma)
		right = gaussian_filter(right, sigma)
	mean_left = uniform_filter(left, 7)
	mean_right = uniform_filter(right, 7)
	var_left = uniform_filter(left * left, 7) - mean_left**2
	var_right = uniform_filter(right * right, 7) - mean_right**2
	covariance = uniform_filter(left * right, 7) - mean_left * mean_right
	c1, c2 = (0.01 * 255) ** 2, (0.03 * 255) ** 2
	return ((2 * mean_left * mean_right + c1) * (2 * covariance + c2)) / (
		(mean_left**2 + mean_right**2 + c1) * (var_left + var_right + c2)
	)


def _starts(length, tile):
	last = length - tile
	return np.array([*range(0, last, STRIDE), last])


def _tile_means(image, ys, xs, height, width):
	# An integral image evaluates every overlapping tile, including the far edges.
	sums = np.pad(image, ((1, 0), (1, 0))).cumsum(axis=0).cumsum(axis=1)
	return (sums[np.ix_(ys + height, xs + width)] - sums[np.ix_(ys + height, xs)]
		- sums[np.ix_(ys, xs + width)] + sums[np.ix_(ys, xs)]) / (height * width)


def cross_renderer_metrics(reference, native, sigma, *, ssim=None):
	if ssim is None:
		ssim = ssim_map(reference.convert("L"), native.convert("L"), sigma)
	height, width = ssim.shape
	tile_height, tile_width = min(height, TILE), min(width, TILE)
	ys, xs = _starts(height, tile_height), _starts(width, tile_width)
	structure = _tile_means(ssim, ys, xs, tile_height, tile_width)
	rgb_delta = np.asarray(reference.convert("RGB"), dtype=np.float32) - np.asarray(native.convert("RGB"), dtype=np.float32)
	colour_delta = np.maximum.reduce([
		np.abs(_tile_means(gaussian_filter(channel, sigma), ys, xs, tile_height, tile_width))
		for channel in rgb_delta.transpose(2, 0, 1)
	])
	colour = np.clip(1 - colour_delta / COLOR_SCALE, 0, 1)
	scores = np.clip(np.minimum(structure, colour), 0, 1)
	order = np.argsort(scores.ravel(), kind="stable")[:8]
	regions = []
	for row, col in zip(*np.unravel_index(order, scores.shape), strict=True):
		x, y = int(xs[col]), int(ys[row])
		regions.append({
			"box": [x, y, x + tile_width, y + tile_height],
			"score": float(scores[row, col]),
			"ssim": float(structure[row, col]),
			"colourDelta": float(colour_delta[row, col]),
		})
	return {"score": float(scores.min()), "meanSsim": float(ssim.mean()), "regions": regions}
