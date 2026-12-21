"""Durable counter handoff. Redis is a wake-up channel, never the request store."""

import hashlib
import json
import time
from datetime import timedelta
from decimal import Decimal, InvalidOperation
from urllib.parse import urlencode
from uuid import uuid4

import frappe
from frappe import _
from frappe.utils import cint

from khitmee_ops.api.payloads import idempotency_key, normalize_client_voucher_id

DOCTYPE = "Khitmee Sale Posting Request"
QUEUE = "sale-posting"
ACTIVE = ("pending", "posting")
MAX_ATTEMPTS = 3
JOB_TIMEOUT = 120
CLAIM_SECONDS = 150
FAILURES = {
	"stock_unavailable": "Stock is no longer available. Check stock and submit a new sale.",
	"terms_changed": "Prices or totals changed. Review the new terms with the customer before submitting again.",
	"access_denied": "The cashier no longer has access to post this sale. Ask a supervisor to review access.",
	"period_closed": "The sale's posting date is unavailable. Ask a supervisor to review the accounting period.",
	"validation_failed": "ERPNext could not post this sale. Ask a supervisor to check the voucher before retrying.",
	"needs_review": "Ask a supervisor to reconcile this request before accepting payment or releasing goods.",
}


class PostingFailed(Exception):
	def __init__(self, code):
		super().__init__(code)
		self.code = code


def enabled():
	return bool(cint((getattr(frappe, "conf", None) or {}).get("khitmee_background_sales")))


def get_datetime(value):
	from frappe.utils import get_datetime as parse

	return parse(value)


def now_datetime():
	from frappe.utils import now_datetime as now

	return now()


def _response(status):
	frappe.local.response["http_status_code"] = status


def _decimal(value):
	if isinstance(value, bool) or not isinstance(value, str | int | float | Decimal) or len(str(value)) > 32:
		raise ValueError("Expected a finite decimal")
	try:
		number = Decimal(str(value))
	except InvalidOperation as exc:
		raise ValueError("Expected a finite decimal") from exc
	if not number.is_finite() or abs(number) >= 10**15 or number.as_tuple().exponent < -12:
		raise ValueError("Expected a finite decimal")
	return format(number.normalize(), "f") if number else "0"


def _displayed_terms(terms, count):
	terms = frappe.parse_json(terms) if isinstance(terms, str) else terms
	if not isinstance(terms, dict):
		raise ValueError("Expected an object")
	rates, amounts = terms.get("rates"), terms.get("amounts")
	if (
		not isinstance(rates, list)
		or not isinstance(amounts, list)
		or len(rates) != count
		or len(amounts) != count
	):
		raise ValueError("Every row needs a rate and amount")
	return {
		"rates": [_decimal(x) for x in rates],
		"amounts": [_decimal(x) for x in amounts],
		"total": _decimal(terms.get("total")),
	}


def _payload_json(value):
	return json.dumps(value, separators=(",", ":"), sort_keys=True, allow_nan=False)


def _request_payload(sale, displayed_terms, corrects):
	value = {
		**sale,
		"displayed_terms": _displayed_terms(displayed_terms, len(sale["items"])),
		"corrects_client_voucher_id": corrects,
	}
	if not sale["override_rate"]:
		value["items"] = [dict(row, rate=None) for row in sale["items"]]
	return value


def _payload_fingerprint(payload):
	material = {key: value for key, value in payload.items() if key != "printer_type"}
	return hashlib.sha256(_payload_json(material).encode()).hexdigest()


def request_for_key(key):
	return frappe.db.get_value(DOCTYPE, {"idempotency_key": key}, "*", as_dict=True)


def _locked(name):
	return frappe.db.get_value(DOCTYPE, name, "*", as_dict=True, for_update=True)


def _actor_active(user):
	return user and user != "Guest" and cint(frappe.db.get_value("User", user, "enabled")) == 1


def _verify_actor(user):
	if not _actor_active(user):
		frappe.throw(_("An active cashier account is required."), frappe.PermissionError)


def _status_url(client_id):
	return "/api/method/khitmee_ops.api.vouchers.get_sale_status?" + urlencode(
		{"client_voucher_id": client_id}
	)


