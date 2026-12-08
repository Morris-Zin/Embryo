"""Shared Oracle Tape request keys, redaction, and content-addressed storage."""

import hashlib
from decimal import Decimal
from html import unescape
import json
from pathlib import Path
import re
from tempfile import NamedTemporaryFile
from urllib.parse import parse_qsl, quote, unquote, urlsplit
import zlib

SCHEMA = 1
REDACTED = "[redacted]"
SECRET_NAMES = {
    "authorization", "proxyauthorization", "cookie", "cookies", "setcookie",
    "sid", "sessionid", "sessiontoken", "csrftoken", "xfrappecsrftoken", "xcsrftoken",
    "pwd", "password", "newpassword", "oldpassword", "apikey", "apisecret",
    "accesstoken", "refreshtoken", "clientsecret", "secretkey", "encryptionkey",
}
SECRET_FIELD = re.compile(
    r"""(?i)((?:["']?(?:csrf[_-]?token|session[_-]?(?:id|token)|sid|pwd|password|api[_-]?(?:key|secret)|"""
    r"""(?:access|refresh)[_-]?token|client[_-]?secret|encryption[_-]?key)["']?)\s*[:=]\s*)(["'])(.*?)(\2)"""
)
SESSION_ARGUMENTS = {"csrftoken", "xfrappecsrftoken", "xcsrftoken", "sid", "sessionid", "sessiontoken"}
TIMESTAMP_ARGUMENTS = {"creation", "modified", "modifiedon", "timestamp", "ts"}
READ_RPC = frozenset("""
frappe.auth.get_logged_user
frappe.client.get
frappe.client.get_doc_permissions
frappe.client.get_list
frappe.client.get_value
frappe.client.is_document_amended
frappe.client.validate_link_and_fetch
frappe.core.doctype.session_default_settings.session_default_settings.get_session_default_values
frappe.defaults.get_user_default
frappe.desk.desktop.get_desktop_page
frappe.desk.desktop.get_workspace_sidebar_items
frappe.desk.calendar.get_events
frappe.desk.doctype.dashboard_chart.dashboard_chart.get
frappe.desk.doctype.kanban_board.kanban_board.get_kanban_board_data
frappe.desk.doctype.kanban_board.kanban_board.get_kanban_boards
frappe.desk.doctype.kanban_board.kanban_board.get_kanban_column_page
frappe.desk.doctype.notification_log.notification_log.get_notification_logs
frappe.desk.doctype.number_card.number_card.get_percentage_difference
frappe.desk.doctype.number_card.number_card.get_result
frappe.desk.doctype.tag.tag.get_tags
frappe.desk.form.assign_to.get
frappe.desk.form.load.getdoc
frappe.desk.form.load.getdoctype
frappe.desk.form.load.get_docinfo
frappe.desk.form.linked_with.get_linked_docs
frappe.desk.form.linked_with.get_linked_docs_to_delete
frappe.desk.form.linked_with.get_linked_doctypes
frappe.desk.form.linked_with.get_submitted_linked_docs
frappe.desk.listview.get_list_settings
frappe.desk.page.setup_wizard.setup_wizard.load_user_details
frappe.desk.notifications.get_open_count
frappe.desk.query_report.get_script
frappe.desk.reportview.get
frappe.desk.reportview.get_count
frappe.desk.reportview.get_list
frappe.desk.search.get_link_title
frappe.desk.search.search_link
frappe.desk.treeview.get_children
frappe.email.get_contact_list
frappe.model.utils.user_settings.get
frappe.printing.page.print.print.get_print_styles
frappe.printing.page.print.print.get_print_settings_to_show
frappe.utils.print_format.download_pdf
frappe.www.printview.get_html_and_style
erpnext.accounts.doctype.pricing_rule.pricing_rule.apply_pricing_rule
erpnext.accounts.party.get_party_details
erpnext.accounts.utils.get_account_balances_coa
erpnext.accounts.utils.get_fiscal_year
erpnext.accounts.doctype.account.account.get_children
erpnext.controllers.accounts_controller.get_default_taxes_and_charges
erpnext.controllers.taxes_and_totals.get_round_off_applicable_accounts
erpnext.controllers.taxes_and_totals.get_rounding_tax_settings
erpnext.selling.doctype.customer.customer_overview.get_customer_companies
erpnext.selling.doctype.party_specific_item.party_specific_item.get_frequently_ordered_items
erpnext.selling.doctype.party_specific_item.party_specific_item.get_party_specific_items
erpnext.setup.doctype.company.company.get_default_company_address
erpnext.selling.doctype.sales_order.sales_order.get_stock_reservation_status
erpnext.stock.dashboard.item_dashboard.get_data
erpnext.stock.dashboard_chart_source.stock_value_by_item_group.stock_value_by_item_group.get
erpnext.stock.doctype.stock_settings.stock_settings.get_enable_stock_uom_editing
erpnext.stock.doctype.warehouse.warehouse.get_children
erpnext.stock.get_item_details.apply_price_list
erpnext.stock.get_item_details.get_item_tax_template
khitmee_ops.api.transaction_preview.recalculate
""".split())
CLIENT_BOOKKEEPING = {
    "/api/method/frappe.model.utils.user_settings.save",
    "/api/method/frappe.desk.doctype.route_history.route_history.deferred_insert",
}
FIXTURE_SUFFIX = re.compile(r"(?i)\be2e-(?:tape-)?[0-9a-f]{12}\b")
QUILL_PLAIN = re.compile(r'<div class="ql-editor read-mode"><p>([^<>]*)</p></div>')
SAVEDOCS = "/api/method/frappe.desk.form.save.savedocs"
TRANSACTION_PREVIEW = "/api/method/khitmee_ops.api.transaction_preview.recalculate"
RANDOM_ARGUMENTS = {
    "clientid", "clientvoucherid", "idempotencykey", "idempotentkey", "nonce", "requestid",
    "transactionid", "uuid",
}
RANDOM_NAME = re.compile(
    r"""(?i)(?:[0-9a-f]{8}-[0-9a-f]{4}-[1-5][0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}|[0-9a-f]{24,})"""
)
FRAPPE_TIMESTAMP = re.compile(r"^\d{4}-\d{2}-\d{2}(?:[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?)?$")


