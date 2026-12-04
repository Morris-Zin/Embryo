"""Small stdlib PNG reader/writer used by offline desktop-pack fixtures.

Live browser/native evidence is still compared through the existing desktop tooling;
these helpers only remove the need for Pillow in fast kernel tests and provide a
fail-closed portable fallback for cropping and simple SSIM checks.
"""

from __future__ import annotations

import binascii
import struct
import zlib
from pathlib import Path

PNG_SIGNATURE = b"\x89PNG\r\n\x1a\n"


def png_dimensions(path: str | Path) -> tuple[int, int]:
	"""Read PNG dimensions from the IHDR header without decoding pixels."""

	with Path(path).open("rb") as stream:
		data = stream.read(24)
	if len(data) < 24 or not data.startswith(PNG_SIGNATURE) or data[12:16] != b"IHDR":
		raise ValueError(f"{path} is not a PNG")
	width, height = struct.unpack(">II", data[16:24])
	return width, height


def _chunk(kind: bytes, payload: bytes) -> bytes:
	checksum = binascii.crc32(kind + payload) & 0xFFFFFFFF
	return struct.pack(">I", len(payload)) + kind + payload + struct.pack(">I", checksum)


def write_rgb_png(path: str | Path, width: int, height: int, pixels: bytes | bytearray | memoryview) -> None:
	"""Write an 8-bit RGB PNG. ``pixels`` must be row-major RGB bytes."""

	if width <= 0 or height <= 0:
		raise ValueError("PNG dimensions must be positive")
	data = bytes(pixels)
	if len(data) != width * height * 3:
		raise ValueError("RGB pixel buffer size does not match dimensions")
	raw = b"".join(b"\x00" + data[y * width * 3 : (y + 1) * width * 3] for y in range(height))
	payload = PNG_SIGNATURE
	payload += _chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
	payload += _chunk(b"IDAT", zlib.compress(raw, 6))
	payload += _chunk(b"IEND", b"")
	Path(path).parent.mkdir(parents=True, exist_ok=True)
	Path(path).write_bytes(payload)


def _paeth(left: int, up: int, up_left: int) -> int:
	estimate = left + up - up_left
	dleft = abs(estimate - left)
	dup = abs(estimate - up)
	dup_left = abs(estimate - up_left)
	if dleft <= dup and dleft <= dup_left:
		return left
	if dup <= dup_left:
		return up
	return up_left


def read_png_rgb(path: str | Path) -> tuple[int, int, bytes]:
	"""Read a non-interlaced 8-bit grayscale/RGB/RGBA PNG as RGB bytes.

	The screenshots produced by Playwright and Slint are ordinary non-interlaced PNGs.
	Anything outside that shape is rejected explicitly rather than silently misread.
	"""

	data = Path(path).read_bytes()
	if not data.startswith(PNG_SIGNATURE):
		raise ValueError(f"{path} is not a PNG")
	offset = len(PNG_SIGNATURE)
	width = height = 0
	bit_depth = color_type = interlace = None
	compressed = bytearray()
	while offset + 8 <= len(data):
		length = struct.unpack(">I", data[offset : offset + 4])[0]
		kind = data[offset + 4 : offset + 8]
		payload = data[offset + 8 : offset + 8 + length]
		crc_expected = struct.unpack(">I", data[offset + 8 + length : offset + 12 + length])[0]
		if binascii.crc32(kind + payload) & 0xFFFFFFFF != crc_expected:
			raise ValueError(f"{path} has a corrupt PNG chunk")
		offset += 12 + length
		if kind == b"IHDR":
			width, height, bit_depth, color_type, _compression, _filter, interlace = struct.unpack(
				">IIBBBBB", payload
			)
		elif kind == b"IDAT":
			compressed.extend(payload)
		elif kind == b"IEND":
			break
	if not width or not height or bit_depth != 8 or color_type not in (0, 2, 6) or interlace != 0:
		raise ValueError(f"{path} is not a supported non-interlaced 8-bit PNG")
	channels = {0: 1, 2: 3, 6: 4}[color_type]
	stride = width * channels
	raw = zlib.decompress(bytes(compressed))
	expected = (stride + 1) * height
	if len(raw) != expected:
		raise ValueError(f"{path} PNG pixel data has the wrong length")
	out = bytearray(width * height * 3)
	previous = bytearray(stride)
	position = 0
	for y in range(height):
		filter_type = raw[position]
		position += 1
		row = bytearray(raw[position : position + stride])
		position += stride
		for x in range(stride):
			left = row[x - channels] if x >= channels else 0
			up = previous[x]
			up_left = previous[x - channels] if x >= channels else 0
			if filter_type == 0:
				value = row[x]
			elif filter_type == 1:
				value = row[x] + left
			elif filter_type == 2:
				value = row[x] + up
			elif filter_type == 3:
				value = row[x] + ((left + up) // 2)
			elif filter_type == 4:
				value = row[x] + _paeth(left, up, up_left)
			else:
				raise ValueError(f"{path} uses unknown PNG filter {filter_type}")
			row[x] = value & 0xFF
		for x in range(width):
			source = x * channels
			target = (y * width + x) * 3
			if channels == 1:
				out[target : target + 3] = row[source : source + 1] * 3
			else:
				out[target : target + 3] = row[source : source + 3]
		previous = row
	return width, height, bytes(out)


def crop_rgb(width: int, height: int, pixels: bytes, box: tuple[int, int, int, int]) -> tuple[int, int, bytes]:
	left, top, right, bottom = box
	if not (0 <= left < right <= width and 0 <= top < bottom <= height):
		raise ValueError("crop box is outside the image")
	out_width = right - left
	out_height = bottom - top
	out = bytearray(out_width * out_height * 3)
	for y in range(out_height):
		source = ((top + y) * width + left) * 3
		target = y * out_width * 3
		out[target : target + out_width * 3] = pixels[source : source + out_width * 3]
	return out_width, out_height, bytes(out)
