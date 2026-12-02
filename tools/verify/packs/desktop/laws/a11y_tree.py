"""Native interactive elements expose role and label, and Tab reaches every action."""

from __future__ import annotations

import importlib.util
import sys
from pathlib import Path
from typing import Any

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind, Tier
from verify.kernel.registry import Registry
from verify.packs.desktop import strategies

REQUIRED_CLASSES = frozenset({"a11y:control_identity", "a11y:role_label", "a11y:tab_order"})
INTERACTIVE_ROLES = frozenset(
	{"button", "checkbox", "combobox", "listitem", "radiobutton", "slider", "spinbox", "switch", "tab", "textinput"}
)
_VERIFY_MODULE = None


def _desktop_verify():
	global _VERIFY_MODULE
	if _VERIFY_MODULE is None:
		root = Path(__file__).resolve().parents[5]
		path = root / "desktop-frontend" / "tools" / "verify.py"
		loader = importlib.util.spec_from_file_location("khitmee_desktop_verify", path)
		if loader is None or loader.loader is None:
			raise RuntimeError(f"cannot load desktop control comparison from {path}")
		module = importlib.util.module_from_spec(loader)
		sys.modules.setdefault(loader.name, module)
		loader.loader.exec_module(module)
		_VERIFY_MODULE = module
	return _VERIFY_MODULE


def _size_positive(element: dict[str, Any]) -> bool:
	size = element.get("size") or {}
	return bool(size.get("width")) and bool(size.get("height")) and element.get("computedOpacity", 1) != 0


def _raw_interactive(native_tree: dict[str, Any], verify) -> list[dict[str, str]]:
	interactive = []
	for element in native_tree.get("elements", []) if isinstance(native_tree, dict) else []:
		if not isinstance(element, dict) or not _size_positive(element):
			continue
		role = verify.canonical_role(str(element.get("accessibleRole") or element.get("role") or ""))
		type_names = " ".join(
			str(entry.get("typeName", "")) if isinstance(entry, dict) else str(entry)
			for entry in element.get("typeNamesAndIds", ())
		).lower()
		custom_interactive = role in {"", "unknown"} and any(
			token in type_names for token in ("button", "checkbox", "combobox", "input", "select", "tab")
		)
		if role in INTERACTIVE_ROLES or custom_interactive:
			label = verify.norm_text(element.get("accessibleLabel") or element.get("accessibleValue") or element.get("accessiblePlaceholder"))
			interactive.append(
				{
					"role": role or "unknown",
					"label": label,
					"enabled": "false" if element.get("accessibleEnabled") is False else "true",
					"type": type_names,
				}
			)
	return interactive


def _control_keys(rows: dict[str, dict[str, Any]]) -> frozenset[str]:
	return frozenset(
		key
		for key, row in rows.items()
		if row.get("role") in INTERACTIVE_ROLES and not row.get("disabled")
	)


def a11y_tree(ctx: LawContext) -> None:
	case = ctx.draw(strategies.a11y_cases())
	probe = ctx.world.a11y_probe(case)
	ctx.check("error" not in probe, probe.get("error", ""))
	ctx.check(probe.get("schema") == 1, "a11y probe schema is missing or unsupported")
	ctx.check(probe.get("route") == case["route"], "a11y probe used the wrong route")
	verify = _desktop_verify()
	web_dom = probe.get("web_dom")
	native_tree = probe.get("native_tree")
	ctx.check(isinstance(web_dom, dict), "a11y probe omitted the web DOM controls")
	ctx.check(isinstance(native_tree, dict), "a11y probe omitted the native element tree")
	structure = verify.compare_structure(web_dom, native_tree, 1000000.0)
	ctx.check(not structure["missingControls"], f"web interactive controls missing in native: {structure['missingControls']}")
	ctx.check(not structure["unexpectedControls"], f"native interactive controls absent from web oracle: {structure['unexpectedControls']}")
	ctx.cover("a11y:control_identity")

	native_rows = verify.native_controls(native_tree)
	raw_interactive = _raw_interactive(native_tree, verify)
	ctx.check(bool(raw_interactive), "native tree exposed no interactive elements")
	unlabeled = [row for row in raw_interactive if row["enabled"] == "true" and (row["role"] in {"", "unknown"} or not row["label"])]
	ctx.check(not unlabeled, f"interactive native elements without an accessible role and label: {unlabeled[:4]}")
	ctx.cover("a11y:role_label")

	tab_order = probe.get("tab_order")
	ctx.check(isinstance(tab_order, dict), "a11y probe omitted keyboard Tab order evidence")
	ctx.check(tab_order.get("method") == "slint-tab-focus-transitions", "a11y Tab order evidence uses an unsupported method")
	reachable = tab_order.get("reachable")
	ctx.check(isinstance(reachable, list) and all(isinstance(key, str) and key for key in reachable), "a11y Tab order did not report reachable controls")
	expected = _control_keys(native_rows)
	missing = sorted(expected - frozenset(reachable))
	ctx.check(not missing, f"interactive controls not reached by keyboard Tab order: {missing}")
	steps = tab_order.get("steps")
	ctx.check(isinstance(steps, list), "a11y Tab order omitted step evidence")
	transitions = sum(1 for step in steps if isinstance(step, dict) and step.get("focus_transition") is True)
	ctx.check(transitions >= len(expected), f"only {transitions} focus transitions for {len(expected)} interactive controls")
	ctx.cover("a11y:tab_order")


def register(registry: Registry) -> None:
	registry.law(
		"desktop.a11y_tree",
		LawKind.INVARIANT,
		world="desktop.live",
		tiers={Tier.PR, Tier.NIGHTLY},
		required_classes=REQUIRED_CLASSES,
		needs_bench=True,
		live=True,
		description="every interactive native control has an accessible role and label and is reachable by keyboard Tab order",
	)(a11y_tree)
