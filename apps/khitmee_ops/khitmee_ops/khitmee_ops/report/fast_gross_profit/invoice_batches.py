"""Bounded Invoice report traversal shared by detail pages and CSV export."""

from contextlib import nullcontext
from contextvars import ContextVar
from datetime import date
from struct import calcsize
from sys import getsizeof

from . import fast_gross_profit as fast

INVOICE_PAGE_SIZE = 50
INVOICE_KEY_BATCH_SIZE = 128
EXPORT_INVOICE_BATCH_SIZE = 512
EXPORT_TIMING = ContextVar("invoice_export_timing", default=None)
INVOICE_BATCH_ROWS = 2_000
MAX_SINGLE_FAMILY_ROWS = 5_000
EXPORT_KEY_WINDOW_DAYS = 14
EXPORT_KEY_WINDOW_LIMIT = 16_384
EXPORT_KEY_WINDOW_HEAP_BYTES = 1_572_864
MAX_INVOICE_NAME_CHARS = 140


def _query_invoice_keys(query, phase):
	timing = EXPORT_TIMING.get()
	with timing.measure(str(phase), "build", sql=True) if timing else nullcontext():
		return query.run(as_dict=True)


def _read_key_window(query, snapshot):
	# Only names and their references survive the cursor's fetch batches. Fix
	# the list capacity so its owned heap and the retained strings have a bound.
	slots = None
	slot_bytes = getsizeof([]) + EXPORT_KEY_WINDOW_LIMIT * calcsize("P")
	retained_bytes = slot_bytes
	count = 0
	rejected = False
	timing = EXPORT_TIMING.get()
	with timing.measure("1", "build", sql=True) if timing else nullcontext():
		with snapshot.db.unbuffered_cursor():
			for name in query.limit(EXPORT_KEY_WINDOW_LIMIT + 1).run(pluck=True, as_iterator=True):
				if rejected:
					continue
				if (
					count == EXPORT_KEY_WINDOW_LIMIT or type(name) is not str
					or not 0 < len(name) <= MAX_INVOICE_NAME_CHARS
				):
					rejected = True
				else:
					retained_bytes += getsizeof(name)
					rejected = retained_bytes > EXPORT_KEY_WINDOW_HEAP_BYTES
				if not rejected and slots is None:
					slots = [None] * EXPORT_KEY_WINDOW_LIMIT
					rejected = getsizeof(slots) != slot_bytes
				if rejected:
					slots = None
					continue
				slots[count] = name
				count += 1
	snapshot.heartbeat.raise_if_failed()
	if rejected:
		return None
	return slots, count


