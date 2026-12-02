"""Live ERPNext world for a single serialized verification lane.

Set up from the root of a dedicated Linux bench:

1. Install the pinned Frappe, ERPNext and Khitmee Ops revisions in the bench.
   Provision private MariaDB and Redis instances for this lane. Set `redis_queue`,
   `redis_cache` and a unique `bench_id` (e.g. `verify-e1`) in
   `sites/common_site_config.json`. Give the lane its own RQ worker configuration:
   `"workers": {"sale-posting": {"timeout": 120}}`. Keep web and scheduler
   processes stopped. This module runs the native serial valuation repost job
   and runs a bounded summary rebuild when a law asks for stored rows.
2. Create one site with `bench new-site verify-e1.localhost --db-name verify_e1`,
   install `erpnext` and `khitmee_ops` with `bench --site verify-e1.localhost
   install-app <app>`, and run `bench --site verify-e1.localhost migrate`.
   Set `mariadb_root_login` and `mariadb_root_password` in the private bench
   configuration for noninteractive restore. The database is replaced on reset.
3. Seed a perpetual-inventory company (`Test Co` by default), a same-currency
   untaxed Customer and selling Price List, and fiscal years and an opening date
   that admit the examples (2023 opening receipts through 2026 for E3). Use Moving Average, disable negative
   stock, parallel valuation reposts and repost time limits. Create the leaf
   warehouses SHOP-A and SHOP-B with distinct stock accounts and stock items
   ITEM-A through ITEM-D (Nos, Pair x2, Box x6, Pack x12, fractional quantities
   allowed). Use logical warehouse names in operations. Use an empty transaction
   history, including stock and GL, and let receipts seed each example.
4. With queues empty and the template ready, run `bench --site verify-e1.localhost
   backup`. Keep the SQL or SQL.GZ outside the site's backup rotation in an
   absolute path without spaces. Independently record the baseline counts for
   every name in RESET_DOCTYPES (in a site console, use
   `{dt: frappe.db.count(dt) for dt in RESET_DOCTYPES}` after importing the
   constant from this module). Add a `khitmee_verify_bench` object to the site's
   config with keys `database` (verify_e1), `template` (absolute backup path),
   `counts` (that mapping), `customer` and `price_list` (document names).
5. Export `KHITMEE_VERIFY_BENCH_SITE=verify-e1.localhost` and
   `PYTHONPATH=/absolute/path/to/Embryo/tools`. Run the verification process
   with the bench's `env/bin/python` from the bench root under the lane lease.
   Start only this bench's `bench worker --queue sale-posting` for ADR-0008
   coverage. Set both `khitmee_background_sales` (site flag) and
   `khitmee_verify_bench.counter_sales` (boolean) to enable the counter route
   for 100+ lines. Use an undiscounted current-business-day basket with exact
   displayed amounts for that route. Its posting time comes from ERPNext's
   clock. Other cases use native timestamped entry points.

The launcher is responsible for separating the judge and candidate processes.
Restore is refused if any queue has work. Rebuild the lane after a reset failure.
"""

from __future__ import annotations

import os
import re
import subprocess
import time
from collections.abc import Mapping
from contextlib import chdir
from dataclasses import replace
from datetime import datetime
from decimal import Decimal
from functools import wraps
from pathlib import Path
from typing import Any

from verify.kernel.model import KernelError
from verify.packs.erpnext.protocol import (
	Cancel,
	GLEntry,
	Operation,
	ProfitFilters,
	Receipt,
	Return,
	Sale,
	SaleLine,
	StockEntry,
)

