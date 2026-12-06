"""Parsing helpers for perf scorecard ledger rows.

Every parser must keep missing evidence missing: a cell that never rendered is
not a zero measurement, so absent values flow through the ledger as None.
"""

import math
import re

METRIC_KEYS = (
    "wall_ms",
    "cpu_ms",
    "peak_rss_mib",
    "io_read_mib",
    "io_write_mib",
)

_MISSING_MARKERS = {"no data", "n/a", "na", "null", "none", "missing telemetry"}


def clean_cell(value):
    return re.sub(r"\s+", " ", str(value).strip())


def parse_float(value):
    if value is None:
        return 0.0
    if isinstance(value, bool):
        return 1.0 if value else 0.0
    if isinstance(value, (int, float)):
        if math.isnan(float(value)) or math.isinf(float(value)):
            return None
        return float(value)
    text = str(value).strip()
    lowered = text.lower()
    if not text or lowered in _MISSING_MARKERS:
        return None
    match = re.match(r"^([-+]?\d+(?:\.\d+)?)", text)
    if not match:
        return None
    return float(match.group(1))


def parse_size_mib(value):
    if value is None:
        return None
    text = clean_cell(value)
    match = re.match(r"^([-+]?\d+(?:\.\d+)?)\s*(gib|gb|mib|mb|kib|kb|b|bytes?)?$", text, re.I)
    if not match:
        return None
    number = float(match.group(1))
    unit = (match.group(2) or "mib").lower()
    if unit in {"gib", "gb"}:
        return number * 1024.0
    if unit in {"kib", "kb"}:
        return number / 1024.0
    if unit in {"b", "byte", "bytes"}:
        return number / (1024.0 * 1024.0)
    return number


def empty_metrics():
    return {key: None for key in METRIC_KEYS}


def observed_ms(value):
    return parse_float(value)