def _status(row, *, replay=False):
	from khitmee_ops.api import vouchers

	frappe.local.response_headers["Cache-Control"] = "private, no-store"
	if not row or row.cashier != frappe.session.user or row.site != frappe.local.site:
		_response(404)
		return {"error": {"code": "not_found", "message": _("No sale was found for this request.")}}
	if replay and row.status in ACTIVE:
		_response(202)
	result = {
		"client_voucher_id": row.client_voucher_id,
		"request_id": row.name,
		"status": row.status,
		"accepted_at": get_datetime(row.accepted_at).isoformat(timespec="microseconds"),
		"pending_age_seconds": max(0, int((now_datetime() - get_datetime(row.accepted_at)).total_seconds())),
		"attempts": cint(row.attempts),
		"status_url": _status_url(row.client_voucher_id),
	}
	if row.status == "posted":
		doc = frappe.get_doc("Sales Invoice", row.invoice)
		vouchers._check_voucher_read_permission(doc)
		if cint(doc.docstatus) != 1:
			result["status"] = "needs_review"
			result["error"] = {
				"code": "cancelled",
				"message": vouchers._cancelled_voucher_message(doc.doctype, doc.name),
			}
		else:
			result.update(
				voucher_no=doc.name, receipt=vouchers._sale_response(doc, json.loads(row.payload)["printer_type"])
			)
	elif row.status in {"failed", "needs_review"}:
		code = row.error_code if row.error_code in FAILURES else "needs_review"
		result["error"] = {"code": code, "message": _(FAILURES[code])}
	return result


def _conflict():
	_response(409)
	return {
		"error": {
			"code": "idempotency_conflict",
			"message": _("Use a new client voucher ID for a different sale."),
		}
	}


def replay(row, fingerprint, sale, terms, corrects, legacy_fingerprint=None):
	_verify_actor(frappe.session.user)
	if not row.request_fingerprint or row.request_fingerprint not in (fingerprint, legacy_fingerprint):
		return _conflict()
	try:
		matches = row.payload_fingerprint == _payload_fingerprint(_request_payload(sale, terms, corrects))
	except (TypeError, ValueError):
		matches = False
	if not matches:
		return _conflict()
	return _status(row, replay=True)


def status(client_id):
	from khitmee_ops.api import vouchers

	_verify_actor(frappe.session.user)
	client_id = normalize_client_voucher_id(client_id)
	key = idempotency_key("sale", client_id, user=frappe.session.user)
	if row := request_for_key(key):
		return _status(row)
	existing = vouchers._lookup_idempotency(key)
	if existing and existing.reference_doctype == "Sales Invoice" and existing.reference_name:
		if doc := vouchers._load_idempotent_document(existing):
			frappe.local.response_headers["Cache-Control"] = "private, no-store"
			result = {
				"client_voucher_id": client_id,
				"request_id": None,
				"status": "posted",
				"accepted_at": None,
				"pending_age_seconds": None,
				"attempts": 0,
				"status_url": _status_url(client_id),
			}
			if cint(doc.docstatus) == 1:
				result.update(
					voucher_no=doc.name,
					receipt=vouchers._sale_response(doc, "voucher"),
				)
			else:
				result["status"] = "needs_review"
				result["error"] = {
					"code": "cancelled",
					"message": vouchers._cancelled_voucher_message(doc.doctype, doc.name),
				}
			return result
	return _status(None)


@frappe.whitelist(methods=["GET"])
def list_open_sales():
	_verify_actor(frappe.session.user)
	frappe.local.response_headers["Cache-Control"] = "private, no-store"
	rows = frappe.get_all(
		DOCTYPE,
		filters={
			"cashier": frappe.session.user,
			"site": frappe.local.site,
			"status": ["in", (*ACTIVE, "failed", "needs_review")],
		},
		fields=[
			"name",
			"cashier",
			"site",
			"client_voucher_id",
			"status",
			"accepted_at",
			"attempts",
			"error_code",
		],
		order_by="acceptance_sequence desc",
		limit=20,
	)
	return [_status(row) for row in rows]


def _wake(name):
	try:
		frappe.enqueue(
			post_next_sale, queue=QUEUE, timeout=JOB_TIMEOUT, enqueue_after_commit=True, request_id=name
		)
	except Exception:
		# The scheduler will find the committed row when the wake-up channel recovers.
		frappe.logger(__name__).warning("Could not schedule sale posting wake-up for %s", name, exc_info=True)


def _audit(row, status_value, **fields):
	audit = json.loads(row.audit)
	audit.append(
		{
			"status": status_value,
			"at": now_datetime().isoformat(),
			"actor": row.cashier,
			**{
				key: fields[key]
				for key in ("attempts", "invoice", "error_code")
				if fields.get(key) is not None
			},
		}
	)
	return _payload_json(audit)


