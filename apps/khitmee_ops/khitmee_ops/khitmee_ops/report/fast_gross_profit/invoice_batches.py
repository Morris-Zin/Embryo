"""Bounded Invoice report traversal shared by detail pages and CSV export."""

from contextlib import nullcontext
from contextvars import ContextVar
from copy import copy
from datetime import date

from . import fast_gross_profit as fast

INVOICE_PAGE_SIZE = 50
INVOICE_KEY_BATCH_SIZE = 128
EXPORT_INVOICE_BATCH_SIZE = 512
EXPORT_TIMING = ContextVar("invoice_export_timing", default=None)
EXPORT_DIRECT_CSV = ContextVar("invoice_export_direct_csv", default=False)


def _query_invoice_keys(query, phase):
	timing = EXPORT_TIMING.get()
	with timing.measure(str(phase), "build", sql=True) if timing else nullcontext():
		return query.run(as_dict=True)
INVOICE_BATCH_ROWS = 2_000
MAX_SINGLE_FAMILY_ROWS = 5_000
MIN_INVOICE_ABSENCE_DAYS = 30


def _invoice_read_session():
	if getattr(fast.frappe, "conf", {}).get("read_from_replica"):
		return None
	# QueryBuilder's run() dispatches through frappe.local.db.
	db = getattr(getattr(fast.frappe, "local", None), "db", None)
	if getattr(db, "db_type", None) != "mariadb" or getattr(db, "transaction_writes", None) != 0:
		return None
	actor = getattr(getattr(fast.frappe, "session", None), "user", None)
	connection = getattr(db, "_conn", None)
	thread_id = getattr(connection, "thread_id", None)
	if type(actor) is str and actor and callable(thread_id):
		identifier = thread_id()
		if type(identifier) is int and identifier > 0:
			return db, connection, identifier, actor
	return None


def _same_invoice_read_session(session):
	current = _invoice_read_session()
	return (
		current is not None and current[0] is session[0] and current[1] is session[1]
		and current[2:] == session[2:]
	)


def _invoice_span_presence(stock_query, invoice, filters, start, end, session):
	"""Return None before dispatch, False for a certified empty span, otherwise True."""
	if not _same_invoice_read_session(session):
		return None
	from frappe.query_builder.utils import prepare_query

	probe = copy(stock_query)
	probe._selects = []
	probe._orderbys = []
	phases = fast.invoice_phase_filter(invoice, 1, filters) | fast.invoice_phase_filter(invoice, 0, filters)
	probe = probe.select(1).where(invoice.posting_date.between(start, end) & phases).limit(1)
	sql, values = prepare_query(probe)
	db, _, identifier, _ = session
	if not _same_invoice_read_session(session):
		return None
	rows = db.sql(
		f"""
		SELECT CONNECTION_ID(), @@in_transaction, @@tx_isolation,
			CASE WHEN @@session.query_cache_type = 'OFF' AND EXISTS (
				SELECT 1 FROM information_schema.COLUMNS
				WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = 'tabSales Invoice'
					AND COLUMN_NAME = 'posting_date' AND DATA_TYPE = 'date'
			) THEN EXISTS ({sql}) END
		""",
		values,
	)
	if (
		not isinstance(rows, (tuple, list)) or len(rows) != 1 or not isinstance(rows[0], (tuple, list))
		or len(rows[0]) != 4 or not _same_invoice_read_session(session)
	):
		raise RuntimeError("Invoice absence probe lost the original read view")
	connection_id, active, isolation, present = rows[0]
	if (
		type(connection_id) is not int or connection_id != identifier or type(active) is not int or active != 1
		or isolation != "REPEATABLE-READ"
	):
		raise RuntimeError("Invoice absence probe lost the original read view")
	return type(present) is not int or present != 0