def _invoice_keys(
	filters, invoice_ids, *, count_rows=False, key_first_counts=False, batch_size=INVOICE_KEY_BATCH_SIZE,
	window_snapshot=None,
):
	from pypika import Table
	from pypika.enums import Order
	from pypika.functions import Cast, Coalesce, Count, Sum

	si = fast.frappe.qb.DocType("Sales Invoice")
	selector = fast.FastGrossProfitGenerator.__new__(fast.FastGrossProfitGenerator)
	selector.filters = fast._copy_report_filters(filters)
	selector._scoped_invoice_ids = fast._normalise_invoice_ids(invoice_ids)
	selector._warehouse_scope = None
	query = selector._upstream_prepare_invoice_query()
	# Preserve the stock joins, active filters and match conditions. Project only
	# the columns needed to locate the next set of invoice trees.
	query._selects = []
	query._orderbys = []
	posting_time = Coalesce(si.posting_time, "00:00:00")
	name_key = Cast(si.name, "BINARY")
	query = query.select(si.name, posting_time.as_("time_key"), si.return_against)
	main_phase = fast.invoice_phase_filter(si, 1, filters)
	main_query = query.distinct().where(main_phase)
	ordered = query.distinct().orderby(posting_time, order=Order.desc).orderby(name_key, order=Order.asc)
	window_query = None
	if window_snapshot is not None and not count_rows and not any(
		query.__dict__.get(key) for key in ("_doctype", "_fields_list", "_child_queries", "_name_field_injected")
	):
		window_query = (
			query.distinct().select(si.posting_date)
			.orderby(si.posting_date, order=Order.desc)
			.orderby(posting_time, order=Order.desc)
			.orderby(name_key, order=Order.asc)
		)
	if count_rows:
		sii = fast.frappe.qb.DocType("Sales Invoice Item")
		packed = fast.frappe.qb.DocType("Packed Item")
		packed_count = (
			fast.frappe.qb.from_(packed)
			.select(Count(packed.name))
			.where(
				(packed.parent == si.name) & (packed.parenttype == "Sales Invoice")
				& (packed.parent_item == sii.item_code) & (packed.docstatus == 1)
			)
		)
		rendered_rows = 1 + Count(sii.name) + Sum(packed_count)
		counted = (
			query.select(rendered_rows.as_("rendered_rows"))
			.groupby(si.name, posting_time, si.return_against)
			.orderby(posting_time, order=Order.desc)
			.orderby(name_key, order=Order.asc)
		)
		if not key_first_counts:
			ordered = counted
	selected_page = Table("khitmee_detail_page_keys") if count_rows and key_first_counts else None
	last_day = date.fromisoformat(fast.posting_date_sort_value(filters["from_date"]))
	first_day = date.fromisoformat(fast.posting_date_sort_value(filters["to_date"]))
	dates = range(first_day.toordinal(), last_day.toordinal() - 1, -1)
	for phase in (1, 0):
		use_windows = phase == 1 and window_query is not None
		ranges = (
			(dates[offset:offset + EXPORT_KEY_WINDOW_DAYS] for offset in range(0, len(dates), EXPORT_KEY_WINDOW_DAYS))
			if use_windows else (dates,)
		)
		windows = fallbacks = 0
		for days in ranges:
			if use_windows:
				window_snapshot.heartbeat.raise_if_failed()
				windows += 1
				staged = _read_key_window(
					window_query.where(
						si.posting_date.between(date.fromordinal(days[-1]), date.fromordinal(days[0]))
					).where(main_phase),
					window_snapshot,
				)
				if staged is not None:
					slots, count = staged
					for index in range(count):
						name = slots[index]
						slots[index] = None
						yield phase, name, 0
					staged = slots = None
					continue
				fallbacks += 1
			for ordinal in days:
				day = date.fromordinal(ordinal)
				daily_filter = (si.posting_date == day) & fast.invoice_phase_filter(si, phase, filters)
				daily = ordered.where(daily_filter)
				cursor = None
				while True:
					page = daily
					if cursor is not None:
						page = page.where(
							(posting_time < cursor.time_key)
							| ((posting_time == cursor.time_key) & (name_key > Cast(cursor.name, "BINARY")))
						)
					page = page.limit(batch_size)
					if selected_page is not None:
						# Bound the expensive packed-item counts to the ordered key page.
						page = (
							counted.with_(page, selected_page.get_table_name())
							.join(selected_page).on(si.name == selected_page.name)
							.where(daily_filter)
						)
					rows = _query_invoice_keys(page, phase)
					absorbed = set()
					if phase == 0 and (originals := {row.return_against for row in rows if row.return_against}):
						absorbed = {
							row.name for row in _query_invoice_keys(main_query.where(si.name.isin(sorted(originals))), phase)
						}
					for row in rows:
						if row.return_against not in absorbed:
							yield phase, row.name, int(row.get("rendered_rows") or 0)
					if len(rows) < batch_size:
						break
					cursor = rows[-1]
		if use_windows:
			print(f"Profit export bounded Invoice keys used {windows - fallbacks} windows, fell back on {fallbacks}", flush=True)


def _render_invoice_batch(filters, phase, names, *, export_scope=None, ledger_snapshot=None):
	row_limit = MAX_SINGLE_FAMILY_ROWS if len(names) == 1 else INVOICE_BATCH_ROWS
	options = {} if export_scope is None else {"export_scope": export_scope}
	if ledger_snapshot is not None:
		options["ledger_snapshot"] = ledger_snapshot
	try:
		timing = EXPORT_TIMING.get()
		with timing.measure(str(phase), "build", sql=True) if timing else nullcontext():
			columns, data = fast.run_detail_gross_profit(
				filters, invoice_ids=names, invoice_phase=phase, invoice_row_limit=row_limit, **options
			)
	except fast.InvoiceBatchTooLarge:
		if len(names) == 1:
			raise fast.frappe.ValidationError(
				f"Profit invoice family exceeds the {MAX_SINGLE_FAMILY_ROWS}-row limit: {names[0]}"
			) from None
		if timing:
			timing.record_split(str(phase), len(names))
	else:
		data.pop()  # Batch Total is replaced by the export total or omitted for detail pages.
		if timing:
			timing.phase = str(phase)
			timing.record_batch(len(names), len(data))
		yield columns, data
		return
	middle = len(names) // 2
	yield from _render_invoice_batch(filters, phase, names[:middle], **options)
	yield from _render_invoice_batch(filters, phase, names[middle:], **options)