def compact_key(key):
    return re.sub(r"[^a-z0-9]", "", key.lower())


def normalize_volatile(value, key=""):
    if isinstance(value, dict):
        return {
            item_key: normalize_volatile(item, item_key)
            for item_key, item in value.items()
            if compact_key(item_key) not in SESSION_ARGUMENTS and item_key != "__last_sync_on"
        }
    if isinstance(value, list):
        return [normalize_volatile(item, key) for item in value]
    compact = compact_key(key)
    if isinstance(value, str):
        if compact in RANDOM_ARGUMENTS or compact.endswith(("nonce", "uuid")):
            return "[random]" if value else value
        if compact in {"id", "name"} and RANDOM_NAME.fullmatch(value):
            return "[random]"
        if (compact in TIMESTAMP_ARGUMENTS or compact.endswith("timestamp")) and FRAPPE_TIMESTAMP.match(value):
            return "[timestamp]"
    if isinstance(value, (int, float)) and (compact in TIMESTAMP_ARGUMENTS or compact.endswith("timestamp")):
        return "[timestamp]"
    if isinstance(value, float) and value.is_integer():
        return int(value)
    return value


def canonical_json(value):
    return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":"), allow_nan=False).encode()


def digest(data):
    return hashlib.sha256(data).hexdigest()


def is_secret(key):
    return re.sub(r"[^a-z0-9]", "", key.lower()) in SECRET_NAMES


def redact_text(value, secrets=()):
    for secret in secrets:
        if secret and secret in value:
            value = value.replace(secret, REDACTED)
    return SECRET_FIELD.sub(lambda match: match[1] + match[2] + REDACTED + match[4], value)


def redact(value, secrets=()):
    if isinstance(value, dict):
        return {key: REDACTED if is_secret(key) else redact(item, secrets) for key, item in value.items()}
    if isinstance(value, list):
        return [redact(item, secrets) for item in value]
    if isinstance(value, str):
        return redact_text(value, secrets)
    return value


def normalize_argument(value):
    if isinstance(value, str) and value[:1] in ("{", "["):
        try:
            return json.loads(value)
        except ValueError:
            pass
    # Form fields, query parameters, and JSON scalar arguments share wire values.
    if value is None or isinstance(value, (bool, int, float)):
        return canonical_json(value).decode()
    return value


def argument_pairs(pairs):
    values = {}
    repeated = set()
    for key, value in pairs:
        if key in repeated:
            values[key].append(value)
        elif key in values:
            repeated.add(key)
            values[key] = [values[key], value]
        else:
            values[key] = value
    return values


def read_method(method, path):
    # Frappe exposes read-only whitelisted methods through either transport;
    # Desk and the native client have historically chosen different ones.
    if method not in {"GET", "POST"} or not path.startswith("/api/method/"):
        return method
    leaf = path.rsplit(".", 1)[-1]
    return "READ" if leaf.startswith(("get", "list", "search")) else method


