"""Hypothesis strategies for Desk routes and capture matrices."""

from __future__ import annotations

from typing import Any

from hypothesis import strategies as st

from verify.packs.desktop.protocol import CaptureRequest, DeskRoute, RouteUniverse

DEFAULT_UNIVERSE = RouteUniverse(
	workspaces=("Selling", "Stock", "Home", "Khitmee"),
	doctypes=("Sales Invoice", "Item", "Customer", "Stock Entry", "Account", "Task", "Event"),
	pages=("khitmee-sales", "khitmee-settings"),
	query_reports=("General Ledger", "Stock Balance", "Sales Register"),
)
DOCUMENT_NAMES = (
	"ACC-SINV-2026-0001",
	"ACC-SINV-2026-0002",
	"KM-CUST-0001",
	"ITEM-0001",
	"Task-0001",
	"CUST 0001",
)
SIZES = ((1366, 768), (1920, 1080))
THEMES = ("light", "dark")


@st.composite
def route_cases(draw: Any) -> tuple[RouteUniverse, DeskRoute]:
	"""Draw a boot universe and a canonical route valid inside it."""

	universe = DEFAULT_UNIVERSE
	kind = draw(st.sampled_from(("home", "list", "form", "new", "view", "report", "print", "page")))
	if kind == "home":
		workspace = draw(st.one_of(st.just(""), st.sampled_from(universe.workspaces)))
		return universe, DeskRoute("home", workspace=workspace)
	if kind == "report":
		return universe, DeskRoute("report", report=draw(st.sampled_from(universe.query_reports)))
	if kind == "page":
		return universe, DeskRoute("page", page=draw(st.sampled_from(universe.pages)))

	doctype = draw(st.sampled_from(universe.doctypes))
	if kind == "list":
		return universe, DeskRoute("list", doctype=doctype)
	if kind == "new":
		return universe, DeskRoute("new", doctype=doctype)
	if kind == "view":
		view = draw(st.sampled_from(("report", "kanban", "calendar", "dashboard", "tree")))
		return universe, DeskRoute("view", doctype=doctype, view=view)
	name = draw(st.sampled_from(DOCUMENT_NAMES))
	if kind == "form":
		return universe, DeskRoute("form", doctype=doctype, name=name)
	print_format = draw(st.one_of(st.just(""), st.sampled_from(("Standard", "POS Invoice"))))
	return universe, DeskRoute("print", doctype=doctype, name=name, print_format=print_format)


def live_routes() -> tuple[DeskRoute, ...]:
	"""Representative routes that exist or are expected to exist on the perf bench."""

	return (
		DeskRoute("home"),
		DeskRoute("home", workspace="Selling"),
		DeskRoute("list", doctype="Sales Invoice"),
		DeskRoute("form", doctype="Sales Invoice", name="ACC-SINV-2026-0001"),
		DeskRoute("new", doctype="Sales Invoice"),
		DeskRoute("view", doctype="Sales Invoice", view="report"),
		DeskRoute("view", doctype="Task", view="kanban"),
		DeskRoute("view", doctype="Event", view="calendar"),
		DeskRoute("view", doctype="Sales Invoice", view="dashboard"),
		DeskRoute("view", doctype="Account", view="tree"),
		DeskRoute("report", report="General Ledger"),
		DeskRoute("print", doctype="Sales Invoice", name="ACC-SINV-2026-0001"),
		DeskRoute("page", page="khitmee-sales"),
	)


@st.composite
def capture_cases(draw: Any) -> CaptureRequest:
	"""Draw one live capture case over route kind, viewport size and theme."""

	route = draw(st.sampled_from(live_routes()))
	width, height = draw(st.sampled_from(SIZES))
	theme = draw(st.sampled_from(THEMES))
	return CaptureRequest(route=route, width=width, height=height, theme=theme)


def route_case_batch(batch_size: int = 8):
	"""Independent route cases bundled so short tiers exercise the grammar broadly."""

	return st.tuples(*(route_cases() for _ in range(batch_size)))


@st.composite
def data_capture_cases(draw: Any) -> CaptureRequest:
	"""Draw a data-bearing list/form/report capture case."""

	route = draw(
		st.sampled_from(
			(
				DeskRoute("list", doctype="Sales Invoice"),
				DeskRoute("form", doctype="Sales Invoice", name="ACC-SINV-2026-0001"),
				DeskRoute("report", report="General Ledger"),
			)
		)
	)
	width, height = draw(st.sampled_from(SIZES))
	theme = draw(st.sampled_from(THEMES))
	return CaptureRequest(route=route, width=width, height=height, theme=theme)


@st.composite
def nav_sequences(draw: Any) -> tuple[dict[str, str], ...]:
	"""Draw a short navigation sequence over sidebar, row, breadcrumb and history actions."""

	length = draw(st.integers(2, 5))
	actions = []
	for _ in range(length):
		op = draw(st.sampled_from(("sidebar", "row", "breadcrumb", "back", "forward", "key")))
		if op == "sidebar":
			target = draw(st.sampled_from(("/app/selling", "/app/stock", "/app")))
			actions.append({"op": op, "target": target, "title": target.rsplit("/", 1)[-1] or "Home"})
		elif op == "row":
			actions.append({"op": op, "target": "/app/sales-invoice/ACC-SINV-2026-0001", "title": "Sales Invoice"})
		elif op == "breadcrumb":
			actions.append({"op": op, "target": "/app/sales-invoice", "title": "Sales Invoice"})
		elif op == "key":
			actions.append({"op": op, "key": draw(st.sampled_from(("ctrl+b", "ctrl+s", "escape"))), "target": ""})
		else:
			actions.append({"op": op, "target": "", "title": ""})
	return tuple(actions)