def iter_invoice_detail_batches(
	filters, *, invoice_ids=None, page=None, export_scope=None, batch_size=None, ledger_snapshot=None
):
	"""Yield complete invoice trees in the report's two-phase ordering."""
	filters = fast._copy_report_filters(filters)
	fast.validate_date_range(filters)
	key_options = {} if batch_size is None else {"batch_size": batch_size}
	if page == 1 and getattr(fast.frappe, "conf", {}).get("khitmee_invoice_first_page_key_scan") is True:
		key_options["key_first_counts"] = True
	if (
		page is None and invoice_ids is None and export_scope is None
		and batch_size == EXPORT_INVOICE_BATCH_SIZE and ledger_snapshot is not None
		and getattr(fast.frappe, "conf", {}).get("khitmee_export_bounded_invoice_key_windows") is True
		and filters.get("group_by") == "Invoice"
		and not filters.keys() - {"company", "group_by", "from_date", "to_date", "currency"}
		and ledger_snapshot.company == filters.get("company")
		and ledger_snapshot.heartbeat is not None and ledger_snapshot.db is fast.frappe.db
		and ledger_snapshot.db.db_type == "mariadb" and not ledger_snapshot.db.transaction_writes
	):
		(active,) = ledger_snapshot.db.sql("SELECT @@in_transaction")[0]
		if active:
			key_options["window_snapshot"] = ledger_snapshot
	keys = _invoice_keys(filters, invoice_ids, count_rows=page is not None, **key_options)
	if page is not None:
		yield from _read_invoice_page(filters, page, keys, invoice_ids)
		return
	yield from _render_selected_invoices(
		filters, keys, export_scope=export_scope, batch_size=batch_size or INVOICE_KEY_BATCH_SIZE,
		ledger_snapshot=ledger_snapshot,
	)


def _render_selected_invoices(
	filters, keys, *, export_scope=None, batch_size=INVOICE_KEY_BATCH_SIZE, ledger_snapshot=None
):
	options = {} if export_scope is None else {"export_scope": export_scope}
	if ledger_snapshot is not None:
		options["ledger_snapshot"] = ledger_snapshot
	names, phase = [], 1
	for next_phase, name, _ in keys:
		if names and (next_phase != phase or len(names) >= batch_size):
			yield from _render_invoice_batch(filters, phase, names, **options)
			names = []
		names.append(name)
		phase = next_phase
	if names:
		yield from _render_invoice_batch(filters, phase, names, **options)


def _read_invoice_page(filters, page, keys, invoice_ids):
	skip = (page - 1) * INVOICE_PAGE_SIZE
	selected = []
	remaining = INVOICE_PAGE_SIZE
	front_trim = 0
	for key in keys:
		row_count = key[2]
		if skip >= row_count:
			skip -= row_count
			continue
		if not selected:
			front_trim = skip
		selected.append(key)
		remaining -= row_count - skip
		skip = 0
		if remaining <= 0:
			break

	slice_remaining = INVOICE_PAGE_SIZE
	for columns, data in _render_selected_invoices(filters, selected):
		front = min(front_trim, len(data))
		front_trim -= front
		rows = data[front : front + slice_remaining]
		slice_remaining -= len(rows)
		if rows:
			yield columns, rows

	# The stock Total is part of the final slice. Recompute the grand total in
	# forward row order using bounded batches, without retaining earlier pages.
	if remaining > 0 and skip == 0:
		base_amount = buying_amount = 0
		columns = None
		incomplete_total = False
		for batch_columns, rows in iter_invoice_detail_batches(filters, invoice_ids=invoice_ids):
			columns = batch_columns
			for row in rows:
				if row.get("indent") == 1:
					if row.get("restricted_adjustment"):
						incomplete_total = True
					else:
						base_amount += row.get("selling_amount") or 0.0
						buying_amount += row.get("buying_amount") or 0.0
		total = fast.invoice_total_row(filters, base_amount, buying_amount)
		if incomplete_total:
			fast.flag_restricted_adjustment(total)
		yield columns or invoice_detail_columns(filters), [total]


def invoice_detail_columns(filters):
	columns, _ = fast.run_detail_gross_profit(filters, invoice_ids=())
	return columns


def read_invoice_page_number(value):
	try:
		page = int(str(value))
		if not 1 <= page <= 1_000_000_000:
			raise ValueError
	except (TypeError, ValueError):
		raise fast.frappe.ValidationError("Invoice page must be a positive whole number") from None
	return page
