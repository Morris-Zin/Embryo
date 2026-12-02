"""Pinned defective-world canaries for the desktop pack, one JSON file per canary."""

from __future__ import annotations

import json
from pathlib import Path

from verify.kernel.model import KernelError

_REQUIRED_KEYS = frozenset({"case_id", "law_ids", "world", "description"})


def canaries() -> list[dict]:
	entries = []
	seen = set()
	for path in sorted(Path(__file__).parent.glob("*.json")):
		try:
			data = json.loads(path.read_text(encoding="utf-8"))
		except (OSError, UnicodeError, json.JSONDecodeError) as exc:
			raise KernelError(f"invalid canary file {path.name}: {exc}") from exc
		if not isinstance(data, dict) or set(data) != _REQUIRED_KEYS:
			raise KernelError(f"canary {path.name} must have exactly {sorted(_REQUIRED_KEYS)}")
		for key in ("case_id", "world", "description"):
			if not isinstance(data[key], str) or not data[key].strip():
				raise KernelError(f"canary {path.name} needs a non-empty {key}")
		law_ids = data["law_ids"]
		if not isinstance(law_ids, list) or not law_ids or not all(isinstance(item, str) and item.strip() for item in law_ids):
			raise KernelError(f"canary {path.name} needs a non-empty list of law_ids")
		if data["case_id"] in seen:
			raise KernelError(f"duplicate canary case_id {data['case_id']}")
		seen.add(data["case_id"])
		entries.append({**data, "law_ids": tuple(law_ids)})
	if not entries:
		raise KernelError("desktop pack has no canaries")
	return entries