def _export_read_session():
	session = _invoice_read_session()
	if session is None:
		return None
	db, _, identifier, _ = session
	rows = db.sql("SELECT CONNECTION_ID(), @@in_transaction, @@tx_isolation")
	if not _same_invoice_read_session(session):
		raise RuntimeError("Invoice export lost the original read view")
	if rows and len(rows) == 1 and rows[0] == (identifier, 1, "REPEATABLE-READ"):
		return session
	return None


def _invoice_days(query, invoice, filters, phase, start, end, export_session):
	if export_session is not None:
		if not _same_invoice_read_session(export_session):
			raise RuntimeError("Invoice date scan lost the export read view")
		probe = copy(query)
		probe._selects = []
		probe._orderbys = []
		probe = probe.select(invoice.posting_date).distinct().where(
			invoice.posting_date.between(start, end) & fast.invoice_phase_filter(invoice, phase, filters)
		)
		rows = _query_invoice_keys(probe.limit(367), phase)
		if not _same_invoice_read_session(export_session):
			raise RuntimeError("Invoice date scan lost the export read view")
		if isinstance(rows, (list, tuple)) and len(rows) <= 366:
			days = [row.get("posting_date") if isinstance(row, dict) else None for row in rows]
			if all(type(day) is date and start <= day <= end for day in days):
				for day in sorted(set(days), reverse=True):
					yield day
					if not _same_invoice_read_session(export_session):
						raise RuntimeError("Invoice traversal lost the export read view")
				return
	for ordinal in range(end.toordinal(), start.toordinal() - 1, -1):
		yield date.fromordinal(ordinal)


def _invoice_keys(
	filters, invoice_ids, *, count_rows=False, key_first_counts=False, batch_size=INVOICE_KEY_BATCH_SIZE,
	empty_span_session=None, export_session=None,
):
	from pypika import Table
	from pypika.enums import Order
	from pypika.functions import Cast, Coalesce, Count, Sum

	si = fast.frappe.qb.DocType("Sales Invoice")
	selector = fast.FastGrossProfitGenerator.__new__(fast.FastGrossProfitGenerator)
	selector.filters = fast._copy_report_filters(filters)
	selector._scoped_invoice_ids = fast._normalise_invoice_ids(invoice_ids)
	selector._warehouse_scope = None
	stock_query = selector._upstream_prepare_invoice_query()
	if (
		empty_span_session is not None and _same_invoice_read_session(empty_span_session)
		and getattr(stock_query, "immutable", None) is True
	):
		query = copy(stock_query)
	else:
		empty_span_session = None
		query = stock_query
	# Preserve the stock joins, active filters and match conditions. Project only
	# the columns needed to locate the next set of invoice trees.
	query._selects = []
	query._orderbys = []
	posting_time = Coalesce(si.posting_time, "00:00:00")
	name_key = Cast(si.name, "BINARY")
	query = query.select(si.name, posting_time.as_("time_key"), si.return_against)
	main_query = query.distinct().where(fast.invoice_phase_filter(si, 1, filters))
	ordered = query.distinct().orderby(posting_time, order=Order.desc).orderby(name_key, order=Order.asc)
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
	if (first_day - last_day).days + 1 < MIN_INVOICE_ABSENCE_DAYS:
		empty_span_session = None
	if not 90 <= (first_day - last_day).days + 1 <= 366 or getattr(query, "immutable", None) is not True:
		export_session = None
	for phase in (1, 0):
		for day in _invoice_days(query, si, filters, phase, last_day, first_day, export_session):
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
				if empty_span_session is not None and not rows:
					presence = _invoice_span_presence(stock_query, si, filters, last_day, first_day, empty_span_session)
					if presence is False:
						return
					# An optimizer-elided anchor may have opened no InnoDB view. After
					# dispatch, read the same page again before using its empty result.
					if presence is not None:
						rows = _query_invoice_keys(page, phase)
				empty_span_session = None
				absorbed = set()
				if phase == 0 and (originals := {row.return_against for row in rows if row.return_against}):
					absorbed = {row.name for row in _query_invoice_keys(main_query.where(si.name.isin(sorted(originals))), phase)}
				for row in rows:
					if row.return_against not in absorbed:
						yield phase, row.name, int(row.get("rendered_rows") or 0)
				if len(rows) < batch_size:
					break
				cursor = rows[-1]


