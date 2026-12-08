"""Session-authenticated REST readback and disposable Item fixtures."""

from __future__ import annotations

from contextlib import contextmanager
from dataclasses import dataclass, field
from datetime import date, datetime, timedelta
from html import unescape
from http.cookiejar import CookieJar
import json
from pathlib import Path
import re
import time
from urllib.error import HTTPError, URLError
from urllib.parse import quote, urlencode
from urllib.request import HTTPCookieProcessor, Request, build_opener
from zoneinfo import ZoneInfo


FIXTURE_ID = re.compile(r"e2e-(?:parity-)?[a-f0-9]{12}", re.IGNORECASE)
TODO_FIXTURE_ID = re.compile(FIXTURE_ID.pattern + r"(?:-[a-z]+)?", re.IGNORECASE)


@dataclass(frozen=True)
class Credentials:
    url: str
    user: str
    password: str = field(repr=False)

    @classmethod
    def load(cls, path: Path, url: str | None = None) -> Credentials:
        values = {}
        for line in path.read_text(encoding="utf-8-sig").splitlines():
            key, separator, value = line.strip().partition("=")
            if separator and key in {"KHITMEE_ERP_URL", "KHITMEE_ERP_USER", "KHITMEE_ERP_PASS"}:
                values[key] = value.strip()
        try:
            result = cls(
                (url or values["KHITMEE_ERP_URL"]).rstrip("/"),
                values["KHITMEE_ERP_USER"],
                values["KHITMEE_ERP_PASS"],
            )
        except KeyError as error:
            raise ValueError(f"Missing {error.args[0]} in {path}") from None
        if not all((result.url, result.user, result.password)):
            raise ValueError("Bench URL, username and password must be non-empty")
        return result


def plain_text(value):
    return unescape(re.sub(r"<[^>]*>", "", value or "")).strip()


class BenchError(RuntimeError):
    def __init__(self, method, path, status, reason=None):
        self.status = status
        super().__init__(f"{method} {path}: HTTP {status}" + (f" ({reason})" if reason else ""))


def rate_limit_delay(error, attempt, *, login=False):
    headers = getattr(error, "headers", None)
    retry_after = headers.get("Retry-After") if headers else None
    if retry_after:
        try:
            return min(float(retry_after), 20.0)
        except ValueError:
            pass
    if login:
        return min(2.0 ** attempt, 15.0)
    return min(0.25 * (attempt + 1), 1.5)