def read_request(key):
    path = key["path"]
    if path.startswith("/api/method/"):
        rpc = path.removeprefix("/api/method/")
        return (key["method"] in {"GET", "POST", "READ"}
                and rpc in READ_RPC | {
                    "frappe.client.get_single_value",
                    "frappe.desk.doctype.dashboard_chart_source.dashboard_chart_source.get_config",
                    "frappe.desk.page.setup_wizard.setup_wizard.load_languages",
                    "frappe.desk.page.setup_wizard.setup_wizard.load_user_details",
                    "frappe.desk.query_report.run",
                    "frappe.desk.doctype.tag.tag.get_tags_list_for_awesomebar",
                    "frappe.desk.desk_page.getpage",
                    "frappe.desk.link_preview.get_preview_data",
                    "erpnext.stock.doctype.item.item.get_item_prices",
                    "erpnext.stock.doctype.inventory_dimension.inventory_dimension.get_inventory_dimensions",
                    "erpnext.accounts.doctype.accounting_dimension.accounting_dimension.get_dimensions",
                    "erpnext.accounts.utils.get_children",
                    "erpnext.accounts.utils.get_company_default",
                    "erpnext.manufacturing.doctype.manufacturing_settings.manufacturing_settings.is_material_consumption_enabled",
                })
    return key["method"] in {"GET", "HEAD"}


def live_read(method, key):
    """Only explicitly reviewed RPC reads may be sent to the live oracle."""
    path = key["path"]
    if path.startswith("/api/method/"):
        return method in {"GET", "POST"} and path.removeprefix("/api/method/") in READ_RPC
    return method == "GET" and (path in {"/app", "/desk", "/desktop"}
                                or path.startswith("/api/resource/")
                                or path.startswith(("/assets/frappe/icons/", "/assets/erpnext/icons/")))


def match_key(key, fixture_id=None):
    """Apply matching rules to both legacy tape keys and incoming requests."""
    path = key["path"]
    args = dict(key["args"])
    if path == "/api/method/frappe.desk.form.load.getdoctype":
        # Omitting with_parent and passing an explicit false value are equivalent.
        if args.get("with_parent") in ("0", "false", ""):
            del args["with_parent"]
    if path in {"/api/method/frappe.desk.query_report.run", "/api/method/frappe.client.is_document_amended"}:
        key = {**key, "method": "READ"}
    if path == SAVEDOCS and isinstance(args.get("doc"), dict):
        args["doc"] = normalize_saved_doc(args["doc"])
    return {**key, "path": normalize_fixture_suffix(path, fixture_id),
            "args": normalize_volatile(normalize_fixture_suffix(args, fixture_id))}


def normalize_saved_doc(doc):
    fields = {key: value for key, value in doc.items()
              if value is not None and key not in {"__onload", "__last_sync_on"}}
    if fields.get("doctype") == "Sales Order":
        # Save regenerates both strings from the numeric totals.
        for key in ("in_words", "base_in_words"):
            fields.pop(key, None)
    if fields.get("doctype") == "Sales Order Item":
        # Gross profit is recalculated on save. The remaining fields are
        # local form and pricing-rule state, rather than persisted inputs.
        for key in ("gross_profit", "__unsaved", "_mapped_discount_inclusive_amount", "child_docname", "has_margin"):
            fields.pop(key, None)
    if fields.get("parentfield"):
        name = str(fields.get("name", ""))
        if str(fields.get("__islocal")) == "1" or name.startswith("new-"):
            for key in ("name", "owner", "__islocal", "__unedited"):
                fields.pop(key, None)
        elif FIXTURE_SUFFIX.fullmatch(str(fields.get("parent", ""))) and re.fullmatch(r"[a-z0-9]{10}", name):
            fields["name"] = "[child-row]"
        if fields.get("doctype") == "Item Barcode" and fields.get("barcode_type") == "":
            fields.pop("barcode_type")
    description = fields.get("description")
    if isinstance(description, str) and (match := QUILL_PLAIN.fullmatch(description)):
        fields["description"] = unescape(match[1]).rstrip()
    for key, value in fields.items():
        if isinstance(value, list) and all(isinstance(item, dict) for item in value):
            fields[key] = [normalize_saved_doc(item) for item in value]
        elif type(value) in {int, float}:
            # Frappe's web form serializes document numbers as strings.
            fields[key] = format(Decimal(str(value)).normalize(), "f")
    return fields