def _update(row, status_value, **fields):
	frappe.db.set_value(
		DOCTYPE, row.name, {"status": status_value, "audit": _audit(row, status_value, **fields), **fields}
	)


def accept(key, fingerprint, sale, displayed_terms, corrects, legacy_fingerprint=None):
	from khitmee_ops.api import vouchers

	actor = frappe.session.user
	_verify_actor(actor)
	if (existing := vouchers._lookup_idempotency(key)) and existing.reference_name:
		return _historical_receipt(existing, fingerprint, sale, legacy_fingerprint)
	meta = vouchers._prepare_sale_metadata(
		sale["warehouse"], sale["customer"], sale["price_list"], sale["payment_mode"], sale["items"]
	)
	try:
		payload = _request_payload(sale, displayed_terms, corrects)
		payload_fingerprint = _payload_fingerprint(payload)
	except (TypeError, ValueError):
		frappe.throw(
			_("Include the displayed rate and amount for each item and the displayed payable total.")
		)
	correction = None
	if corrects:
		correction = request_for_key(idempotency_key("sale", corrects, user=actor))
		if not correction or correction.cashier != actor or correction.status != "failed":
			frappe.throw(_("The corrected sale must be a failed request owned by the cashier."))
	if frappe.db.transaction_writes:
		frappe.throw(_("Background sale acceptance requires a fresh transaction."))
	frappe.db.rollback()
	if not vouchers._reserve_idempotency_key(key, fingerprint):
		frappe.db.rollback()
		if row := request_for_key(key):
			return replay(row, fingerprint, sale, displayed_terms, corrects, legacy_fingerprint)
		return _historical_receipt(vouchers._lookup_idempotency(key), fingerprint, sale, legacy_fingerprint)
	# The independent admission series serializes this check without locking pending request rows.
	from frappe.model.naming import getseries

	sequence = getseries("KHM-SALE-ACCEPT-", 20)
	accepted = now_datetime()
	count, oldest = frappe.db.sql(
		"SELECT COUNT(*), MIN(accepted_at) FROM `tabKhitmee Sale Posting Request` WHERE status IN ('pending','posting')"
	)[0]
	limit = max(1, cint(frappe.conf.get("khitmee_sale_pending_limit", 8)))
	max_age = max(1, cint(frappe.conf.get("khitmee_sale_pending_max_age_s", 10)))
	if count >= limit or (oldest and (accepted - get_datetime(oldest)).total_seconds() >= max_age):
		frappe.db.rollback()
		_response(429)
		frappe.local.response_headers["Retry-After"] = "2"
		return {
			"error": {
				"code": "queue_full",
				"message": _("The posting queue is busy. Retry this sale in a moment."),
				"retry_after_seconds": 2,
			}
		}
	payload["currency"] = meta["customer_currency"] or meta["company_currency"]
	payload["company"] = meta["company"]
	row = frappe.get_doc(
		{
			"doctype": DOCTYPE,
			"cashier": actor,
			"site": frappe.local.site,
			"idempotency_key": key,
			"client_voucher_id": sale["client_voucher_id"],
			"request_fingerprint": fingerprint,
			"payload_fingerprint": payload_fingerprint,
			"status": "pending",
			"acceptance_sequence": sequence,
			"accepted_at": accepted,
			"business_date": accepted.date().isoformat(),
			"payload": _payload_json(payload),
			"corrects_request": correction.name if correction else None,
			"audit": _payload_json(
				[
					{
						"status": "pending",
						"at": accepted.isoformat(),
						"actor": actor,
						"fingerprint": fingerprint,
						"corrects": correction.name if correction else None,
					}
				]
			),
		}
	).insert(ignore_permissions=True)
	_wake(row.name)
	return _status(row, replay=True)


def _historical_receipt(existing, fingerprint, sale, legacy_fingerprint=None):
	from khitmee_ops.api import vouchers

	if existing and (not existing.request_fingerprint or existing.request_fingerprint not in (fingerprint, legacy_fingerprint)):
		return _conflict()
	if existing and existing.reference_doctype == "Sales Invoice" and existing.reference_name:
		if doc := vouchers._load_idempotent_document(existing):
			if existing.request_fingerprint != fingerprint and not vouchers._legacy_sale_matches(doc, sale):
				return _conflict()
			if cint(getattr(doc, "docstatus", 1)) != 1:
				_response(409)
				return {
					"error": {
						"code": "cancelled",
						"message": vouchers._cancelled_voucher_message(doc.doctype, doc.name),
					}
				}
			return vouchers._sale_response(doc, sale["printer_type"])
	_response(409)
	return {"error": {"code": "needs_review", "message": _(FAILURES["needs_review"])}}


