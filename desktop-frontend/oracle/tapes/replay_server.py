"""Local, step-scoped HTTP replay of recorded Frappe responses."""

import argparse
from collections import defaultdict, deque
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
from threading import Lock, Thread
import time
from urllib.parse import quote, urlsplit

from tape import SAVEDOCS, Store, canonical_json, match_key, normalize_fixture_suffix, read_request, request_key


ADD_COMMENT = "/api/method/frappe.desk.form.utils.add_comment"
CANCEL = "/api/method/frappe.desk.form.save.cancel"
DELETE_DOC = "/api/method/frappe.client.delete"

LOGIN = "/api/method/login"
GETDOC = "/api/method/frappe.desk.form.load.getdoc"
TRANSACTION_PRICING = {
    "/api/method/erpnext.stock.get_item_details.apply_price_list",
    "/api/method/erpnext.accounts.doctype.pricing_rule.pricing_rule.apply_pricing_rule",
}
REPLAY_PASSWORD = "oracle-tape-replay"
SID = "oracle-tape-session"


def request_rows(rows):
    return [row["request"] for row in rows if not row.get("external")]


def business_request(key):
    return key["path"].startswith("/api/")


class Replay:
    def __init__(self, store, tape, record_miss=None):
        self.store = store
        self.tape = tape
        self.fixture_id = tape.get("context", {}).get("document", "").rsplit("-", 1)[-1]
        self.lock = Lock()
        self.log = []
        self.last_request = 0.0
        self.step = None
        self.bootstrap_enabled = False
        self.active = {}
        self.reads = {}
        self.documents = {}
        self.transaction_sync_stamps = self.recorded_transaction_sync_stamps()
        self.written_documents = {}
        self.comments = {}
        self.record_miss = record_miss
        self.extra = {
            canonical_json(match_key(row["request"], self.fixture_id)): row
            for row in tape.get("native_extra", [])
            if read_request(row["request"])
        }
        self.bootstrap = {canonical_json(match_key(row["request"], self.fixture_id)): row["response"]
                          for row in tape["bootstrap"]}

    def recorded_transaction_sync_stamps(self):
        traffic = [row for step in self.tape["steps"] for row in step["traffic"]
                   if "response" in row and not row.get("external")]
        if not any(row["request"]["path"] in TRANSACTION_PRICING for row in traffic):
            return {}
        revisions, stamps = {}, {}
        for row in traffic:
            request, response = row["request"], row["response"]
            if request["path"] in {GETDOC, SAVEDOCS, CANCEL} and response["status"] == 200:
                loaded = json.loads(self.store.read("http", response["body"]))
                for doc in loaded.get("docs", []):
                    revisions[doc.get("doctype"), doc.get("name")] = doc.get("modified")
            elif request["path"] in TRANSACTION_PRICING:
                doc = request["args"].get("doc")
                if isinstance(doc, dict) and doc.get("__last_sync_on") and not doc.get("__islocal"):
                    identity = (doc.get("doctype"), doc.get("name"))
                    revision = doc.get("modified")
                    if revision == "[timestamp]":
                        revision = revisions.get(identity)
                    if revision is not None:
                        stamps.setdefault((*identity, revision), doc["__last_sync_on"])
        return stamps

    def begin(self, index, bootstrap=False):
        with self.lock:
            for prior in range(self.step if self.step is not None else 0, index):
                for row in self.tape["steps"][prior]["traffic"]:
                    request = row["request"]
                    if "response" in row and not row.get("external") and read_request(request):
                        self.reads[canonical_json(match_key(request, self.fixture_id))] = row["response"]
            self.step = index
            self.bootstrap_enabled = bootstrap
            self.last_request = time.monotonic()
            self.active = defaultdict(deque)
            for row in self.tape["steps"][index]["traffic"]:
                if "response" in row and not row.get("external"):
                    key = canonical_json(match_key(row["request"], self.fixture_id))
                    self.active[key].append(row["response"])
                    if row["request"]["path"] == GETDOC and row["response"]["status"] == 200:
                        self.remember_documents(self.store.read("http", row["response"]["body"]), self.documents)

    def idle(self, seconds=0.18, timeout=2):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            with self.lock:
                if time.monotonic() - self.last_request >= seconds:
                    return True
            time.sleep(0.04)
        return False

    def requests(self, index=None):
        with self.lock:
            return [dict(row) for row in self.log if index is None or row["step"] == index]

    def dispatch(self, key, wire=None):
        key = match_key(key, self.fixture_id)
        identity = canonical_json(key)
        with self.lock:
            self.last_request = time.monotonic()
            response = None
            is_read = read_request(key)
            written = self.written_documents.get(key["path"]) if is_read else None
            if (self.bootstrap_enabled or is_read) and written is None and identity in self.bootstrap:
                response, match = self.bootstrap[identity], "bootstrap"
            elif self.active.get(identity):
                response, match = self.active[identity].popleft(), "step"
                if is_read:
                    self.reads[identity] = response
            elif written is not None:
                self.log.append({"step": self.step, "request": key, "match": "write_readback"})
                return 200, {"content-type": "application/json"}, canonical_json({
                    "data": self.transaction_document(written),
                })
            elif is_read and identity in self.reads:
                response, match = self.reads[identity], "repeated_read"
            elif is_read and (document := self.resource_document(key)) is not None:
                result = 200, {"content-type": "application/json"}, canonical_json({"data": document})
                self.log.append({"step": self.step, "request": key, "match": "write_readback"})
                return result
            elif is_read and identity in self.extra:
                response, match = self.extra[identity]["response"], "native_extra"
            else:
                match = "unmatched"
                if is_read and self.record_miss is not None and wire is not None:
                    response = self.record_miss(key, *wire)
                    if response is not None:
                        self.extra[identity] = {"request": key, "response": response}
                        match = "native_extra"
            self.log.append({"step": self.step, "request": key, "match": match})
            self.last_request = time.monotonic()
            if response is not None:
                body = self.store.read("http", response["body"])
                if key["path"] == GETDOC and response["status"] == 200 and self.transaction_sync_stamps:
                    loaded = json.loads(body)
                    if isinstance(loaded.get("docs"), list):
                        loaded["docs"] = [self.transaction_document(doc) for doc in loaded["docs"]]
                        body = canonical_json(loaded)
                if match == "step" and not is_read and 200 <= response["status"] < 300:
                    self.apply_write(key, body)
                if match == "native_extra":
                    body = self.project_read(key, body)
        if response is None:
            return 404, {"Content-Type": "application/json"}, canonical_json({
                "exc_type": "OracleTapeMiss", "message": "No recorded response for this request",
            })
        headers = dict(response["headers"])
        if key["path"] == LOGIN and match == "bootstrap":
            headers["Set-Cookie"] = f"sid={SID}; Path=/; HttpOnly; SameSite=Lax"
        if "location" in headers:
            parsed = urlsplit(headers["location"])
            # Recorded redirects must never send the native app to a live server.
            headers["location"] = "/" + parsed.path.lstrip("/") + (
                "?" + parsed.query if parsed.query else "")
        return response["status"], headers, body

    def apply_write(self, key, body):
        path, args = key["path"], key["args"]
        if path in {SAVEDOCS, CANCEL}:
            self.remember_documents(body, self.written_documents)
        elif path == ADD_COMMENT:
            comment = json.loads(body).get("message")
            if isinstance(comment, dict):
                self.comments[comment["name"]] = comment
        elif path == DELETE_DOC and args.get("doctype") == "Comment":
            self.comments[args["name"]] = None

    def remember_documents(self, body, documents):
        # Web getdoc and form writes return the document in a docs envelope.
        # Native fetches the same document through the resource endpoint.
        for doc in json.loads(body).get("docs", []):
            if doc.get("doctype") and doc.get("name") and not doc.get("__islocal"):
                name = normalize_fixture_suffix(doc["name"], self.fixture_id)
                path = "/api/resource/" + quote(doc["doctype"], safe="") + "/" + name
                documents[path] = doc

    def project_read(self, key, body):
        path, args = key["path"], key["args"]
        if path == "/api/method/frappe.client.get_list" and args.get("doctype") == "Comment" and self.comments:
            filters = args.get("filters", {})
            if isinstance(filters, dict):
                items = json.loads(body)
                if not isinstance(items.get("message"), list):
                    return body
                added = [comment for comment in reversed(self.comments.values()) if comment
                         and all(normalize_fixture_suffix(comment.get(field), self.fixture_id) == value
                                 for field, value in filters.items())]
                existing = [comment for comment in items["message"] if comment["name"] not in self.comments]
                limit = int(args.get("limit_page_length", len(added) + len(existing)))
                items["message"] = (added + existing)[:limit or None]
                return canonical_json(items)
        return body

    def resource_document(self, key):
        path = key["path"]
        if path.startswith("/api/resource/Comment/"):
            return self.comments.get(path.removeprefix("/api/resource/Comment/"))
        return self.transaction_document(self.documents.get(path))

    def transaction_document(self, document):
        if document is None or not self.transaction_sync_stamps:
            return document
        identity = (document.get("doctype"), document.get("name"), document.get("modified"))
        stamp = self.transaction_sync_stamps.get(identity)
        return {**document, "__last_sync_on": stamp} if stamp else document


class ReplayHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_):
        pass

    def handle(self):
        try:
            super().handle()
        except (BrokenPipeError, ConnectionError):
            pass

    def handle_request(self):
        try:
            length = int(self.headers.get("Content-Length", 0))
        except ValueError:
            self.send_error(400)
            return
        if not 0 <= length <= 32 * 1024 * 1024 or self.headers.get("Transfer-Encoding"):
            self.send_error(413)
            return
        body = self.rfile.read(length)
        content_type = self.headers.get("Content-Type", "")
        key = request_key(self.command, self.path, body, content_type, (REPLAY_PASSWORD, SID))
        status, headers, body = self.server.replay.dispatch(
            key, (self.command, self.path, body, content_type),
        )
        self.send_response(status)
        for name, value in headers.items():
            if name.lower() in {"location", "content-type", "content-language", "set-cookie"}:
                self.send_header(name, value)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        if body and self.command != "HEAD":
            try:
                self.wfile.write(body)
            except (BrokenPipeError, ConnectionError):
                pass

    do_GET = do_HEAD = do_POST = do_PUT = do_PATCH = do_DELETE = do_OPTIONS = handle_request


class ReplayHTTPServer(ThreadingHTTPServer):
    daemon_threads = True


@contextmanager
def serve(replay, port=0):
    with ReplayHTTPServer(("127.0.0.1", port), ReplayHandler) as server:
        server.replay = replay
        thread = Thread(target=server.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_address[1]}"
        finally:
            server.shutdown()
            thread.join()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--corpus", type=Path, required=True)
    parser.add_argument("--scenario", required=True)
    parser.add_argument("--step", type=int, default=1, help="One-based tape step to serve")
    parser.add_argument("--port", type=int, default=18088)
    args = parser.parse_args()
    store = Store(args.corpus)
    tape = store.tape(store.manifest()["scenarios"][args.scenario])
    if not 1 <= args.step <= len(tape["steps"]):
        parser.error("--step is outside the tape")
    replay = Replay(store, tape)
    replay.begin(args.step - 1, bootstrap=True)
    try:
        with serve(replay, args.port) as url:
            print(url, flush=True)
            while True:
                time.sleep(1)
    except KeyboardInterrupt:
        for row in replay.requests():
            print(json.dumps(row, ensure_ascii=False))


if __name__ == "__main__":
    main()
