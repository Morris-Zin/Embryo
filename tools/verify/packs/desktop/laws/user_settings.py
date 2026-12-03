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


def _canonical_json(value: Any, key: str) -> str:
	if key == "filters" and isinstance(value, list):
		# Frappe filter arguments are conjunctive. Its UI can reorder them
		# and serialize Select values as strings.
		return json.dumps(sorted(json.dumps(
			[row[0], row[1], str(row[2]).lower(), str(row[3]) if type(row[3]) is int else row[3]],
			sort_keys=True, separators=(",", ":"),
		) for row in value), separators=(",", ":"))
	return json.dumps(value, sort_keys=True, separators=(",", ":"), default=repr)


def _preferences(value: Any, label: str) -> dict[str, Any]:
	if not isinstance(value, dict):
		raise AssertionError(f"{label} user settings are not an object")
	missing = [key for key in PREFERENCE_KEYS if key not in value]
	if missing:
		raise AssertionError(f"{label} user settings omit {', '.join(missing)}")
	return {key: value[key] for key in PREFERENCE_KEYS}


def _compare_effective(ctx: LawContext, label: str, native: Any, web: Any) -> None:
	native = _preferences(native, f"{label} native")
	web = _preferences(web, f"{label} Desk")
	for key in PREFERENCE_KEYS:
		ctx.check_equal(
			_canonical_json(native[key], key), _canonical_json(web[key], key),
			f"{label}: native and Desk applied different {key}",
		)


def _check_direction(ctx: LawContext, direction: str, evidence: Any) -> None:
	ctx.check(isinstance(evidence, dict), f"{direction} evidence is not an object")
	expected = evidence.get("expected_write")
	saved = evidence.get("saved")
	for source, actual in (("stored", saved), ("writer", evidence.get("writer_observed"))):
		ctx.check(isinstance(expected, dict) and isinstance(actual, dict), f"{direction}: missing {source} preference evidence")
		for key in ("sort_by", "sort_order", "filters"):
			ctx.check(key in expected and key in actual, f"{direction}: missing {source} {key}")
			ctx.check_equal(
				_canonical_json(actual[key], key), _canonical_json(expected[key], key),
				f"{direction}: {source} did not contain the driven {key}",
			)
	writer, reader = evidence.get("writer_observed"), evidence.get("reader_observed")
	native, web = (writer, reader) if direction == "native_to_web" else (reader, writer)
	_compare_effective(ctx, direction, native, web)
	ctx.cover(f"settings:{direction}")
	for key in PREFERENCE_KEYS:
		ctx.cover(PREFERENCE_COVERAGE[key])


def user_settings_shared(ctx: LawContext) -> None:
	case = ctx.draw(strategies.user_settings_cases())
	probe = ctx.world.user_settings_probe(case)
	ctx.check("error" not in probe, probe.get("error", ""))
	ctx.check(probe.get("schema") == 2, "user settings probe schema is missing or unsupported")
	ctx.check(probe.get("doctype") == case["doctype"], "user settings probe used the wrong DocType")
	initial = probe.get("initial")
	ctx.check(isinstance(initial, dict), "user settings probe omitted the baseline list boot")
	_compare_effective(ctx, "baseline boot", initial.get("native_observed"), initial.get("web_observed"))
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
		description="list preferences persist across clients and both clients apply the same effective list state",
	)(user_settings_shared)
