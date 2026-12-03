"""Verify the local oracle without logging credentials or ERPNext records."""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from http.cookiejar import CookieJar
import json
from pathlib import Path
import re
from threading import Barrier
from urllib.error import HTTPError, URLError
from urllib.parse import quote, urlencode
from urllib.request import HTTPCookieProcessor, Request, build_opener


ORIGIN = "http://127.0.0.1:18087"
DESKTOP_ENV = Path("E:/Khitmee-ERPNext/desktop-frontend/dist/Khitmee-Desktop-win64/khitmee.env")
INVOICES = "/api/resource/Sales%20Invoice"


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def verify(env_file):
    credentials = {}
    for line in env_file.read_text(encoding="utf-8-sig").splitlines():
        key, equals, value = line.strip().partition("=")
        if equals and key in {"KHITMEE_ERP_USER", "KHITMEE_ERP_PASS"}:
            credentials[key] = value.strip()
    user = credentials.get("KHITMEE_ERP_USER")
    password = credentials.get("KHITMEE_ERP_PASS")
    require(user and password, "Missing desktop login credentials")

    cookies = CookieJar()
    session = build_opener(HTTPCookieProcessor(cookies))

    def get(path, query=None):
        url = ORIGIN + path + ("?" + urlencode(query) if query else "")
        with session.open(url, timeout=120) as response:
            return response.headers.get_content_type(), response.geturl(), response.read()

    def read_json(path, query=None):
        return json.loads(get(path, query)[2])

    def desk(path):
        content_type, url, body = get(path)
        canonical = path.replace("/app/", "/desk/", 1)
        require(content_type == "text/html" and url in {ORIGIN + path, ORIGIN + canonical}
                and b"frappe.boot" in body,
                f"Desk boot failed for {path}")
        return body

    login = Request(ORIGIN + "/api/method/login", urlencode({"usr": user, "pwd": password}).encode())
    with session.open(login, timeout=30) as response:
        require(response.status == 200, "Login failed")
    require(read_json("/api/method/frappe.auth.get_logged_user")["message"].casefold() == user.casefold(),
            "Login session identity did not match")
    home = desk("/app/home")
    for extension in (b"js", b"css"):
        bundle = re.search(rb'(/assets/frappe/dist/[^"\s]+/desk\.bundle\.[^"\s]+\.' + extension + rb')"', home)
        require(bundle, "Desk bundle missing from /app/home")
        asset_type, _, asset_body = get(bundle[1].decode())
        require(asset_type != "text/html" and asset_body, "Desk bundle failed to load")
    print("Login, /app/home and Desk bundles passed", flush=True)

    desk("/app/sales-invoice")
    invoices = read_json(INVOICES, {
        "fields": json.dumps(["name", "company", "posting_date"]),
        "filters": json.dumps({"docstatus": 1, "grand_total": [">", 0]}),
        "order_by": "posting_date desc, name desc",
        "limit_page_length": 1,
    })["data"]
    require(invoices, "No submitted Sales Invoice")
    invoice = invoices[0]
    invoice_name = quote(invoice["name"], safe="")
    desk("/app/sales-invoice/" + invoice_name)
    document = read_json(INVOICES + "/" + invoice_name)["data"]
    require(document["name"] == invoice["name"] and document["items"], "Invoice form data missing")
    print("Sales Invoice list and form passed", flush=True)

    desk("/app/query-report/General%20Ledger")
    ledger = read_json("/api/method/frappe.desk.query_report.run", {
        "report_name": "General Ledger",
        "ignore_prepared_report": "true",
        "filters": json.dumps({
            "company": invoice["company"],
            "from_date": invoice["posting_date"],
            "to_date": invoice["posting_date"],
            "voucher_no": invoice["name"],
        }),
    })["message"]
    require(
        ledger["columns"] and any(isinstance(row, dict) and row.get("voucher_no") == invoice["name"]
                                  for row in ledger["result"]),
        "General Ledger is missing the invoice entries",
    )
    print("General Ledger passed", flush=True)

    settings = read_json("/api/resource/Print%20Settings/Print%20Settings")["data"]
    require(settings["pdf_generator"] == "PlutoPrint", "Print Settings did not select PlutoPrint")
    content_type, _, pdf = get("/api/method/frappe.utils.print_format.download_pdf", {
        "doctype": "Sales Invoice", "name": invoice["name"], "format": "Standard",
    })
    require(content_type == "application/pdf" and pdf.startswith(b"%PDF-"), "Invalid Standard PDF")
    print(f"Standard PlutoPrint PDF passed ({len(pdf):,} bytes)", flush=True)

    # Release all requests together and count the first response for each.
    request = Request(ORIGIN + "/desk/home")
    cookies.add_cookie_header(request)
    cookie_header = request.get_header("Cookie")
    require(cookie_header, "Missing authenticated Desk cookie")
    barrier = Barrier(20)

    def parallel_home(_):
        barrier.wait()
        try:
            home_request = Request(request.full_url, headers={"Cookie": cookie_header})
            with build_opener().open(home_request, timeout=120) as response:
                if response.geturl() != request.full_url:
                    return "redirected"
                return response.status if b"frappe.boot" in response.read() else "missing Desk boot"
        except HTTPError as error:
            with error:
                return error.code

    with ThreadPoolExecutor(max_workers=20) as pool:
        statuses = Counter(pool.map(parallel_home, range(20)))
    require(statuses == {200: 20}, f"20 parallel requests returned {dict(statuses)}")
    print("20 parallel /desk/home requests passed (20 HTTP 200, no HTTP 429)", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--env-file", type=Path, default=DESKTOP_ENV)
    try:
        verify(parser.parse_args().env_file)
    except HTTPError as error:
        parser.exit(1, f"Oracle verification failed with HTTP {error.code}\n")
    except (URLError, RuntimeError) as error:
        parser.exit(1, f"Oracle verification failed: {error}\n")
