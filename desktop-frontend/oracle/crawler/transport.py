"""One Desk session, paced requests, and a fail-closed browser request policy."""

from dataclasses import dataclass, field
from datetime import date, datetime, timezone
from email.utils import parsedate_to_datetime
import json
from pathlib import Path
import re
import time
from urllib.parse import parse_qs, quote, unquote, urljoin, urlsplit


ENV_PATH = Path("E:/Khitmee-ERPNext/desktop-frontend/dist/Khitmee-Desktop-win64/khitmee.env")
LOGIN = "/api/method/login"
READ_METHODS = frozenset("""
    frappe.auth.get_logged_user
    frappe.client.get_count
    frappe.client.get
    frappe.client.get_doc_permissions
    frappe.client.get_list
    frappe.client.get_value
    frappe.core.doctype.session_default_settings.session_default_settings.get_session_default_values
    frappe.desk.calendar.get_events
    frappe.desk.desk_page.getpage
    frappe.desk.desktop.get_workspace_sidebar_items
    frappe.desk.desktop.get_desktop_page
    frappe.desk.desktop.get_desktop_settings
    frappe.desk.doctype.dashboard_chart.dashboard_chart.get
    frappe.desk.doctype.dashboard_chart.dashboard_chart.get_dashboard_chart_data
    frappe.desk.doctype.dashboard_chart_source.dashboard_chart_source.get_config
    frappe.desk.doctype.kanban_board.kanban_board.get_kanban_board
    frappe.desk.doctype.kanban_board.kanban_board.get_kanban_boards
    frappe.desk.doctype.kanban_board.kanban_board.get_cards
    frappe.desk.doctype.kanban_board.kanban_board.get_kanban_board_data
    frappe.desk.doctype.kanban_board.kanban_board.get_kanban_column_page
    frappe.desk.form.load.getdoctype
    frappe.desk.form.load.getdoc
    frappe.desk.form.load.get_docinfo
    frappe.desk.form.load.get_user_info_for_viewers
    frappe.desk.form.utils.get_link_options
    frappe.desk.form.utils.get_next
    frappe.desk.form.utils.get_pdf_link
    frappe.desk.form.utils.get_users
    frappe.desk.form.linked_with.get_linked_doctypes
    frappe.desk.form.linked_with.get_linked_docs
    frappe.desk.listview.get_count
    frappe.desk.listview.get_group_by_count
    frappe.desk.listview.get_list_settings
    frappe.desk.listview.get_settings
    frappe.desk.query_report.get_script
    frappe.desk.query_report.get_report_filters
    frappe.desk.query_report.get_reference_report
    frappe.desk.query_report.run
    frappe.desk.reportview.get
    frappe.desk.reportview.get_list
    frappe.desk.reportview.get_count
    frappe.desk.reportview.get_filters
    frappe.desk.reportview.get_sidebar_stats
    frappe.desk.reportview.get_match_cond
    frappe.desk.search.search_link
    frappe.desk.search.search_widget
    frappe.desk.search.get_link_title
    frappe.desk.treeview.get_children
    frappe.desk.notifications.get_notifications
    frappe.desk.doctype.notification_log.notification_log.get_notification_logs
    frappe.boot.get_bootinfo
    frappe.desk.page.setup_wizard.setup_wizard.get_setup_stages
    frappe.desk.page.setup_wizard.setup_wizard.load_languages
    frappe.desk.page.user_profile.user_profile.get_profile_info
    frappe.printing.page.print.print.get_print_settings_to_show
    frappe.printing.page.print.print.get_print_styles
    frappe.www.printview.get_html_and_style
    frappe.utils.print_format.get_print_formats
    erpnext.accounts.utils.get_children
    erpnext.accounts.doctype.account.account.get_root_company
    erpnext.accounts.doctype.accounting_dimension.accounting_dimension.get_dimensions
    erpnext.stock.doctype.warehouse.warehouse.get_children
    erpnext.stock.utils.get_children
""".split())


class CrawlError(RuntimeError):
    pass


