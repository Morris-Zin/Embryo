"""Record native-only reads using the disposable oracle session."""

import time
from urllib.error import HTTPError, URLError
from urllib.parse import urlsplit
from urllib.request import HTTPCookieProcessor, HTTPRedirectHandler, Request, build_opener

from bench import Bench, rate_limit_delay
from tape import live_read, redact_text, response_body


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


class NativeExtraRecorder:
    def __init__(self, store, credentials):
        self.store = store
        self.bench = Bench(credentials)
        self.session = build_opener(HTTPCookieProcessor(self.bench.cookie_jar), NoRedirect())
        self.secrets = tuple(filter(None, (credentials.password, self.bench.csrf, *(
            cookie.value for cookie in self.bench.cookie_jar if cookie.name in {"sid", "csrf_token"}
        ))))

    def __call__(self, key, method, target, body, content_type, *, fixture=None):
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
            recorded, live = fixture
            target = target.replace(recorded, live)
            body = body.replace(recorded.encode(), live.encode())
        request = Request(self.bench.url + target, body or None, headers, method=method)
        for attempt in range(6):
            try:
                with self.session.open(request, timeout=12) as response:
                    media = response.headers.get("Content-Type", "")
                    contents = response.read()
                    if fixture:
                        contents = contents.replace(live.encode(), recorded.encode())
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
                    if error.code != 429:
                        return None
                    delay = rate_limit_delay(error, attempt)
                time.sleep(delay)
            except (TimeoutError, URLError):
                return None
        return None