def normalize_fixture_suffix(value, fixture_id=None):
    if isinstance(value, dict):
        return {key: normalize_fixture_suffix(item, fixture_id) for key, item in value.items()}
    if isinstance(value, list):
        return [normalize_fixture_suffix(item, fixture_id) for item in value]
    if isinstance(value, str):
        def replace(match):
            prefix, suffix = match[0][:-12], match[0][-12:]
            if fixture_id is None or fixture_id.casefold() == suffix.casefold():
                return prefix.lower() + "[fixture]"
            return match[0]
        return FIXTURE_SUFFIX.sub(replace, value)
    return value


def request_key(method, url, body=b"", content_type="", secrets=()):
    parsed = urlsplit(url)
    path = "/".join(quote(unquote(segment), safe=":@!$&'()*+,;=-._~") for segment in parsed.path.split("/"))
    query = argument_pairs(parse_qsl(parsed.query, keep_blank_values=True))
    query.pop("_", None)
    args = {}
    if body:
        if "json" in content_type:
            try:
                data = json.loads(body)
                args = data if isinstance(data, dict) else {"$body": data}
            except ValueError:
                args = {"$raw": digest(body)}
        elif "application/x-www-form-urlencoded" in content_type:
            args = argument_pairs(parse_qsl(body.decode("utf-8", "replace"), keep_blank_values=True))
        else:
            args = {"$raw": digest(body)}
    query = {key: normalize_argument(value) for key, value in query.items()}
    args = {key: normalize_argument(value) for key, value in args.items()}
    # Preserve conflicting inputs instead of choosing which value Frappe would use.
    conflict = {key: {"$query": query[key], "$body": args[key]}
                for key in query.keys() & args.keys() if query[key] != args[key]}
    normalized = normalize_volatile({**query, **args, **conflict})
    if parsed.path.startswith("/api/method/") and normalized.get("cmd") == unquote(parsed.path[12:]):
        del normalized["cmd"]
    return redact({
        "method": read_method(method.upper(), path or "/"), "path": path or "/", "args": normalized,
    }, secrets)


def response_body(body, content_type, secrets=()):
    if "json" in content_type:
        try:
            return canonical_json(redact(json.loads(body), secrets))
        except ValueError:
            pass
    if content_type.startswith("text/") or any(kind in content_type for kind in ("javascript", "json", "xml")):
        return redact_text(body.decode("utf-8", "replace"), secrets).encode()
    # Remove literal session material even in unknown content types.
    for secret in secrets:
        if secret:
            body = body.replace(secret.encode(), REDACTED.encode())
    return body


def atomic_write(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    with NamedTemporaryFile(dir=path.parent, delete=False) as stream:
        temporary = Path(stream.name)
        stream.write(data)
    try:
        temporary.replace(path)
    finally:
        temporary.unlink(missing_ok=True)


class Store:
    def __init__(self, root):
        self.root = Path(root)

    def put(self, kind, data):
        identifier = digest(data)
        path = self.path(kind, identifier)
        if not path.exists():
            atomic_write(path, zlib.compress(data) if kind == "http" else data)
        return identifier

    def path(self, kind, identifier):
        if not re.fullmatch(r"[0-9a-f]{64}", identifier):
            raise ValueError("Invalid tape content digest")
        directory, extension = {"http": ("http", "z"), "png": ("images", "png"),
                                "tape": ("tapes", "json")}[kind]
        return self.root / directory / f"{identifier}.{extension}"

    def read(self, kind, identifier):
        data = self.path(kind, identifier).read_bytes()
        if kind == "http":
            data = zlib.decompress(data)
        if digest(data) != identifier:
            raise ValueError(f"Corrupt tape {kind} object {identifier}")
        return data

    def write_manifest(self, oracle, scenarios, failures):
        manifest = {"schema": SCHEMA, "oracle": oracle, "oracle_key": digest(canonical_json(oracle)),
                    "scenarios": scenarios, "failures": failures}
        atomic_write(self.root / "manifest.json", canonical_json(manifest) + b"\n")
        return manifest

    def manifest(self):
        manifest = json.loads((self.root / "manifest.json").read_bytes())
        if manifest["schema"] != SCHEMA or manifest["oracle_key"] != digest(canonical_json(manifest["oracle"])):
            raise ValueError("Unsupported or corrupt Oracle Tape manifest")
        return manifest

    def tape(self, identifier):
        tape = json.loads(self.read("tape", identifier))
        if tape["schema"] != SCHEMA:
            raise ValueError("Unsupported Oracle Tape schema")
        return tape
