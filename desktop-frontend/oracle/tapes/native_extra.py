"""Record native-only reads using the disposable oracle session."""

import json
import time
from urllib.error import HTTPError, URLError
from urllib.parse import urlsplit
from urllib.request import HTTPCookieProcessor, HTTPRedirectHandler, Request, build_opener

from bench import Bench, rate_limit_delay
from tape import TRANSACTION_PREVIEW, canonical_json, live_read, redact_text, response_body


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


def fixture_pairs(fixture):
    if not fixture:
        return ()
    if isinstance(fixture, tuple) and len(fixture) == 2 and all(isinstance(part, str) for part in fixture):
        return (fixture,)
    return tuple(sorted(fixture, key=lambda pair: len(pair[0]), reverse=True))


def substitute_fixture(value, fixture, *, reverse=False):
    for recorded, live in fixture_pairs(fixture):
        old, new = (live, recorded) if reverse else (recorded, live)
        if isinstance(value, bytes):
            old, new = old.encode(), new.encode()
        value = value.replace(old, new)
    return value


class NativeExtraRecorder:
    def __init__(self, store, credentials):
        self.store = store
        self.user = credentials.user
        self.bench = Bench(credentials)
        self.session = build_opener(HTTPCookieProcessor(self.bench.cookie_jar), NoRedirect())
        self.shared = {}
        self.secrets = tuple(filter(None, (credentials.password, self.bench.csrf, *(
            cookie.value for cookie in self.bench.cookie_jar if cookie.name in {"sid", "csrf_token"}
        ))))

    @staticmethod
    def shared_read(key):
        path, args = key["path"], key["args"]
        return (
            path in {"/app", "/desk", "/desktop", "/api/resource/System%20Settings/System%20Settings"}
            or path.startswith(("/assets/frappe/icons/", "/assets/erpnext/icons/"))
            or path == "/api/method/frappe.desk.form.load.getdoctype"
            or (
                path in {"/api/method/frappe.client.get_value", "/api/method/frappe.client.get_list"}
                and args.get("doctype") in {"System Settings", "Currency", "Company", "Workspace"}
            )
        )

    def preload(self, tapes):
        for tape in tapes:
            if not self.matches_session(tape):
                continue
            for row in tape.get("native_extra", []):
                if self.shared_read(row["request"]):
                    self.shared.setdefault(canonical_json(row["request"]), row["response"])

    def matches_session(self, tape):
        return any(row["request"]["path"] == "/api/method/login"
                   and row["request"]["args"].get("usr") == self.user for row in tape["bootstrap"])

    def __call__(self, key, method, target, body, content_type, *, fixture=None):
        if not self.shared_read(key):
            return self.fetch(key, method, target, body, content_type, fixture)
        identity = canonical_json(key)
        if identity not in self.shared:
            response = self.fetch(key, method, target, body, content_type, fixture)
            if response is not None:
                self.shared[identity] = response
        return self.shared.get(identity)

    def fetch(self, key, method, target, body, content_type, fixture):
        parsed = urlsplit(target)
        if (not target.startswith("/") or target.startswith("//") or parsed.netloc
                or not live_read(method, key)):
            return None
        # The URL comes from our configured oracle. Only forward the original
        # arguments, using the recorder's authentication and no native headers.
        headers = {}
        if content_type:
            headers["Content-Type"] = content_type
        if self.bench.csrf:
            headers["X-Frappe-CSRF-Token"] = self.bench.csrf
        if fixture:
            target = substitute_fixture(target, fixture)
            body = substitute_fixture(body, fixture)
        recorded_modified = None
        if fixture and key["path"] == TRANSACTION_PREVIEW:
            # Preview verifies the saved draft's revision. The disposable draft
            # created for recording has the same inputs and a different revision.
            payload = json.loads(body)
            document = payload["document"]
            recorded_modified = document.get("modified")
            document["modified"] = self.bench.get(document["doctype"], document["name"])["modified"]
            body = canonical_json(payload)
        request = Request(self.bench.url + target, body or None, headers, method=method)
        for attempt in range(6):
            try:
                with self.session.open(request, timeout=12) as response:
                    media = response.headers.get("Content-Type", "")
                    contents = response.read()
                    if fixture:
                        contents = substitute_fixture(contents, fixture, reverse=True)
                    if recorded_modified is not None:
                        result = json.loads(contents)
                        result["message"]["modified"] = recorded_modified
                        contents = canonical_json(result)
                    return {
                        "status": response.status,
                        "headers": {"content-type": media},
                        "body": self.store.put("http", response_body(contents, media, self.secrets)),
                    }
            except HTTPError as error:
                with error:
                    location = error.headers.get("Location", "")
                    if error.code in {301, 302, 307, 308} and key["path"] in {"/app", "/desk", "/desktop"}:
                        parts = urlsplit(location)
                        if parts.path in {"/app", "/desk", "/desktop"}:
                            return {
                                "status": error.code,
                                "headers": {"location": redact_text(location, self.secrets)},
                                "body": self.store.put("http", b""),
                            }
                    if error.code == 403:
                        media = error.headers.get("Content-Type", "")
                        contents = error.read()
                        if fixture:
                            contents = substitute_fixture(contents, fixture, reverse=True)
                        return {
                            "status": error.code,
                            "headers": {"content-type": media},
                            "body": self.store.put("http", response_body(contents, media, self.secrets)),
                        }
                    if error.code != 429:
                        return None
                    delay = rate_limit_delay(error, attempt)
                time.sleep(delay)
            except (TimeoutError, URLError):
                return None
        return None