@dataclass(frozen=True)
class Credentials:
    url: str = field(repr=False)
    user: str = field(repr=False)
    password: str = field(repr=False)

    @classmethod
    def load(cls):
        keys = ("KHITMEE_ERP_URL", "KHITMEE_ERP_USER", "KHITMEE_ERP_PASS")
        values = {}
        for line in ENV_PATH.read_text(encoding="utf-8-sig").splitlines():
            key, _, value = line.partition("=")
            if key.strip() in keys:
                values[key.strip()] = value.strip()
        if not all(values.get(key) for key in keys):
            raise CrawlError("The credential file is missing a required value")
        url = urlsplit(values[keys[0]])
        if url.scheme not in {"https", "http"} or not url.hostname or url.username or url.path.rstrip("/") or url.query or url.fragment:
            raise CrawlError("The ERP URL must be an HTTP(S) origin")
        return cls(values[keys[0]].rstrip("/"), values[keys[1]], values[keys[2]])


def decode_value(value):
    try:
        return json.loads(value)
    except (ValueError, TypeError):
        return value


def request_arguments(url, body, content_type):
    def form(text):
        return {key: decode_value(values[0]) if len(values) == 1 else list(map(decode_value, values))
                for key, values in parse_qs(text, keep_blank_values=True).items()}

    query = form(urlsplit(url).query)
    if not body:
        return query, {}
    if "application/json" in content_type:
        parsed = decode_value(body)
        return (query, parsed) if isinstance(parsed, dict) else (query, None)
    if "application/x-www-form-urlencoded" in content_type:
        return query, form(body)
    return query, None


def request_allowed(method, path, query, body, resource_type):
    if body is None or method not in {"GET", "HEAD", "POST"}:
        return False
    if any(key.lower() in {"_method", "method"} for key in (*query, *body)):
        return False
    prefix = "/api/method/"
    if path.startswith(prefix):
        rpc = path.removeprefix(prefix)
        if rpc not in READ_METHODS:
            return False
        if rpc == "frappe.desk.query_report.run":
            filters = [args["filters"] for args in (query, body) if "filters" in args]
            if len(filters) != 1 or not bounded_report(filters[0]):
                return False
        return all("cmd" not in args or args["cmd"] == rpc for args in (query, body))
    if "cmd" in query or "cmd" in body or method == "POST":
        return False
    if path.startswith("/api/resource/"):
        return resource_type in {"xhr", "fetch"}
    if resource_type == "document":
        return path in {"/app", "/desk", "/printview"} or path.startswith(("/app/", "/desk/"))
    return path.startswith("/assets/") and resource_type in {"script", "stylesheet", "image", "font", "media", "fetch", "xhr"}


def bounded_report(filters):
    # A single unbounded report can monopolize the shared backend despite pacing.
    if not isinstance(filters, dict):
        return False
    try:
        start = date.fromisoformat(filters["from_date"])
        end = date.fromisoformat(filters["to_date"])
    except (KeyError, TypeError, ValueError):
        return False
    return 0 <= (end - start).days <= 31


def argument_types(values):
    names = {str: "string", list: "array", dict: "object", float: "number",
             int: "integer", bool: "boolean", type(None): "null"}
    return {key: names.get(type(value), "unknown") for key, value in values.items()
            if re.fullmatch(r"[A-Za-z_][A-Za-z_0-9]{0,63}", key)}


def request_path(path):
    if path.startswith("/api/method/") and path.removeprefix("/api/method/") in READ_METHODS:
        return path
    if path.startswith("/api/resource/"):
        return "/api/resource/{doctype}" + ("/{document}" if len(path.split("/")) > 4 else "")
    if path.startswith("/api/"):
        return "/api/{unclassified}"
    if path == "/printview":
        return path
    return "/desk/{route}"


class Pacer:
    def __init__(self, interval=0.35):
        self.interval = interval
        self.next_request = 0.0

    def run(self, send, attempts=5, wait=None):
        wait = wait or time.sleep
        for attempt in range(attempts):
            wait(max(0.0, self.next_request - time.monotonic()))
            self.next_request = time.monotonic() + self.interval
            response = send()
            if response.status != 429 or attempt == attempts - 1:
                return response
            header = response.headers.get("retry-after", "")
            response.dispose()
            try:
                delay = float(header)
            except ValueError:
                try:
                    delay = (parsedate_to_datetime(header) - datetime.now(timezone.utc)).total_seconds()
                except (TypeError, ValueError, OverflowError):
                    delay = 0
            if delay > 30:
                raise CrawlError("Server requested a cooldown longer than 30 seconds")
            wait(max(1.0 * 2**attempt, delay))


