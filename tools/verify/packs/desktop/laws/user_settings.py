"""List view preferences are shared between native and web Desk through ``__UserSettings``."""

from __future__ import annotations

import json
from typing import Any

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind, Tier
from verify.kernel.registry import Registry
from verify.packs.desktop import strategies

PREFERENCE_KEYS = {
	"settings:sort": ("sort_by", "sort_order"),
	"settings:filters": ("filters",),
	"settings:columns": ("fields",),
	"settings:page_length": ("page_length",),
}
DIRECTIONS = ("native_to_web", "web_to_native")
REQUIRED_CLASSES = frozenset(
	{
		"settings:native_to_web",
		"settings:web_to_native",
		*PREFERENCE_KEYS,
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
	missing = [key for keys in PREFERENCE_KEYS.values() for key in keys if key not in value]
	if missing:
		raise AssertionError(f"{label} user settings omit {', '.join(missing)}")
	return value


def _compare_effective(ctx: LawContext, label: str, native: Any, web: Any) -> None:
	native = _preferences(native, f"{label} native")
	web = _preferences(web, f"{label} Desk")
	for keys in PREFERENCE_KEYS.values():
		for key in keys:
			ctx.check_equal(
				_canonical_json(native[key], key), _canonical_json(web[key], key),
				f"{label}: native and Desk applied different {key}",
			)


def _check_direction(ctx: LawContext, direction: str, evidence: Any, before_observed: dict) -> set[str]:
	ctx.check(isinstance(evidence, dict), f"{direction} evidence is not an object")
	expected = evidence.get("expected_write")
	before_saved = evidence.get("before_saved")
	saved = evidence.get("saved")
	writer, reader = evidence.get("writer_observed"), evidence.get("reader_observed")
	ctx.check(
		all(isinstance(value, dict) for value in (expected, before_saved, saved)),
		f"{direction}: missing pre-edit, expected or stored preferences",
	)
	native, web = (writer, reader) if direction == "native_to_web" else (reader, writer)
	_compare_effective(ctx, direction, native, web)
	covered = set()
	for preference, keys in PREFERENCE_KEYS.items():
		if preference in {"settings:columns", "settings:page_length"} and not any(key in expected for key in keys):
			# Keep the obligation required. This direction offers no edit for it.
			continue
		ctx.check(all(key in expected for key in keys), f"{direction}: incomplete edit for {preference}")
		effective = expected
		if preference == "settings:columns":
			# Storage carries field identifiers. The list observations carry rendered labels.
			headings = evidence.get("expected_headings")
			ctx.check(isinstance(headings, list) and bool(headings), f"{direction}: missing expected column headings")
			effective = {"fields": headings}
		for source, actual, target in (
			("stored", saved, expected),
			("writer", writer, effective),
			("reader", reader, effective),
		):
			for key in keys:
				ctx.check(
					key in actual and _canonical_json(actual[key], key) == _canonical_json(target[key], key),
					f"{direction}: {source} did not contain the driven {key}",
				)
		for source, before, target in (("stored", before_saved, expected), ("writer", before_observed, effective)):
			ctx.check(
				any(_canonical_json(before.get(key), key) != _canonical_json(target[key], key) for key in keys),
				f"{direction}: {source} {preference} already matched before the edit",
			)
		covered.add(preference)
	ctx.cover(f"settings:{direction}")
	return covered


def user_settings_shared(ctx: LawContext) -> None:
	case = ctx.draw(strategies.user_settings_cases())
	probe = ctx.world.user_settings_probe(case)
	ctx.check("error" not in probe, probe.get("error", ""))
	ctx.check(probe.get("schema") == 3, "user settings probe schema is missing or unsupported")
	ctx.check(probe.get("doctype") == case["doctype"], "user settings probe used the wrong DocType")
	initial = probe.get("initial")
	ctx.check(isinstance(initial, dict), "user settings probe omitted the baseline list boot")
	_compare_effective(ctx, "baseline boot", initial.get("native_observed"), initial.get("web_observed"))
	directions = probe.get("directions")
	ctx.check(isinstance(directions, dict), "user settings probe omitted direction evidence")
	native_to_web = _check_direction(ctx, DIRECTIONS[0], directions.get(DIRECTIONS[0]), initial["native_observed"])
	web_to_native = _check_direction(
		ctx, DIRECTIONS[1], directions.get(DIRECTIONS[1]), directions[DIRECTIONS[0]]["reader_observed"],
	)
	for preference in native_to_web & web_to_native:
		ctx.cover(preference)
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