class Bench:
    def __init__(self, credentials: Credentials):
        self.url = credentials.url
        self.cookie_jar = CookieJar()
        self.session = build_opener(HTTPCookieProcessor(self.cookie_jar))
        self.csrf = None
        self.item_defaults = None
        self.request(
            "POST", "/api/method/login",
            form={"usr": credentials.user, "pwd": credentials.password},
        )
        html = self.request("GET", "/app", raw=True)
        match = re.search(r"""(?:frappe|window)\.csrf_token\s*=\s*["']([^"']+)""", html)
        self.csrf = match[1] if match else None

    def request(self, method, path, *, data=None, query=None, form=None, raw=False):
        headers = {"Accept": "text/html" if raw else "application/json"}
        if self.csrf:
            headers["X-Frappe-CSRF-Token"] = self.csrf
        body = None
        if data is not None:
            headers["Content-Type"] = "application/json"
            body = json.dumps(data).encode()
        if form is not None:
            headers["Content-Type"] = "application/x-www-form-urlencoded"
            body = urlencode(form).encode()
        url = self.url + path + ("?" + urlencode(query) if query else "")
        # The perf nginx pool rejects concurrent general requests before
        # forwarding them. Retry explicit 429 responses only.
        login = path == "/api/method/login"
        attempts = 8 if login else 12
        for attempt in range(attempts):
            try:
                with self.session.open(Request(url, body, headers, method=method), timeout=30) as response:
                    content = response.read().decode()
                return content if raw else json.loads(content)
            except HTTPError as error:
                if error.code == 429 and attempt + 1 < attempts:
                    error.close()
                    time.sleep(rate_limit_delay(error, attempt, login=login))
                    continue
                # Report only the exception type. Responses can contain request data.
                try:
                    with error:
                        reason = json.loads(error.read()).get("exc_type")
                    if not isinstance(reason, str) or not re.fullmatch(r"[\w.]+", reason):
                        reason = None
                except (ValueError, AttributeError):
                    reason = None
                raise BenchError(method, path, error.code, reason) from None
            except (TimeoutError, URLError) as error:
                if login and attempt + 1 < attempts:
                    time.sleep(rate_limit_delay(error, attempt, login=True))
                    continue
                if method != "GET" or attempt >= 2:
                    raise
                if isinstance(error, URLError) and not isinstance(error.reason, TimeoutError):
                    raise

    @staticmethod
    def resource(doctype, name=None):
        root = "/api/resource/" + quote(doctype, safe="")
        return root if name is None else root + "/" + quote(name, safe="")

    def get(self, doctype, name):
        return self.request("GET", self.resource(doctype, name))["data"]

    def view_settings(self, doctype):
        result = self.request("GET", "/api/method/frappe.model.utils.user_settings.get",
                              query={"doctype": doctype}).get("message", {})
        return json.loads(result) if isinstance(result, str) else result

    def restore_view_settings(self, doctype, snapshot, keys):
        current = self.view_settings(doctype)
        changed = {key: snapshot.get(key) for key in keys if current.get(key) != snapshot.get(key)}
        if changed:
            self.request("POST", "/api/method/frappe.model.utils.user_settings.save",
                         data={"doctype": doctype, "user_settings": json.dumps(changed)})

    def rows(self, doctype, filters, fields=("name",), limit=100):
        return self.request("GET", self.resource(doctype), query={
            "filters": json.dumps(filters),
            "fields": json.dumps(fields),
            "limit_page_length": limit,
        })["data"]

    def delete(self, doctype, name):
        try:
            self.request("DELETE", self.resource(doctype, name))
        except (TimeoutError, URLError) as error:
            if not isinstance(error, HTTPError):
                try:
                    self.get(doctype, name)
                except BenchError as readback:
                    if readback.status == 404:
                        return
            raise

    def check(self, name, check):
        kind = check["kind"]
        if kind == "new_delivery_note":
            rows = self.delivery_notes_for_customer(check["customer"])
            if len(rows) != 1:
                return None
            doc = self.get("Delivery Note", rows[0]["name"])
            fields = ("company", "currency", "conversion_rate", "plc_conversion_rate",
                      "selling_price_list", "posting_date", "docstatus")
            return {key: doc.get(key) for key in fields} | {
                "items": [row["item_code"] for row in doc["items"]],
            }
        if kind == "field":
            return self.get(check.get("doctype", "Item"), check.get("document", name)).get(check["field"])
        if kind == "grid_values":
            rows = self.get("Item", name).get(check["table"], [])
            return [row.get(check["field"]) for row in rows]
        if kind == "description":
            return plain_text(self.get("Item", name).get("description"))
        if kind == "tag":
            tags = (self.get("Item", name).get("_user_tags") or "").split(",")
            return check["tag"] in {tag.strip() for tag in tags}
        if kind == "comment":
            return any(plain_text(row["content"]) == check["text"]
                       for row in self.comments(name, check["text"]))
        if kind == "assignment":
            return bool(self.assignments(name, ["allocated_to", "=", check["user"]], ["status", "=", "Open"]))
        raise ValueError(f"Unknown server check {kind!r}")

    def comments(self, name, text):
        rows = self.rows("Comment", [
            ["reference_doctype", "=", "Item"], ["reference_name", "=", name],
            ["comment_type", "=", "Comment"],
        ], ("name", "content"))
        return [row for row in rows if plain_text(row["content"]) == text]

    def assignments(self, name, *filters):
        return self.rows("ToDo", [
            ["reference_type", "=", "Item"], ["reference_name", "=", name], *filters,
        ])

    def delivery_notes_for_customer(self, customer):
        return self.rows("Delivery Note", [["customer", "=", customer]], ("name",))

    @contextmanager
    def delivery_note_draft(self, customer, item):
        if not FIXTURE_ID.fullmatch(customer):
            raise ValueError("Expected a disposable Delivery Note customer")
        if self.delivery_notes_for_customer(customer):
            raise RuntimeError("The disposable customer already has a Delivery Note")
        try:
            html = self.request("GET", "/app", raw=True)
            boot_text = html.split("frappe.boot = ", 1)[1]
            boot, _ = json.JSONDecoder().raw_decode(boot_text.lstrip())
            yield datetime.now(ZoneInfo(boot["time_zone"]["user"])).date().isoformat()
        finally:
            for row in self.delivery_notes_for_customer(customer):
                doc = self.get("Delivery Note", row["name"])
                if doc["docstatus"] != 0 or [line["item_code"] for line in doc["items"]] != [item]:
                    raise RuntimeError("Delivery Note does not match the disposable draft")
                self.delete("Delivery Note", row["name"])

    def remove_assignment(self, name):
        for row in self.assignments(name, ["allocated_to", "=", "Administrator"]):
            self.delete("ToDo", row["name"])

    def cleanup(self, name, comment):
        try:
            item = self.get("Item", name)
        except BenchError as error:
            if error.status == 404:
                return
            raise
        if not FIXTURE_ID.fullmatch(name) or item["item_name"] != name:
            raise RuntimeError(f"Item {name} does not match the disposable fixture")
        for row in self.comments(name, comment):
            self.delete("Comment", row["name"])
        self.remove_assignment(name)
        self.delete("Item", name)
        try:
            self.get("Item", name)
        except BenchError as error:
            if error.status == 404:
                return
            raise
        raise RuntimeError(f"Disposable Item {name} still exists after deletion")

    @contextmanager
    def test_tag(self, tag="e2e-test"):
        if tag != "e2e-test" and not FIXTURE_ID.fullmatch(tag):
            raise ValueError("Expected a disposable tag name")
        existed = self.rows("Tag", [["name", "=", tag]], limit=1)
        try:
            yield
        finally:
            if not existed and self.rows("Tag", [["name", "=", tag]], limit=1):
                if not self.rows("Tag Link", [["tag", "=", tag]], limit=1):
                    self.delete("Tag", tag)

    @contextmanager
    def fixture(self, name, description, comment, stock=False):
        if not FIXTURE_ID.fullmatch(name):
            raise ValueError("Expected a unique E2E Item code")
        existing = self.rows("Item", [["name", "=", name]], limit=1)
        if existing:
            raise RuntimeError(f"Disposable Item {name} already exists")
        if self.item_defaults is None:
            groups = self.rows("Item Group", [["is_group", "=", 0]], limit=1)
            uoms = self.rows("UOM", [], limit=1)
            if not groups or not uoms:
                raise RuntimeError("Bench needs a leaf Item Group and a UOM")
            self.item_defaults = {"item_group": groups[0]["name"], "stock_uom": uoms[0]["name"]}
        try:
            item = self.request("POST", self.resource("Item"), data={
                "item_code": name, "item_name": name, "description": description,
                **self.item_defaults,
                "is_stock_item": int(stock),
                **({"valuation_method": "Moving Average"} if stock else {}),
            })["data"]
            if item["name"] != name:
                if item["item_name"] == name:
                    self.delete("Item", item["name"])
                raise RuntimeError("Bench must name Items by Item Code")
            yield
        finally:
            self.cleanup(name, comment)

    @contextmanager
    def customer_fixture(self, name):
        if not FIXTURE_ID.fullmatch(name):
            raise ValueError("Expected a unique disposable customer name")
        filters = [["customer_name", "=", name]]
        if self.rows("Customer", filters, limit=1):
            raise RuntimeError("Disposable customer already exists")
        defaults = self.rows("Customer", [], ("customer_group", "territory"), limit=1)
        if not defaults:
            raise RuntimeError("Bench needs a customer group and territory")
        try:
            data = {"customer_name": name, "customer_type": "Company", **defaults[0]}
            yield self.request("POST", self.resource("Customer"), data=data)["data"]["name"]
        finally:
            for row in self.rows("Customer", filters):
                self.delete("Customer", row["name"])

    @contextmanager
    def todo_fixture(self, token, *, status="Open", due_date=None):
        if not TODO_FIXTURE_ID.fullmatch(token):
            raise ValueError("Expected a unique disposable ToDo token")
        filters = [["description", "like", f"%{token}%"]]
        if self.rows("ToDo", filters, limit=1):
            raise RuntimeError("Disposable ToDo already exists")
        try:
            doc = self.request("POST", self.resource("ToDo"), data={
                "description": f"{token} disposable calendar card",
                "status": status,
                "priority": "Medium",
                **({"date": due_date or date.today().isoformat()} if status == "Open" else {}),
            })["data"]
            if token not in doc.get("description", ""):
                raise RuntimeError("Bench did not preserve the disposable ToDo identity")
            yield doc
        finally:
            for row in self.rows("ToDo", filters):
                self.delete("ToDo", row["name"])

    @contextmanager
    def kanban_fixture(self, token):
        if not FIXTURE_ID.fullmatch(token):
            raise ValueError("Expected a unique disposable Kanban token")
        prefix, suffix = token.rsplit("-", 1)
        board_name = f"{prefix}-kanban-{suffix}"
        board_path = self.resource("Kanban Board", board_name)
        try:
            self.get("Kanban Board", board_name)
        except BenchError as error:
            if error.status != 404:
                raise
        else:
            raise RuntimeError("Disposable Kanban Board already exists")
        cards = []
        board_created = False
        try:
            with self.todo_fixture(token + "-open", status="Open") as open_card, self.todo_fixture(
                token + "-closed", status="Closed"
            ) as closed_card:
                cards = [open_card, closed_card]
                board = self.request("POST", self.resource("Kanban Board"), data={
                    "kanban_board_name": board_name,
                    "reference_doctype": "ToDo",
                    "field_name": "status",
                    "private": 0,
                    "use_kanban_v2": 1,
                    "title_field": "name",
                    "columns": [{"column_name": "Open"}, {"column_name": "Closed"}],
                })["data"]
                board_created = True
                if board.get("name") != board_name or board.get("reference_doctype") != "ToDo":
                    raise RuntimeError("Bench did not preserve the disposable Kanban Board identity")
                yield {
                    "board": board_name,
                    "open_card": open_card["name"],
                    "closed_card": closed_card["name"],
                    "open_description": open_card["description"],
                }
        finally:
            if board_created:
                try:
                    self.delete("Kanban Board", board_name)
                except BenchError as error:
                    if error.status != 404:
                        raise

    @contextmanager
    def sales_order_fixture(self, token, item, customer, *, tax_rate=None):
        if not FIXTURE_ID.fullmatch(token):
            raise ValueError("Expected a unique disposable order token")
        filters = [["po_no", "=", token]]
        if self.rows("Sales Order", filters, limit=1):
            raise RuntimeError("Disposable sales order already exists")
        companies = self.rows("Company", [["is_group", "=", 0]],
                              ("name", "default_currency"), limit=1)
        price_lists = self.rows("Price List", [["selling", "=", 1], ["enabled", "=", 1]],
                                ("name", "currency"), limit=1)
        if not companies or not price_lists:
            raise RuntimeError("Bench needs a company and enabled selling price list")
        company, price_list = companies[0], price_lists[0]
        taxes = {}
        if tax_rate is not None:
            accounts = self.rows("Account", [
                ["company", "=", company["name"]], ["is_group", "=", 0],
                ["account_type", "=", "Tax"], ["disabled", "=", 0],
            ], limit=1)
            if not accounts:
                raise RuntimeError("The taxed Sales Order fixture needs an enabled Tax account")
            taxes["taxes"] = [{
                "account_head": accounts[0]["name"], "charge_type": "On Net Total",
                "description": "E2E Tax", "rate": tax_rate,
            }]
        delivery = (date.today() + timedelta(days=1)).isoformat()
        try:
            doc = self.request("POST", self.resource("Sales Order"), data={
                "naming_series": token + "-",
                "po_no": token,
                "company": company["name"],
                "customer": customer,
                "transaction_date": date.today().isoformat(),
                "delivery_date": delivery,
                "order_type": "Sales",
                "currency": company["default_currency"],
                "conversion_rate": 1,
                "selling_price_list": price_list["name"],
                "price_list_currency": price_list["currency"],
                "plc_conversion_rate": 1,
                "ignore_pricing_rule": 1,
                **taxes,
                "items": [{
                    "item_code": item, "qty": 1, "rate": 1, "delivery_date": delivery,
                    "uom": self.item_defaults["stock_uom"], "conversion_factor": 1,
                }],
            })["data"]
            if not doc["name"].startswith(token + "-"):
                raise RuntimeError("Bench did not name the order with the disposable prefix")
            yield doc["name"]
        finally:
            for row in self.rows("Sales Order", filters, ("name", "docstatus")):
                if not row["name"].startswith(token + "-"):
                    raise RuntimeError("Unexpected order in fixture cleanup")
                if row["docstatus"] == 1:
                    self.request("POST", "/api/method/frappe.client.cancel",
                                 data={"doctype": "Sales Order", "name": row["name"]})
                self.delete("Sales Order", row["name"])
