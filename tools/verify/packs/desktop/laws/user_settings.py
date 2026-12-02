"""List view preferences are shared between native and web Desk through ``__UserSettings``."""

from __future__ import annotations

import json
from typing import Any

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind, Tier
from verify.kernel.registry import Registry
from verify.packs.desktop import strategies

PREFERENCE_KEYS = ("sort_by", "sort_order", "filters", "fields", "page_length")
PREFERENCE_COVERAGE = {
	"sort_by": "settings:sort",
	"sort_order": "settings:sort",
	"filters": "settings:filters",
	"fields": "settings:columns",
	"page_length": "settings:page_length",
}
DIRECTIONS = ("native_to_web", "web_to_native")
REQUIRED_CLASSES = frozenset(
	{
		"settings:native_to_web",
		"settings:web_to_native",
		"settings:sort",
		"settings:filters",
		"settings:columns",
		"settings:page_length",
		"settings:restore",
	}
)


def _canonical_json(value: Any) -> str:
	return json.dumps(value, sort_keys=True, separators=(",", ":"), default=repr)


def _preferences(value: Any, label: str) -> dict[str, Any]:
	if not isinstance(value, dict):
		raise AssertionError(f"{label} user settings are not an object")
	missing = [key for key in PREFERENCE_KEYS if key not in value]
	if missing:
		raise AssertionError(f"{label} user settings omit {', '.join(missing)}")
	return {key: value[key] for key in PREFERENCE_KEYS}


def _check_direction(ctx: LawContext, direction: str, evidence: Any) -> None:
	ctx.check(isinstance(evidence, dict), f"{direction} evidence is not an object")
	expected = _preferences(evidence.get("expected"), f"{direction} expected")
	sources = {
		"native_to_web": (("native_saved", "native saved"), ("web_observed", "web observed")),
		"web_to_native": (("web_saved", "web saved"), ("native_observed", "native observed")),
	}[direction]
	for key, label in sources:
		actual = _preferences(evidence.get(key), f"{direction} {label}")
		ctx.check_equal(
			_canonical_json(actual),
			_canonical_json(expected),
			f"{direction}: {label} list preferences differ from the driven settings",
		)
	operations = evidence.get("ui_operations")
	ctx.check(isinstance(operations, dict), f"{direction} did not report UI-driven preference operations")
	for operation in ("sort", "filters", "columns", "page_length"):
		ctx.check(operations.get(operation) is True, f"{direction} did not drive the {operation} preference through the UI")
	ctx.cover(f"settings:{direction}")
	for key in PREFERENCE_KEYS:
		ctx.cover(PREFERENCE_COVERAGE[key])


def user_settings_shared(ctx: LawContext) -> None:
	case = ctx.draw(strategies.user_settings_cases())
	probe = ctx.world.user_settings_probe(case)
	ctx.check("error" not in probe, probe.get("error", ""))
	ctx.check(probe.get("schema") == 1, "user settings probe schema is missing or unsupported")
	ctx.check(probe.get("doctype") == case["doctype"], "user settings probe used the wrong DocType")
	directions = probe.get("directions")
	ctx.check(isinstance(directions, dict), "user settings probe omitted direction evidence")
	for direction in DIRECTIONS:
		_check_direction(ctx, direction, directions.get(direction))
	restore = probe.get("restore")
	ctx.check(isinstance(restore, dict), "user settings probe omitted restore evidence")
	ctx.check(restore.get("restored_exactly") is True, "user settings probe did not restore the original settings exactly")
	ctx.cover("settings:restore")


def register(registry: Registry) -> None:
	registry.law(
		"desktop.user_settings_shared",
		LawKind.DIFFERENTIAL,
		world="desktop.live",
		tiers={Tier.PR, Tier.NIGHTLY},
		required_classes=REQUIRED_CLASSES,
		needs_bench=True,
		live=True,
		description="list sort, filters, columns and page length round-trip both ways through shared __UserSettings",
	)(user_settings_shared)
