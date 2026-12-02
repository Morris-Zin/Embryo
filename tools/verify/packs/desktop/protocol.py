"""Shared route and capture types for the desktop verification pack.

The route grammar is the Python reference implementation of the Desk URL contract in
``docs/specs/desktop-app-layer-v1``. It is deliberately independent of the native Rust
implementation so the verifier does not use the system under test as its own oracle.
"""

from __future__ import annotations

from dataclasses import dataclass
from typing import Any, Protocol
from urllib.parse import quote, unquote

from verify.kernel.codec import register_dataclass

VIEW_KINDS = frozenset({"report", "kanban", "calendar", "dashboard", "tree"})


def slug(name: str) -> str:
	"""Frappe's ``frappe.router.slug``: lowercase and spell spaces as hyphens."""

	if not isinstance(name, str) or not name:
		raise ValueError("slug input must be a non-empty string")
	return name.lower().replace(" ", "-")


def _segment(text: str) -> str:
	return quote(text, safe="")


def _unsegment(text: str) -> str:
	return unquote(text)


@register_dataclass
@dataclass(frozen=True)
class DeskRoute:
	"""A canonical Desk route.

	``kind`` is one of ``home``, ``list``, ``form``, ``new``, ``view``, ``report``,
	``print`` or ``page``. Home with an empty workspace is ``/app`` and means the
	user's default workspace, exactly as in Desk.
	"""

	kind: str
	workspace: str = ""
	doctype: str = ""
	name: str = ""
	view: str = ""
	report: str = ""
	page: str = ""
	print_format: str = ""

	def __post_init__(self) -> None:
		allowed = {"home", "list", "form", "new", "view", "report", "print", "page"}
		if self.kind not in allowed:
			raise ValueError(f"unknown Desk route kind {self.kind!r}")
		if self.kind == "view" and self.view not in VIEW_KINDS:
			raise ValueError(f"unknown Desk list view {self.view!r}")


@register_dataclass
@dataclass(frozen=True)
class RouteUniverse:
	"""The boot-dependent names needed to disambiguate single-segment Desk routes."""

	workspaces: tuple[str, ...]
	doctypes: tuple[str, ...]
	pages: tuple[str, ...]
	query_reports: tuple[str, ...]

	def __post_init__(self) -> None:
		for field_name in ("workspaces", "doctypes", "pages", "query_reports"):
			values = getattr(self, field_name)
			if not values or not all(isinstance(value, str) and value for value in values):
				raise ValueError(f"route universe {field_name} must contain non-empty names")
			slugs = [slug(value) for value in values]
			if len(slugs) != len(set(slugs)):
				raise ValueError(f"route universe {field_name} has colliding slugs")

	def workspace_for_slug(self, value: str) -> str | None:
		return _name_for_slug(self.workspaces, value)

	def doctype_for_slug(self, value: str) -> str | None:
		return _name_for_slug(self.doctypes, value)

	def page_for_slug(self, value: str) -> str | None:
		return _name_for_slug(self.pages, value)


def _name_for_slug(names: tuple[str, ...], value: str) -> str | None:
	matches = [name for name in names if slug(name) == value]
	if len(matches) > 1:
		raise ValueError(f"ambiguous Desk slug {value!r}")
	return matches[0] if matches else None


def format_route(route: DeskRoute) -> str:
	"""Format a canonical route as a Desk ``/app`` URL path."""

	if route.kind == "home":
		return "/app" if not route.workspace else f"/app/{_segment(slug(route.workspace))}"
	if route.kind == "list":
		return f"/app/{_segment(slug(route.doctype))}"
	if route.kind == "form":
		return f"/app/{_segment(slug(route.doctype))}/{_segment(route.name)}"
	if route.kind == "new":
		return f"/app/{_segment(slug(route.doctype))}/new"
	if route.kind == "view":
		return f"/app/{_segment(slug(route.doctype))}/view/{route.view}"
	if route.kind == "report":
		return f"/app/query-report/{_segment(route.report)}"
	if route.kind == "print":
		path = f"/app/print/{_segment(slug(route.doctype))}/{_segment(route.name)}"
		if route.print_format:
			path += f"/{_segment(route.print_format)}"
		return path
	if route.kind == "page":
		return f"/app/{_segment(slug(route.page))}"
	raise ValueError(f"unknown Desk route kind {route.kind!r}")