def _render_invoice_batch(filters, phase, names, *, export_scope=None, ledger_snapshot=None, _direct_csv=False):
	row_limit = MAX_SINGLE_FAMILY_ROWS if len(names) == 1 else INVOICE_BATCH_ROWS
	options = {} if export_scope is None else {"export_scope": export_scope}
	if ledger_snapshot is not None:
		options["ledger_snapshot"] = ledger_snapshot
	if _direct_csv:
		options["_direct_csv"] = True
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
		if isinstance(data, fast._InvoiceCsvRows):
			row_count = len(data.rows)
		else:
			data.pop()  # Batch Total is replaced by the export total or omitted for detail pages.
			row_count = len(data)
		if timing:
			timing.phase = str(phase)
			timing.record_batch(len(names), row_count)
		yield columns, data
		return
	middle = len(names) // 2
	yield from _render_invoice_batch(filters, phase, names[:middle], **options)
	yield from _render_invoice_batch(filters, phase, names[middle:], **options)


def iter_invoice_detail_batches(
	filters, *, invoice_ids=None, page=None, export_scope=None, batch_size=None, ledger_snapshot=None,
	_direct_csv=False, _empty_span_session=None,
):
	"""Yield complete invoice trees in the report's two-phase ordering."""
	filters = fast._copy_report_filters(filters)
	fast.validate_date_range(filters)
	key_options = {} if batch_size is None else {"batch_size": batch_size}
	if _direct_csv and ledger_snapshot is not None and page is None and invoice_ids is None and export_scope is None:
		if session := _export_read_session():
			key_options["export_session"] = session
	if page == 1 and getattr(fast.frappe, "conf", {}).get("khitmee_invoice_first_page_key_scan") is True:
		key_options["key_first_counts"] = True
	if not (
		filters.get("group_by") == "Invoice" and page in (None, 1) and invoice_ids is None
		and export_scope is None and batch_size is None and ledger_snapshot is None
	):
		_empty_span_session = None
	session_options = {"empty_span_session": _empty_span_session} if _empty_span_session is not None else {}
	keys = _invoice_keys(filters, invoice_ids, count_rows=page is not None, **key_options, **session_options)
	if page is not None:
		yield from _read_invoice_page(filters, page, keys, invoice_ids, **session_options)
		return
	yield from _render_selected_invoices(
		filters, keys, export_scope=export_scope, batch_size=batch_size or INVOICE_KEY_BATCH_SIZE,
		ledger_snapshot=ledger_snapshot, _direct_csv=_direct_csv,
	)


def _render_selected_invoices(
	filters, keys, *, export_scope=None, batch_size=INVOICE_KEY_BATCH_SIZE, ledger_snapshot=None, _direct_csv=False
):
	options = {} if export_scope is None else {"export_scope": export_scope}
	if ledger_snapshot is not None:
		options["ledger_snapshot"] = ledger_snapshot
	if _direct_csv:
		options["_direct_csv"] = True
	names, phase = [], 1
	for next_phase, name, _ in keys:
		if names and (next_phase != phase or len(names) >= batch_size):
			yield from _render_invoice_batch(filters, phase, names, **options)
			names = []
		names.append(name)
		phase = next_phase
	if names:
		yield from _render_invoice_batch(filters, phase, names, **options)


def _read_invoice_page(filters, page, keys, invoice_ids, *, empty_span_session=None):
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
		session_options = {"_empty_span_session": empty_span_session} if empty_span_session is not None else {}
		for batch_columns, rows in iter_invoice_detail_batches(filters, invoice_ids=invoice_ids, **session_options):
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