def _oldest():
	rows = frappe.get_all(
		DOCTYPE,
		filters={"status": ["in", ACTIVE]},
		fields=["name", "status", "claim_until", "next_attempt_at"],
		order_by="acceptance_sequence asc",
		limit=1,
	)
	return rows[0] if rows else None


def _ready(row):
	if not row or row.status not in ACTIVE:
		return False
	deadline = row.claim_until if row.status == "posting" else row.next_attempt_at
	return not deadline or get_datetime(deadline) <= now_datetime()


def dispatch_pending_sales():
	# Recovery stays live even after new requests are routed back to synchronous posting.
	if _ready(row := _oldest()):
		_wake(row.name)


def _binding(row):
	from khitmee_ops.api import vouchers

	return vouchers._lookup_idempotency(row.idempotency_key, for_update=True)


def _unbound(row, binding):
	return binding and binding.request_fingerprint == row.request_fingerprint and not binding.reference_name


def _needs_review(row):
	_update(
		row,
		"needs_review",
		error_code="needs_review",
		claim_token=None,
		claim_until=None,
		next_attempt_at=None,
	)
	frappe.db.commit()
	frappe.logger(__name__).error("Counter sale request %s needs supervisor review", row.name)
	frappe.log_error(
		title="Counter sale requires supervisor review",
		message=f"Reconcile durable posting request {row.name} and its invoice binding before accepting payment.",
		reference_doctype=DOCTYPE,
		reference_name=row.name,
	)


def _claim():
	head = _oldest()
	frappe.db.rollback()
	if not _ready(head):
		return None
	row = _locked(head.name)
	if not _ready(row):
		frappe.db.rollback()
		return None
	if not _unbound(row, _binding(row)) or cint(row.attempts) >= MAX_ATTEMPTS:
		_needs_review(row)
		return None
	token = uuid4().hex
	_update(
		row,
		"posting",
		attempts=cint(row.attempts) + 1,
		claim_token=token,
		claim_until=now_datetime() + timedelta(seconds=CLAIM_SECONDS),
		next_attempt_at=None,
		error_code=None,
	)
	frappe.db.commit()
	return row, token


def _validate_terms(doc, payload):
	from khitmee_ops.api import vouchers

	terms = payload["displayed_terms"]
	if doc.currency != payload["currency"] or len(doc.items) != len(payload["items"]):
		raise PostingFailed("terms_changed")
	for index, (line, source) in enumerate(zip(doc.items, payload["items"], strict=True)):
		if (
			line.item_code != source["item_code"]
			or (source["uom"] and line.uom != source["uom"])
			or _decimal(line.qty) != _decimal(source["qty"])
			or _decimal(line.rate) != _decimal(terms["rates"][index])
			or _decimal(line.amount) != _decimal(terms["amounts"][index])
		):
			raise PostingFailed("terms_changed")
	if _decimal(vouchers._sales_invoice_payable_total(doc)) != _decimal(terms["total"]):
		raise PostingFailed("terms_changed")
	if payload["payment_mode"] and (
		len(doc.payments) != 1
		or doc.payments[0].mode_of_payment != payload["payment_mode"]
		or _decimal(doc.payments[0].amount) != _decimal(terms["total"])
	):
		raise PostingFailed("terms_changed")