class Desk:
    def __init__(self, playwright, credentials, headed=False):
        self.credentials = credentials
        self.origin = urlsplit(credentials.url).netloc
        self.scheme = urlsplit(credentials.url).scheme
        self.pacer = Pacer()
        self.calls = None
        self.write_permission = None
        self.cooldown = False
        self.blocked = set()
        self.browser = playwright.chromium.launch(channel="msedge", headless=not headed)
        auth = playwright.request.new_context(base_url=credentials.url)
        try:
            response = self.pacer.run(lambda: auth.post(
                LOGIN, form={"usr": credentials.user, "pwd": credentials.password},
                max_redirects=0, timeout=15000,
            ))
            if not response.ok or not any(cookie["name"] == "sid" and cookie["value"] != "Guest"
                                          for cookie in auth.storage_state()["cookies"]):
                raise CrawlError(f"Desk sign-in failed (HTTP {response.status})")
            self.context = self.browser.new_context(
                storage_state=auth.storage_state(), base_url=credentials.url,
                service_workers="block", accept_downloads=False,
                viewport={"width": 1366, "height": 900}, reduced_motion="reduce",
            )
        except BaseException:
            self.browser.close()
            raise
        finally:
            auth.dispose()
        self.context.route("**/*", self.intercept)
        self.context.route_web_socket("**/*", lambda socket: socket.close())
        self.page = self.context.new_page()
        self.page.set_default_timeout(3500)

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.context.unroute_all(behavior="ignoreErrors")
        self.browser.close()

    def intercept(self, route):
        request = route.request
        url = urlsplit(request.url)
        path = unquote(url.path)
        query, body = request_arguments(request.url, request.post_data, request.headers.get("content-type", ""))
        permitted_write = (self.write_permission is not None and request.resource_type in {"xhr", "fetch"}
                           and self.write_permission(request.method, path, query, body))
        allowed = ((url.scheme, url.netloc) == (self.scheme, self.origin) and
                   (permitted_write or request_allowed(request.method, path, query, body, request.resource_type)))
        if not allowed:
            if path.startswith("/api/method/"):
                rpc = path.removeprefix("/api/method/")
                if re.fullmatch(r"(?:frappe|erpnext|khitmee_ops)\.[a-zA-Z_.]{1,110}", rpc):
                    self.blocked.add(rpc)
            if self.calls is not None and path.startswith("/api/"):
                self.calls.append(self.describe(request.method, path, query, body, "blocked"))
            route.abort()
            return
        if path.startswith("/assets/"):
            route.continue_()
            return
        try:
            response = self.pacer.run(lambda: route.fetch(max_redirects=0, timeout=15000))
            try:
                if 300 <= response.status < 400 and response.status != 304:
                    destination = urlsplit(urljoin(request.url, response.headers.get("location", "")))
                    redirected_query, _ = request_arguments(destination.geturl(), None, "")
                    if ((destination.scheme, destination.netloc) != (self.scheme, self.origin)
                            or not request_allowed("GET", unquote(destination.path),
                                                   redirected_query, {}, "document")
                            or request.resource_type != "document"):
                        route.abort()
                        return
                if self.calls is not None:
                    evidence = self.describe(request.method, path, query, body, response.status)
                    if permitted_write:
                        evidence["path"] = path
                    self.calls.append(evidence)
                route.fulfill(response=response)
            finally:
                response.dispose()
        except CrawlError:
            self.cooldown = True
            route.abort()
        except Exception:
            if self.calls is not None:
                self.calls.append(self.describe(request.method, path, query, body, "failed"))
            route.abort()

    @staticmethod
    def describe(method, path, query, body, status):
        return {"method": method, "path": request_path(path), "query": argument_types(query),
                "form": argument_types(body or {}), "status": status}

    def get_json(self, path, params):
        query = {key: json.dumps(value) if isinstance(value, (dict, list)) else value
                 for key, value in params.items()}
        if not request_allowed("GET", unquote(path), query, {}, "fetch"):
            raise CrawlError("Discovery requested an unapproved endpoint")
        response = self.pacer.run(lambda: self.context.request.get(
            path, params=query, max_redirects=0, timeout=15000,
        ))
        try:
            return response.json() if response.ok else {}
        finally:
            response.dispose()

    def rows(self, doctype, **params):
        return self.get_json("/api/resource/" + quote(doctype, safe=""), params).get("data", [])