RESET_DOCTYPES = (
	"GL Entry",
	"Stock Ledger Entry",
	"Sales Invoice",
	"Daily Profit by Shop",
	"Khitmee Profit Day State",
	"Khitmee Profit Dirty Range",
	"Khitmee Profit Replay Candidate",
)
_POSTING_REQUEST = "Khitmee Sale Posting Request"
_REPOST = "Repost Item Valuation"
_REPOST_MODULE = "erpnext.stock.doctype.repost_item_valuation.repost_item_valuation"
_DELETE_DYNAMIC_LINKS = "frappe.model.delete_doc.delete_dynamic_links"
_VOUCHERS = "khitmee_ops.api.vouchers"
_MAKE_RETURN = "erpnext.accounts.doctype.sales_invoice.sales_invoice.make_sales_return"
_SUMMARY = "khitmee_ops.profit_summary"
_GROSS_PROFIT = "erpnext.accounts.report.gross_profit.gross_profit.execute"
_REGISTRIES = ("started", "deferred", "scheduled", "failed")
_POSTING_TIMEOUT = 180
_POLL_INTERVAL = 0.2


def _decimal(value: Any) -> Decimal:
	amount = Decimal(str(value)) if value is not None else Decimal(0)
	if not amount.is_finite():
		raise KernelError("Frappe returned a non-finite numeric value")
	return amount


def _posting_fields(posting: datetime) -> dict[str, Any]:
	if posting.utcoffset() is not None:
		raise KernelError("Bench operations require a naive datetime in the site timezone")
	return {
		"posting_date": posting.date().isoformat(),
		"posting_time": posting.time().isoformat(),
		"set_posting_time": 1,
	}


def _line_values(line: SaleLine, *, returning: bool = False) -> dict[str, Any]:
	discount_per_unit = line.discount_amount / line.qty
	return {
		"item_code": line.item_code,
		"uom": line.uom,
		"conversion_factor": line.conversion_factor,
		"qty": -line.qty if returning else line.qty,
		"price_list_rate": line.rate,
		"discount_amount": discount_per_unit,
		"rate": line.rate - discount_per_unit,
	}


def _report_rows(columns, rows) -> tuple[dict[str, Any], ...]:
	fields = [column["fieldname"] for column in columns]
	return tuple(
		{
			key: _decimal(value) if isinstance(value, float) else value
			for key, value in (row.items() if isinstance(row, Mapping) else zip(fields, row, strict=True))
		}
		for row in rows
	)


def _in_sites_directory(method):
	@wraps(method)
	def call(self, *args, **kwargs):
		# Frappe's CLI starts in sites/. Its log paths still depend on the
		# working directory even when frappe.init receives an absolute path.
		with chdir(self._bench_root / "sites"):
			return method(self, *args, **kwargs)

	return call


