"""Paged invoice detail rows are complete, unique and in report order."""

from __future__ import annotations

from datetime import date, timedelta
from typing import Any

from hypothesis import strategies as st

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind
from verify.kernel.registry import Registry
from verify.packs.erpnext.world_gap import InvoiceSpec

POSTING_TIME_TIE = "posting_time_tie"
CURSOR_TIE_CROSSING_BATCH = "cursor_tie_crossing_batch"
FAMILY_SPLIT = "family_split_across_pages"
MULTI_PAGE = "multi_page"
PHASE_BOUNDARY = "phase_boundary"
DAY_ORDER = "day_order"
_REQUIRED_CLASSES = frozenset(
	{
		POSTING_TIME_TIE,
		CURSOR_TIE_CROSSING_BATCH,
		FAMILY_SPLIT,
		MULTI_PAGE,
		PHASE_BOUNDARY,
		DAY_ORDER,
	}
)

REAL_PAGINATION_FINDING = (
	"apps/khitmee_ops/khitmee_ops/khitmee_ops/report/fast_gross_profit/invoice_batches.py "
	"embeds the posting-time/name cursor in a Frappe/pypika query and exposes no extract-free "
	"pure ordering or cursor function; this edit-tier law therefore proves the offline model, "
	"not live-code conformance. Insert-between-page-reads stability is not applicable to the "
	"public page-number API because it has no snapshot or continuation cursor contract."
)


@st.composite
def invoice_pagination_scenarios(draw: Any):
	"""Draw invoice families with deliberate cursor ties and split families."""
	key_batch_size = draw(st.integers(1, 3))
	page_size = draw(st.integers(1, 4))
	base_day = draw(st.dates(min_value=date(2024, 1, 3), max_value=date(2026, 12, 20)))
	base_time = draw(st.sampled_from((0, 8 * 3600, 12 * 3600, 23 * 3600 + 59 * 60)))
	tie_count = key_batch_size + 1
	invoices = []
	for index in range(tie_count):
		row_count = page_size + 1 if index == 0 else draw(st.integers(1, 3))
		invoices.append(InvoiceSpec(1, base_day, base_time, f"SI-TIE-{index:02d}", row_count))
	invoices.append(InvoiceSpec(0, base_day, (base_time - 300) % 86400, "RET-00", 2))
	invoices.append(InvoiceSpec(1, base_day - timedelta(days=1), base_time, "SI-OLD-00", 1))

	for index in range(draw(st.integers(0, 4))):
		invoices.append(
			InvoiceSpec(
				draw(st.sampled_from((0, 1))),
				base_day - timedelta(days=draw(st.integers(0, 2))),
				draw(st.sampled_from((0, 7 * 3600, base_time, 23 * 3600 + 59 * 60))),
				f"SI-X-{index:02d}",
				draw(st.integers(1, 3)),
			)
		)
	return tuple(invoices), page_size, key_batch_size


def _scenario_classes(invoices: tuple[InvoiceSpec, ...], page_size: int, key_batch_size: int) -> frozenset[str]:
	classes = set()
	tie_counts: dict[tuple[int, date, int], int] = {}
	for invoice in invoices:
		key = (invoice.phase, invoice.posting_date, invoice.posting_time)
		tie_counts[key] = tie_counts.get(key, 0) + 1
	if any(count > 1 for count in tie_counts.values()):
		classes.add(POSTING_TIME_TIE)
	if any(count > key_batch_size for count in tie_counts.values()):
		classes.add(CURSOR_TIE_CROSSING_BATCH)
	if any(invoice.row_count > page_size for invoice in invoices):
		classes.add(FAMILY_SPLIT)
	if sum(invoice.row_count for invoice in invoices) > page_size:
		classes.add(MULTI_PAGE)
	if len({invoice.phase for invoice in invoices}) > 1:
		classes.add(PHASE_BOUNDARY)
	if len({invoice.posting_date for invoice in invoices}) > 1:
		classes.add(DAY_ORDER)
	return frozenset(classes)


def invoice_pagination_completeness(ctx: LawContext) -> None:
	invoices, page_size, key_batch_size = ctx.draw(invoice_pagination_scenarios())
	world = ctx.world
	pages = world.read_invoice_pages(invoices, page_size=page_size, key_batch_size=key_batch_size)
	expected = world.expected_rows(invoices)
	concatenated = tuple(row for page in pages for row in page)
	ctx.check_equal(concatenated, expected, "concatenated invoice pages differ from the stated report order")
	ctx.check_equal(len(set(concatenated)), len(concatenated), "invoice pagination duplicated a row")
	for cls in sorted(_scenario_classes(invoices, page_size, key_batch_size) & _REQUIRED_CLASSES):
		ctx.cover(cls)


def register(registry: Registry) -> None:
	registry.law(
		"erpnext.invoice_pagination_completeness",
		LawKind.INVARIANT,
		world="erpnext.model.invoice_pagination",
		required_classes=_REQUIRED_CLASSES,
		description=(
			"concatenated invoice pages contain every rendered row exactly once in report order; "
			+ REAL_PAGINATION_FINDING
		),
	)(invoice_pagination_completeness)
