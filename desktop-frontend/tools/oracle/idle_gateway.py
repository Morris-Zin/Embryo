"""Observe native ERP request paths during a local HTTP idle probe."""

import http.client
import json
import threading
import time
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import unquote, urlsplit

HOP_HEADERS = frozenset({
	"connection", "keep-alive", "proxy-authenticate", "proxy-authorization", "te", "trailer",
	"transfer-encoding", "upgrade", "host", "content-length",
})
NOTIFICATIONS = "/api/method/frappe.desk.doctype.notification_log.notification_log.get_notification_logs"
REPORT_COUNT = "/api/method/frappe.desk.reportview.get_count"
RUN_REPORT = "/api/method/frappe.desk.query_report.run"
INVOICE_LIST = "/api/method/frappe.desk.reportview.get"


def idle_request_kind(method, path, body):
	if method == "GET" and path == NOTIFICATIONS:
		return "notification-poll"
	if method != "POST" or path != REPORT_COUNT:
		return path
	try:
		payload = json.loads(body or b"{}")
		if payload["doctype"] != "Notification Log":
			return path
		filters = payload["filters"]
		if (
			set(filters) == {"read", "for_user"}
			and type(filters["read"]) is int and filters["read"] == 0
			and isinstance(filters["for_user"], str) and filters["for_user"].strip()
		):
			return "notification-poll"
	except (KeyError, TypeError, ValueError):
		pass
	return path


@contextmanager
def observe_erp_requests(base_url, *, report_filters=None, time_documents=False, fixed_invoice_page=False, invoice_name=None, list_trace=None):
	upstream = urlsplit(base_url)
	if upstream.scheme != "http" or upstream.hostname not in {"127.0.0.1", "localhost"} or upstream.path:
		raise ValueError("native idle observer requires a local HTTP Desk endpoint")
	requests = []
	documents = []
	report_ran = threading.Event()
	list_ran = threading.Event()
	lock = threading.Lock()

	class Gateway(BaseHTTPRequestHandler):
		# Preserve the app's connection reuse in the timed journey.
		protocol_version = "HTTP/1.1" if time_documents else "HTTP/1.0"

		def log_message(self, *_):
			pass

		def setup(self):
			super().setup()
			self.upstream = http.client.HTTPConnection(upstream.hostname, upstream.port, timeout=15) if time_documents else None

		def finish(self):
			if self.upstream:
				self.upstream.close()
			super().finish()

		def forward(self):
			path = urlsplit(self.path).path
			if not path.startswith("/") or self.path.startswith("//"):
				self.send_error(400)
				return
			started = time.perf_counter()
			timeout = 55 if report_filters and path == RUN_REPORT else 15
			connection = self.upstream or http.client.HTTPConnection(upstream.hostname, upstream.port, timeout=timeout)
			try:
				length = int(self.headers.get("Content-Length", 0))
				body = self.rfile.read(length) if length else None
				with lock:
					requests.append((started, path, idle_request_kind(self.command, path, body)))
				headers = {key: value for key, value in self.headers.items() if key.lower() not in HOP_HEADERS}
				fixed_list_request = False
				if (fixed_invoice_page or invoice_name) and path == INVOICE_LIST and self.command == "POST":
					payload = json.loads(body or b"{}")
					if payload.get("doctype") == "Sales Invoice":
						# Fixture inputs only. Preserve the response and the app's rendering/order.
						filters = [["Sales Invoice", "name", "=", invoice_name]] if invoice_name else []
						payload.update(order_by="`tabSales Invoice`.`name` desc", filters=filters, start=0, page_length=20)
						body = json.dumps(payload).encode()
						fixed_list_request = True
				if fixed_list_request or (report_filters and path == RUN_REPORT):
					headers = {key: value for key, value in headers.items() if key.lower() != "accept-encoding"}
					headers["Accept-Encoding"] = "identity"
				upstream_started = time.perf_counter()
				connection.request(self.command, self.path, body=body, headers=headers)
				result = connection.getresponse()
				upstream_ms = (time.perf_counter() - upstream_started) * 1000
				data = result.read()
				if list_trace and path == INVOICE_LIST and self.command == "POST" and result.status == 200:
					request = json.loads(body or b"{}")
					if request.get("doctype") == "Sales Invoice":
						settings = {key: request[key] for key in ("order_by", "filters", "page_length") if key in request}
						with lock, list_trace.open("a", encoding="utf-8") as trace:
							trace.write(json.dumps(settings) + "\n")
				if fixed_list_request and result.status == 200:
					payload = json.loads(data)
					if not payload.get("exc") and payload.get("message", {}).get("values"):
						list_ran.set()
				invoice = "/api/resource/Sales%20Invoice/"
				if time_documents and self.command == "GET" and path.startswith(invoice) and result.status == 200:
					with lock:
						documents.append((unquote(path.removeprefix(invoice)), upstream_ms))
				if report_filters and path == RUN_REPORT and 200 <= result.status < 300:
					try:
						payload = json.loads(body or b"{}")
						filters = payload["filters"]
						result_payload = json.loads(data)
						result_message = result_payload.get("message", {})
						if result_payload.get("exc") or not result_message.get("result") or result_message.get("prepared_report"):
							raise ValueError("report returned no synchronous data")
						if payload["report_name"] == "General Ledger" and all(
							filters.get(key) == value for key, value in report_filters.items()
						):
							report_ran.set()
					except (AttributeError, KeyError, TypeError, ValueError):
						pass
				self.send_response_only(result.status)
				for key, value in result.getheaders():
					if key.lower() not in HOP_HEADERS:
						self.send_header(key, value)
				self.send_header("Content-Length", str(len(data)))
				self.end_headers()
				self.wfile.write(data)
			except (OSError, http.client.HTTPException, ValueError):
				self.close_connection = True
				connection.close()
			finally:
				if self.upstream is None:
					connection.close()

		do_GET = do_POST = do_HEAD = do_PUT = do_DELETE = forward

	def observed(start, end):
		with lock:
			if not any(t < start and path.startswith("/api/") for t, path, _ in requests):
				return None
			return sorted({kind for t, _, kind in requests if start <= t <= end})

	def timings():
		with lock:
			return list(documents)

	with ThreadingHTTPServer(("127.0.0.1", 0), Gateway) as gateway:
		worker = threading.Thread(target=gateway.serve_forever, daemon=True)
		worker.start()
		try:
			yield f"http://127.0.0.1:{gateway.server_port}", report_ran.wait if report_filters else list_ran.wait if fixed_invoice_page or invoice_name else timings if time_documents else observed
		finally:
			gateway.shutdown()
			worker.join()