def _post(request, token, payload):
	from khitmee_ops.api import vouchers
	from khitmee_ops.api.stock_locks import set_stock_retry_items, stock_retry_items

	previous_retry_items = stock_retry_items()
	retry_items = payload.get("stock_retry_items") or ()
	if retry_items:
		set_stock_retry_items(previous_retry_items | frozenset(retry_items))
	try:
		meta = vouchers._prepare_sale_metadata(
			payload["warehouse"],
			payload["customer"],
			payload["price_list"],
			payload["payment_mode"],
			payload["items"],
		)
		frappe.db.rollback()
		vouchers.clear_transaction_stock_locks()
		frappe.set_user(request.cashier)
		row = _locked(request.name)
		if not row or row.status != "posting" or row.claim_token != token or _ready(row):
			frappe.db.rollback()
			return
		if not _unbound(row, _binding(row)):
			_needs_review(row)
			return

		def check_scope(posting_date):
			if posting_date != str(get_datetime(row.business_date).date()):
				raise PostingFailed("period_closed")
			_verify_actor(row.cashier)
			vouchers._check_sale_permissions(payload["override_rate"])
			vouchers._validate_items(payload["items"])
			warehouse = vouchers._validate_warehouse(payload["warehouse"])
			vouchers._validate_sale_inputs(payload["customer"], payload["price_list"], payload["payment_mode"])
			if warehouse.company != payload["company"]:
				raise PostingFailed("terms_changed")

		doc = vouchers._create_sales_invoice(
			payload["client_voucher_id"],
			payload["warehouse"],
			payload["customer"],
			payload["price_list"],
			payload["items"],
			payload["payment_mode"],
			payload["override_rate"],
			prepared=meta,
			fresh_snapshot=True,
			check_scope=check_scope,
			allow_independent_series=False,
		)
		_validate_terms(doc, payload)
		vouchers._bind_reservation(row.idempotency_key, "Sales Invoice", doc.name)
		_update(row, "posted", invoice=doc.name, claim_token=None, claim_until=None)
		frappe.db.commit()
	finally:
		set_stock_retry_items(previous_retry_items)


def _failure_code(error):
	from khitmee_ops.api.stock_locks import StockLockRestart

	if isinstance(error, PostingFailed):
		return error.code
	if isinstance(error, frappe.PermissionError):
		return "access_denied"
	if isinstance(error, StockLockRestart) or type(error).__name__ in {
		"QueryDeadlockError",
		"QueryTimeoutError",
		"OperationalError",
		"ConnectionError",
	}:
		return None
	if type(error).__name__ in {
		"NegativeStockError",
		"InsufficientStockError",
		"SerialNoNotExistsInWarehouseError",
	}:
		return "stock_unavailable"
	if type(error).__name__ in {
		"ClosedAccountingPeriod",
		"FiscalYearError",
		"StockFreezeError",
		"StockFrozenError",
		"AccountingPeriodClosedError",
	}:
		return "period_closed"
	if isinstance(error, frappe.ValidationError):
		return "validation_failed"
	return "needs_review"


def _record_failure(name, token, code, *, retry_items=None):
	row = _locked(name)
	if (
		not row
		or row.status != "posting"
		or row.claim_token != token
		or (getattr(row, "claim_until", None) is not None and _ready(row))
	):
		frappe.db.rollback()
		return 0
	if (
		not _unbound(row, _binding(row))
		or code == "needs_review"
		or (code is None and cint(row.attempts) >= MAX_ATTEMPTS)
	):
		_needs_review(row)
		return 0
	if code:
		_update(row, "failed", error_code=code, claim_token=None, claim_until=None)
		frappe.db.commit()
		return 0
	delay = 2 ** cint(row.attempts)
	extra_fields = {}
	if retry_items and getattr(row, "payload", None):
		payload_data = json.loads(row.payload)
		merged = sorted(set(payload_data.get("stock_retry_items") or ()) | {str(item) for item in retry_items if item})
		if merged:
			payload_data["stock_retry_items"] = merged
			extra_fields["payload"] = _payload_json(payload_data)
	_update(
		row,
		"pending",
		claim_token=None,
		claim_until=None,
		next_attempt_at=now_datetime() + timedelta(seconds=delay),
		**extra_fields,
	)
	frappe.db.commit()
	return delay


def post_next_sale(request_id):
	"""Use the wake-up only as a signal. The durable head chooses the sale."""
	from khitmee_ops.api.stock_locks import StockLockRestart

	if not request_id:
		return
	claim = _claim()
	if claim is None:
		dispatch_pending_sales()
		return
	request, token = claim
	prior_actor = frappe.session.user
	delay = 0
	try:
		if request.site != frappe.local.site:
			raise PostingFailed("needs_review")
		frappe.set_user(request.cashier)
		_post(request, token, json.loads(request.payload))
	except Exception as error:
		frappe.db.rollback()
		code = _failure_code(error)
		if code == "needs_review":
			frappe.logger(__name__).exception("Posting request %s failed", request.name)
		if isinstance(error, StockLockRestart):
			delay = _record_failure(request.name, token, code, retry_items=error.items)
		else:
			delay = _record_failure(request.name, token, code)
	finally:
		frappe.set_user(prior_actor)
	if delay:
		time.sleep(delay)
	dispatch_pending_sales()