class BenchWorld:
	"""Run one example at a time against the same disposable site."""

	def __init__(self, site: str | None = None, *, frappe=None, company: str = "Test Co") -> None:
		if site is None:
			site = os.environ.get("KHITMEE_VERIFY_BENCH_SITE", "")
		if not re.fullmatch(r"verify-[a-z0-9][a-z0-9.-]*", site):
			raise KernelError("BenchWorld requires a disposable verify-* site")
		self.site = site
		self.company = company
		self._frappe = frappe
		self._bench_root = Path.cwd()
		self._ready = False
		self._vouchers: dict[str, tuple[str, str]] = {}
		self._summary_refreshed = False

	def _connect(self):
		if self._frappe is None:
			import frappe

			self._frappe = frappe
		f = self._frappe
		sites_path = str(self._bench_root / "sites")
		if getattr(f.local, "initialised", False):
			if f.local.site != self.site or f.local.sites_path != sites_path:
				raise KernelError("BenchWorld cannot replace another active Frappe site")
			return f
		f.init(self.site, sites_path=sites_path)
		f.connect()
		return f

	def _verified_settings(self, f):
		settings = f.conf.get("khitmee_verify_bench")
		bench_id = f.conf.get("bench_id", "")
		db_name = f.conf.get("db_name", "")
		if (
			not isinstance(settings, Mapping)
			or not bench_id.startswith("verify-")
			or not db_name.startswith("verify_")
			or settings.get("database") != db_name
			or f.conf.get("db_type") != "mariadb"
			or not f.conf.get("redis_queue")
			or not f.conf.get("redis_cache")
			or f.get_attr("frappe.utils.get_sites")() != [self.site]
		):
			raise KernelError(
				"BenchWorld requires an explicitly configured dedicated bench, database and Redis"
			)
		counts = settings.get("counts")
		if (
			not isinstance(counts, Mapping)
			or set(counts) != set(RESET_DOCTYPES)
			or any(type(value) is not int or value < 0 for value in counts.values())
		):
			raise KernelError("Invalid bench reset fingerprint configuration")
		if not settings.get("customer") or not settings.get("price_list"):
			raise KernelError("BenchWorld requires a template customer and selling price list")
		return settings

	def _busy_queues(self, f) -> dict[str, int]:
		get_queue = f.get_attr("frappe.utils.background_jobs.get_queue")
		queue_types = f.get_attr("frappe.utils.background_jobs.get_queues_timeout")()
		queues = {queue.name: queue for queue in map(get_queue, queue_types)}
		result = {}
		for queue in queues.values():
			# RQ moves a dequeued job through the intermediate list before
			# registering it as started. Include that window in the barrier.
			count = queue.count + queue.connection.llen(f"{queue.key}:intermediate")
			for registry in _REGISTRIES:
				count += len(getattr(queue, f"{registry}_job_registry").get_job_ids(cleanup=False))
			if count:
				result[queue.name] = count
		if queues:
			sample = next(iter(queues.values()))
			foreign = sorted(
				q.name for q in type(sample).all(connection=sample.connection) if q.name not in queues
			)
			if foreign:
				raise KernelError(f"Unexpected queues on verification Redis: {foreign}")
		return result

	def _restore_template(self, template: Path) -> None:
		subprocess.run(
			["bench", "--site", self.site, "restore", str(template)],
			cwd=self._bench_root,
			stdin=subprocess.DEVNULL,
			check=True,
			timeout=_POSTING_TIMEOUT,
		)

	@_in_sites_directory
	def reset(self) -> None:
		self._ready = False
		self._vouchers.clear()
		self._summary_refreshed = False
		try:
			f = self._connect()
			settings = self._verified_settings(f)
			template = Path(settings.get("template") or "")
			if not (
				template.is_absolute()
				and template.is_file()
				and re.fullmatch(r"[A-Za-z0-9_./:-]+\.sql(?:\.gz)?", template.as_posix())
			):
				raise KernelError("BenchWorld requires an absolute path to a full SQL template")
			if busy := self._busy_queues(f):
				raise KernelError(f"Queues are not empty before reset: {busy}")
			f.destroy()
			self._restore_template(template)
			f = self._connect()
			if self._verified_settings(f) != settings:
				raise KernelError("Bench settings changed during reset")
			f.clear_cache()
			actual = {name: f.db.count(name) for name in RESET_DOCTYPES}
			if actual != settings["counts"]:
				raise KernelError(
					f"Bench reset fingerprint mismatch: expected {settings['counts']}, got {actual}"
				)
			if busy := self._busy_queues(f):
				raise KernelError(f"Queues are not empty after reset: {busy}")
			if f.db.count(_POSTING_REQUEST, {"status": ("in", ("pending", "posting"))}):
				raise KernelError("Template contains unfinished sale posting requests")
			if f.db.count(_REPOST, {"docstatus": 1, "status": ("in", ("Queued", "In Progress", "Failed"))}):
				raise KernelError("Template contains unfinished valuation reposts")
			f.db.rollback()
		except KernelError:
			raise
		except Exception as exc:
			raise KernelError(f"Bench reset failed for {self.site}") from exc
		self._settings = settings
		self._ready = True

	def _checked_frappe(self):
		if not self._ready:
			raise KernelError("BenchWorld needs a verified reset")
		return self._connect()

	def _warehouse(self, f, warehouse: str) -> str:
		filters = {"company": self.company, "is_group": 0}
		for field in ("name", "warehouse_name"):
			if name := f.db.get_value("Warehouse", {**filters, field: warehouse}, "name"):
				return name
		raise KernelError(f"Unknown leaf warehouse for {self.company}: {warehouse}")

	def _submit(self, f, doctype: str, values: dict[str, Any]) -> str:
		# Use Frappe's wire encoding for Decimal inputs to the native controller.
		doc = f.get_attr("frappe.client.submit")(f.as_json({"doctype": doctype, **values}))
		return doc["name"]

	def _post_sale(self, f, op: Sale) -> str:
		warehouse = self._warehouse(f, op.warehouse)
		if self._settings.get("counter_sales") and len(op.lines) >= 100:
			return self._post_counter_sale(f, op, warehouse)
		currency = f.db.get_value("Company", self.company, "default_currency")
		return self._submit(
			f,
			"Sales Invoice",
			{
				"company": self.company,
				"customer": self._settings["customer"],
				"selling_price_list": self._settings["price_list"],
				"currency": currency,
				"conversion_rate": 1,
				"price_list_currency": currency,
				"plc_conversion_rate": 1,
				"ignore_pricing_rule": 1,
				"update_stock": 1,
				"set_warehouse": warehouse,
				**_posting_fields(op.posting),
				"items": [dict(_line_values(line), warehouse=warehouse) for line in op.lines],
			},
		)

	def _post_counter_sale(self, f, op: Sale, warehouse: str) -> str:
		if not f.get_attr("khitmee_ops.api.sale_posting.enabled")():
			raise KernelError("Counter sale coverage requires ADR-0008 background posting")
		if _posting_fields(op.posting)["posting_date"] != str(f.get_attr("frappe.utils.nowdate")()):
			raise KernelError("The counter sale API requires the current business date")
		if any(line.discount_amount for line in op.lines):
			raise KernelError("The counter sale API does not accept line discounts")
		amounts = [line.qty * line.rate for line in op.lines]
		result = f.get_attr(f"{_VOUCHERS}.submit_sale")(
			client_voucher_id=op.ref,
			warehouse=warehouse,
			customer=self._settings["customer"],
			price_list=self._settings["price_list"],
			items=[
				{"item_code": line.item_code, "qty": str(line.qty), "rate": str(line.rate), "uom": line.uom}
				for line in op.lines
			],
			override_rate=True,
			displayed_terms={
				"rates": [str(line.rate) for line in op.lines],
				"amounts": [str(amount) for amount in amounts],
				"total": str(sum(amounts)),
			},
		)
		if result.get("status") not in {"pending", "posting", "posted"} or not result.get("request_id"):
			raise KernelError(f"Background sale {op.ref} was not accepted: {result.get('error')}")
		# The after-commit callback is the only source of the initial worker wake-up.
		f.db.commit()
		get_status = f.get_attr(f"{_VOUCHERS}.get_sale_status")
		deadline = time.monotonic() + _POSTING_TIMEOUT
		while result.get("status") in {"pending", "posting"}:
			if time.monotonic() >= deadline:
				raise KernelError(f"Background posting timed out for {op.ref}")
			time.sleep(_POLL_INTERVAL)
			f.db.rollback()  # Do not poll on a stale MariaDB snapshot.
			result = get_status(client_voucher_id=op.ref)
		if result.get("status") != "posted" or not result.get("voucher_no"):
			raise KernelError(
				f"Background posting failed for {op.ref}: {result.get('error') or result.get('status')}"
			)
		if result.get("receipt", {}).get("posting_date") != op.posting.date().isoformat():
			raise KernelError(f"Background sale {op.ref} posted on a different business date")
		return result["voucher_no"]

	def _post_return(self, f, op: Return) -> str:
		doctype, source = self._voucher(op.against_ref)
		if doctype != "Sales Invoice":
			raise KernelError(f"Return requires an original Sales Invoice: {op.against_ref}")
		if f.db.get_value(doctype, source, "is_return"):
			raise KernelError(f"Return requires an original sale: {op.against_ref}")
		draft = f.get_attr(_MAKE_RETURN)(source).as_dict()
		# Use the mapper's remaining quantities and preserve original item-row links.
		available = [(row, -_decimal(row["qty"])) for row in draft["items"]]
		items = []
		for line in op.lines:
			remaining = line.qty
			for index, (row, unreturned) in enumerate(available):
				if remaining <= 0:
					break
				coordinate = row["item_code"], row["uom"], _decimal(row["conversion_factor"])
				if unreturned <= 0 or coordinate != (line.item_code, line.uom, line.conversion_factor):
					continue
				qty = min(remaining, unreturned)
				allocated = replace(line, qty=qty, discount_amount=line.discount_amount * qty / line.qty)
				items.append(
					{
						**_line_values(allocated, returning=True),
						"warehouse": row["warehouse"],
						"sales_invoice_item": row["sales_invoice_item"],
					}
				)
				available[index] = row, unreturned - qty
				remaining -= qty
			if remaining:
				raise KernelError(
					f"Insufficient returnable quantity for {op.ref}: {line.item_code}/{line.uom}"
				)
		return self._submit(
			f,
			doctype,
			{
				"company": self.company,
				"customer": draft["customer"],
				"selling_price_list": draft["selling_price_list"],
				"currency": draft["currency"],
				"conversion_rate": draft["conversion_rate"],
				"ignore_pricing_rule": 1,
				"is_return": 1,
				"return_against": source,
				"update_stock": 1,
				**_posting_fields(op.posting),
				"items": items,
			},
		)

	def _voucher(self, ref: str) -> tuple[str, str]:
		try:
			return self._vouchers[ref]
		except KeyError as exc:
			raise KernelError(f"Unknown operation reference: {ref}") from exc

	def _post(self, f, op: Operation) -> tuple[str, str]:
		if isinstance(op, Cancel):
			doctype, name = self._voucher(op.ref)
			f.get_attr("frappe.client.cancel")(doctype=doctype, name=name)
			return doctype, name
		if op.ref in self._vouchers:
			raise KernelError(f"Duplicate operation reference: {op.ref}")
		if isinstance(op, Sale):
			return "Sales Invoice", self._post_sale(f, op)
		if isinstance(op, Return):
			return "Sales Invoice", self._post_return(f, op)
		if isinstance(op, Receipt):
			doctype = "Stock Entry"
			name = self._submit(
				f,
				doctype,
				{
					"company": self.company,
					"stock_entry_type": "Material Receipt",
					"purpose": "Material Receipt",
					**_posting_fields(op.posting),
					"items": [
						{
							"item_code": op.item_code,
							"qty": op.qty,
							"basic_rate": op.rate,
							"set_basic_rate_manually": 1,
							"allow_zero_valuation_rate": int(op.rate == 0),
							"t_warehouse": self._warehouse(f, op.warehouse),
						}
					],
				},
			)
			return doctype, name
		raise KernelError(f"Unsupported operation: {type(op).__name__}")

	def _settle_repost_cleanup(self, f) -> None:
		queue = f.get_attr("frappe.utils.background_jobs.get_queue")("default")
		for job in queue.jobs:
			payload = job.kwargs
			args = payload.get("kwargs") or {}
			if (
				job.func_name == "frappe.utils.background_jobs.execute_job"
				and payload.get("site") == self.site
				and payload.get("method") == _DELETE_DYNAMIC_LINKS
				and isinstance(args, Mapping)
				and set(args) == {"doctype", "name"}
				and args["doctype"] == "File"
				and isinstance(args["name"], str)
			):
				# Serial reposts delete their temporary attachment and enqueue
				# link cleanup. This lane runs no default worker.
				f.get_attr(_DELETE_DYNAMIC_LINKS)(**args)
				f.db.commit()
				job.delete()

	def _settle_posting(self, f) -> None:
		deadline = time.monotonic() + _POSTING_TIMEOUT
		filters = {"company": self.company, "docstatus": 1, "status": ("in", ("Queued", "In Progress"))}
		while True:
			f.db.rollback()
			if f.db.count(_REPOST, {**filters, "status": "Failed"}):
				raise KernelError("An ERPNext valuation repost failed")
			pending = f.db.count(_REPOST, filters)
			busy = self._busy_queues(f)
			if not pending and not busy:
				return
			if time.monotonic() >= deadline:
				raise KernelError(f"Bench posting did not settle: {pending} valuation reposts, queues {busy}")
			if pending and not busy:
				f.get_attr(f"{_REPOST_MODULE}.repost_entries")()
				f.db.commit()
				self._settle_repost_cleanup(f)
			time.sleep(_POLL_INTERVAL)

	@_in_sites_directory
	def apply(self, op: Operation) -> str:
		f = self._checked_frappe()
		self._ready = False
		try:
			doctype, name = self._post(f, op)
			f.db.commit()
			self._settle_posting(f)
			expected = 2 if isinstance(op, Cancel) else 1
			if f.db.get_value(doctype, name, "docstatus") != expected:
				raise KernelError(f"{doctype} {name} did not reach docstatus {expected}")
		finally:
			f.db.rollback()
		self._vouchers[op.ref] = doctype, name
		self._summary_refreshed = False
		self._ready = True
		return name

	@_in_sites_directory
	def snapshot(self) -> dict[str, Any]:
		f = self._checked_frappe()
		fields = f.get_attr(f"{_SUMMARY}.store.SHOP_DAY_FIELDS")
		summary = f.get_all(
			"Daily Profit by Shop",
			filters={"company": self.company},
			fields=list(fields),
			order_by="posting_date, warehouse",
		)
		return {
			"company": self.company,
			"vouchers": dict(self._vouchers),
			"gl_entries": self.gl_entries(),
			"stock_entries": self.stock_entries(),
			"summary_rows": tuple(self._summary_amounts(row) for row in summary),
			"counts": {name: f.db.count(name) for name in RESET_DOCTYPES},
		}

	@_in_sites_directory
	def gl_entries(self) -> tuple[GLEntry, ...]:
		f = self._checked_frappe()
		rows = f.get_all(
			"GL Entry",
			filters={"company": self.company},
			order_by="posting_date, creation, name",
			fields=["voucher_no", "account", "debit", "credit", "posting_date", "is_cancelled"],
		)
		return tuple(
			GLEntry(
				row["voucher_no"],
				row["account"],
				_decimal(row["debit"]),
				_decimal(row["credit"]),
				datetime.fromisoformat(str(row["posting_date"])),
				bool(int(row["is_cancelled"] or 0)),
			)
			for row in rows
		)

	@_in_sites_directory
	def stock_entries(self) -> tuple[StockEntry, ...]:
		f = self._checked_frappe()
		warehouses = {
			row["name"]: row["warehouse_name"]
			for row in f.get_all(
				"Warehouse",
				filters={"company": self.company},
				fields=["name", "warehouse_name"],
			)
		}
		rows = f.get_all(
			"Stock Ledger Entry",
			filters={"company": self.company},
			order_by="posting_datetime, creation, name",
			fields=[
				"voucher_no",
				"item_code",
				"warehouse",
				"actual_qty",
				"stock_value_difference",
				"posting_datetime",
				"is_cancelled",
			],
		)
		return tuple(
			StockEntry(
				row["voucher_no"],
				row["item_code"],
				warehouses[row["warehouse"]],
				_decimal(row["actual_qty"]),
				_decimal(row["stock_value_difference"]),
				datetime.fromisoformat(str(row["posting_datetime"])),
				bool(int(row["is_cancelled"] or 0)),
			)
			for row in rows
		)

	@_in_sites_directory
	def stock_on_hand(self, item_code: str, warehouse: str) -> Decimal:
		f = self._checked_frappe()
		qty = f.db.get_value(
			"Bin",
			{"warehouse": self._warehouse(f, warehouse), "item_code": item_code},
			"actual_qty",
		)
		return _decimal(qty)

	@_in_sites_directory
	def stock_account_balance(self, warehouse: str) -> Decimal:
		f = self._checked_frappe()
		account = f.get_attr("erpnext.stock.get_warehouse_account")(
			f.get_doc("Warehouse", self._warehouse(f, warehouse))
		)
		return sum(
			(
				row.debit - row.credit
				for row in self.gl_entries()
				if row.account == account and not row.is_cancelled
			),
			Decimal(0),
		)

	def _clean_days(self, f, from_date: str, to_date: str):
		if not self._summary_refreshed:
			# Freeze the same certification state for the whole-range and split reads.
			f.db.rollback()
			f.get_attr(f"{_SUMMARY}.rebuilder.process_dirty_slices")(
				company=self.company,
				max_slices=30,
				time_budget_seconds=15,
			)
			f.db.rollback()
			self._summary_refreshed = True
		return f.get_attr(f"{_SUMMARY}.query.partition_request_days")(
			self.company,
			from_date,
			to_date,
		)["clean_past_days"]

	@staticmethod
	def _summary_amounts(row):
		return {
			field: _decimal(value) if field.endswith(("_qty", "_amount", "_sum")) else value
			for field, value in row.items()
		}

	@_in_sites_directory
	def summary_rows(self, from_date: str, to_date: str) -> tuple[dict[str, Any], ...]:
		f = self._checked_frappe()
		rows = f.get_attr(f"{_SUMMARY}.store.get_shop_day_rows")(
			self.company, self._clean_days(f, from_date, to_date)
		)
		return tuple(self._summary_amounts(row) for row in rows)

	@_in_sites_directory
	def clean_set_a_contributions(self, from_date: str, to_date: str) -> tuple[dict[str, Any], ...]:
		f = self._checked_frappe()
		collect = f.get_attr(
			"khitmee_ops.khitmee_ops.report.fast_gross_profit.fast_gross_profit.collect_profit_contributions"
		)
		rows = []
		for day in self._clean_days(f, from_date, to_date):
			filters = f.get_attr(f"{_SUMMARY}.rebuilder.build_day_filters")(self.company, day)
			batch = f.get_attr(f"{_SUMMARY}.rebuilder.augment_linked_original_reasons")(
				collect(filters), self.company
			)
			shop_rows, _, _ = f.get_attr(f"{_SUMMARY}.rebuilder.partition_day_contributions")(
				batch, self.company, day
			)
			rows.extend(self._summary_amounts(row) for row in shop_rows)
		return tuple(rows)

	def _profit_filters(self, f, filters: ProfitFilters) -> dict[str, Any]:
		if filters.company != self.company:
			raise KernelError(f"Profit filter company {filters.company} is outside this world")
		params = dict(filters.extra)
		core = dict(
			company=filters.company,
			from_date=filters.from_date,
			to_date=filters.to_date,
			group_by=filters.group_by,
		)
		if set(params) & (core.keys() | {"user", "warehouse"}) or len(params) != len(filters.extra):
			raise KernelError("Duplicate Gross Profit filters")
		for key, fallback in (("currency_precision", 3), ("float_precision", 2)):
			if key in params and int(params.pop(key)) != (int(f.db.get_default(key) or 0) or fallback):
				raise KernelError(f"ERPNext Gross Profit uses the site default for {key}")
		if "rounding_method" in params:
			method = f.db.get_default("rounding_method") or "Banker's Rounding (legacy)"
			if params.pop("rounding_method") != method:
				raise KernelError("ERPNext Gross Profit uses the site default rounding method")
		params.update(core)
		if filters.warehouse:
			params["warehouse"] = self._warehouse(f, filters.warehouse)
		return params

	@_in_sites_directory
	def _profit_report(self, filters: ProfitFilters, *, oracle: bool) -> tuple[dict[str, Any], ...]:
		f = self._checked_frappe()
		prior_user = f.session.user
		try:
			f.set_user(filters.user)
			params = self._profit_filters(f, filters)
			if oracle:
				columns, rows = f.get_attr(_GROSS_PROFIT)(f._dict(params))
			else:
				result = f.get_attr(f"{_SUMMARY}.query_profit")(params, user=filters.user)
				if result["mode"] not in {"summary", "detail"}:
					raise KernelError(f"Profit query {result['mode']}: {result.get('message')}")
				columns, rows = result["columns"], result["data"]
			return _report_rows(columns, rows)
		finally:
			f.db.rollback()
			f.set_user(prior_user)

	def profit_query(self, filters: ProfitFilters) -> tuple[dict[str, Any], ...]:
		return self._profit_report(filters, oracle=False)

	def oracle_profit(self, filters: ProfitFilters) -> tuple[dict[str, Any], ...]:
		return self._profit_report(filters, oracle=True)
