#!/usr/bin/env python3
"""Capture a Standard invoice and its stylesheet into ignored fixture input."""
from __future__ import annotations

import argparse
import json
import re
from html import unescape
from http.cookiejar import CookieJar
from pathlib import Path
from urllib.error import HTTPError
from urllib.parse import urlencode, urljoin, urlsplit
from urllib.request import HTTPCookieProcessor, HTTPRedirectHandler, Request, build_opener

from make_fixtures import HERE, private_invoice

SITE = "http://127.0.0.1:18086"
RAW = HERE / "private/raw"
ASSETS = HERE / "private/assets"


class SameOrigin(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        if urlsplit(newurl)[:2] != urlsplit(SITE)[:2]:
            return None
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--env-file", type=Path, required=True)
    parser.add_argument("--invoice", help="Optional Sales Invoice name")
    args = parser.parse_args()
    config = dict(
        line.split("=", 1) for line in args.env_file.read_text(encoding="utf-8-sig").splitlines()
        if line.startswith(("KHITMEE_ERP_USER=", "KHITMEE_ERP_PASS="))
    )
    session = build_opener(HTTPCookieProcessor(CookieJar()), SameOrigin())

    def fetch(path: str, params: dict | None = None, post: dict | None = None) -> bytes:
        url = urljoin(SITE, path)
        if urlsplit(url)[:2] != urlsplit(SITE)[:2]:
            raise ValueError("fixture resource must be same-origin")
        if params:
            url += "?" + urlencode(params)
        with session.open(Request(url, data=urlencode(post).encode() if post else None), timeout=30) as res:
            return res.read()

    try:
        login = json.loads(fetch("/api/method/login", post={
            "usr": config["KHITMEE_ERP_USER"].strip().strip("\"'"),
            "pwd": config["KHITMEE_ERP_PASS"].strip().strip("\"'"),
        }))
        if login.get("message") != "Logged In":
            raise SystemExit("Frappe did not confirm login.")
        invoice = args.invoice
        if invoice is None:
            listing = json.loads(fetch("/api/resource/Sales%20Invoice", {
                "filters": '[["docstatus","=",1]]', "limit_page_length": 1,
                "order_by": "posting_date desc, creation desc",
            }))
            invoice = listing["data"][0]["name"]
        page = fetch("/printview", {
            "doctype": "Sales Invoice", "name": invoice, "format": "Standard", "no_letterhead": 0,
        }).decode("utf-8")
        css_url = re.search(r'<link[^>]+href=["\']([^"\']*print\.bundle[^"\']*)', page)
        if css_url is None:
            raise SystemExit("The print bundle is missing from the response.")
        css = fetch(unescape(css_url[1]))
        image_count = 0
        for src in set(re.findall(r'<img\b[^>]*\bsrc=["\']([^"\']+)', page, flags=re.I)):
            url = urlsplit(urljoin(SITE, unescape(src)))
            relative = Path(url.path.lstrip("/"))
            if url[:2] != urlsplit(SITE)[:2] or ".." in relative.parts or not relative.name:
                continue
            target = ASSETS / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(fetch(url.geturl()))
            image_count += 1
    except HTTPError as error:
        message = f"Fixture capture returned HTTP {error.code}."
        if error.code == 429:
            message += f" Back off before another login. Retry-After: {error.headers.get('Retry-After', 'unspecified')}."
        raise SystemExit(message) from None

    RAW.mkdir(parents=True, exist_ok=True)
    (RAW / "printview.html").write_text(page, encoding="utf-8")
    (RAW / "print.bundle.css").write_bytes(css)
    private_invoice(RAW)
    print(f"Captured {image_count} invoice image(s) in ignored fixture storage.")


if __name__ == "__main__":
    main()