def parse_route(path: str, universe: RouteUniverse) -> DeskRoute:
	"""Parse a Desk ``/app`` path using boot-like name tables.

	A one-segment route is intrinsically ambiguous (workspace, doctype list and custom
	page share the same shape). Desk resolves it through boot registries, with workspace
	first and doctype before page; this parser makes that dependency explicit instead of
	pretending the grammar alone carries the answer.
	"""

	if not isinstance(path, str) or not path.startswith("/app"):
		raise ValueError(f"not a Desk /app route: {path!r}")
	if path not in ("/app", "/app/") and not path.startswith("/app/"):
		raise ValueError(f"not a Desk /app route: {path!r}")
	rest = path[len("/app") :].strip("/")
	if not rest:
		return DeskRoute("home")
	parts = [_unsegment(part) for part in rest.split("/") if part != ""]
	if not parts:
		return DeskRoute("home")

	if parts[0] == "query-report":
		if len(parts) != 2 or not parts[1]:
			raise ValueError(f"malformed query-report route {path!r}")
		return DeskRoute("report", report=parts[1])
	if parts[0] == "print":
		if len(parts) not in (3, 4):
			raise ValueError(f"malformed print route {path!r}")
		doctype = universe.doctype_for_slug(parts[1])
		if doctype is None:
			raise ValueError(f"unknown print doctype slug {parts[1]!r}")
		return DeskRoute(
			"print",
			doctype=doctype,
			name=parts[2],
			print_format=parts[3] if len(parts) == 4 else "",
		)

	first = parts[0]
	doctype = universe.doctype_for_slug(first)
	if len(parts) >= 2 and parts[1] == "view":
		if doctype is None:
			raise ValueError(f"unknown view doctype slug {first!r}")
		if len(parts) != 3 or parts[2] not in VIEW_KINDS:
			raise ValueError(f"malformed list-view route {path!r}")
		return DeskRoute("view", doctype=doctype, view=parts[2])
	if len(parts) == 2 and parts[1] == "new":
		if doctype is None:
			raise ValueError(f"unknown new-form doctype slug {first!r}")
		return DeskRoute("new", doctype=doctype)
	if len(parts) == 2:
		if doctype is None:
			raise ValueError(f"unknown form doctype slug {first!r}")
		return DeskRoute("form", doctype=doctype, name=parts[1])
	if len(parts) != 1:
		raise ValueError(f"malformed Desk route {path!r}")

	workspace = universe.workspace_for_slug(first)
	if workspace is not None:
		return DeskRoute("home", workspace=workspace)
	if doctype is not None:
		return DeskRoute("list", doctype=doctype)
	page = universe.page_for_slug(first)
	if page is not None:
		return DeskRoute("page", page=page)
	raise ValueError(f"unknown single-segment Desk route {first!r}")


def route_coverage_class(route: DeskRoute) -> str:
	if route.kind == "view":
		return f"route:view_{route.view}"
	return f"route:{route.kind}"


@register_dataclass
@dataclass(frozen=True)
class CaptureRequest:
	route: DeskRoute
	width: int
	height: int
	theme: str = "light"

	def __post_init__(self) -> None:
		if self.width <= 0 or self.height <= 0:
			raise ValueError("capture dimensions must be positive")
		if self.theme not in {"light", "dark"}:
			raise ValueError("capture theme must be light or dark")


@register_dataclass
@dataclass(frozen=True)
class CapturedScreen:
	"""The small comparison surface every world must expose for one route."""

	route: str
	width: int
	height: int
	theme: str
	screenshot_path: str
	title: str
	breadcrumb: tuple[str, ...]
	visible_text: tuple[str, ...]
	values: tuple[str, ...]
	timings: tuple[tuple[str, float], ...] = ()
	memory_bytes: int | None = None
	cpu_percent: float | None = None
	process_count: int = 0
	content_region: tuple[int, int, int, int] | None = None

	def timing(self, name: str) -> float | None:
		for key, value in self.timings:
			if key == name:
				return value
		return None


@register_dataclass
@dataclass(frozen=True)
class CapturePair:
	web: CapturedScreen
	native: CapturedScreen


@register_dataclass
@dataclass(frozen=True)
class NavObservation:
	route: str
	title: str
	breadcrumb: tuple[str, ...]
	selected: str = ""


class CaptureDriver(Protocol):
	"""Protocol implemented by both the native app and web Desk drivers."""

	def capture(self, request: CaptureRequest) -> CapturedScreen: ...

	def reset(self) -> None: ...

	def snapshot(self) -> Any: ...


def breadcrumb_for(route: DeskRoute) -> tuple[str, ...]:
	"""Reference breadcrumb used by deterministic fake worlds."""

	if route.kind == "home":
		return ("Home",) if not route.workspace else ("Home", route.workspace)
	if route.kind == "list":
		return ("Home", route.doctype)
	if route.kind == "form":
		return ("Home", route.doctype, route.name)
	if route.kind == "new":
		return ("Home", route.doctype, "New")
	if route.kind == "view":
		return ("Home", route.doctype, route.view.title())
	if route.kind == "report":
		return ("Home", "Reports", route.report)
	if route.kind == "print":
		return ("Home", route.doctype, route.name, "Print")
	if route.kind == "page":
		return ("Home", route.page)
	return ()


def title_for(route: DeskRoute) -> str:
	if route.kind == "home":
		return route.workspace or "Home"
	if route.kind == "list":
		return f"{route.doctype} List"
	if route.kind == "form":
		return f"{route.doctype} / {route.name}"
	if route.kind == "new":
		return f"New {route.doctype}"
	if route.kind == "view":
		return f"{route.doctype} {route.view.title()}"
	if route.kind == "report":
		return route.report
	if route.kind == "print":
		return f"Print {route.doctype} / {route.name}"
	if route.kind == "page":
		return route.page
	raise ValueError(f"unknown Desk route kind {route.kind!r}")
