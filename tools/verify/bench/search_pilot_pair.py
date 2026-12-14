import json
import re
import statistics
import sys
import time
from decimal import Decimal
from pathlib import Path

from rust_oracle_diff import DEFAULT_SITE, FrappeHttpClient

METHOD = "/api/method/khitmee_ops.api.search.search_items"
ARMS = ("stock_python", "new_python", "old_rust", "new_rust", "python_with_rust")
TERMS = {"exact": "KM-00001", "category": "Beverages", "new_miss": None}
FIELDS = {"item_code", "item_name", "stock_uom", "barcode", "rate", "actual_qty"}


def query(client, term):
	data = dict(q=term, warehouse="Shop 1 - KMD", price_list="Standard Selling", limit=15)
	start = time.perf_counter_ns()
	status, headers, raw, _ = client.request("GET", METHOD, query=data)
	elapsed = time.perf_counter_ns() - start
	if status != 200:
		raise ValueError(f"search HTTP {status} on {client.base_url}")
	obj = json.loads(raw, parse_float=Decimal, parse_int=Decimal)
	message = obj["message"]
	if set(message) != {"items"} or not isinstance(message["items"], list):
		raise ValueError("invalid response")
	for row in message["items"]:
		if set(row) != FIELDS or any(type(row[k]) is not Decimal or not row[k].is_finite() for k in ("rate", "actual_qty")):
			raise ValueError("unexpected row or number type")
	return elapsed / 1e6, obj, headers.get("x-khitmee-edge-handler")


def measure(prefix, outfile):
	if not re.fullmatch(r"pr264-pair-[0-9]+", prefix):
		raise ValueError("requires private perf crossover targets")
	secret = next(value.partition("=")[2].strip().strip("\"'") for value in Path("/fixture.env").read_text().splitlines()
		if value.startswith("ADMIN_PASSWORD="))
	oracle = FrappeHttpClient("http://backend:8000", DEFAULT_SITE)
	oracle.login("Administrator", secret)
	clients = {arm: FrappeHttpClient(f"http://{prefix}-{arm.replace('_','-')}:{8088 if arm in {'old_rust', 'new_rust'} else 8000}", DEFAULT_SITE)
		for arm in ARMS}
	for c in clients.values():
		c.sid, c.csrf_token = oracle.sid, oracle.csrf_token
	def count():
		return clients["new_rust"].get_json("/healthz")["body"]["handled_fastpath_total"]
	samples = {key: [] for key in TERMS}
	for block in range(44):
		order = ARMS[block % len(ARMS):] + ARMS[:block % len(ARMS)]
		if block // len(ARMS) % 2:
			order = tuple(reversed(order))
		for kind, fixed in TERMS.items():
			term = fixed or f"pilot-absent-{block}"
			_, expected, header = query(oracle, term)
			if header or len(expected["message"]["items"]) != {"exact": 1, "category": 15, "new_miss": 0}[kind]:
				raise ValueError(f"independent reference changed for {kind}")
			row = {}
			for arm in order:
				before = count() if arm == "python_with_rust" else None
				ms, observed, handler = query(clients[arm], term)
				if observed != expected or handler != ("rust" if arm in {"new_rust", "old_rust"} else None):
					raise ValueError(f"{arm}, {kind}: different body or handler")
				if before is not None and count() != before + 1:
					raise ValueError("cashier bridge did not complete exactly one native read")
				row[arm] = ms
			if block >= 4:
				samples[kind].append(row)
	result = {}
	for kind, pairs in samples.items():
		result[kind] = {arm: round(statistics.median(p[arm] for p in pairs), 3) for arm in ARMS}
	with outfile.open("x") as f:
		json.dump(dict(schema="worker-search-http-crossover-v1", site=DEFAULT_SITE, actor="Administrator",
			order="five-arm rotating, alternate reversed cycles", warmup_blocks=4, completed_blocks=40,
			samples_ms=samples, medians_ms=result), f, indent=2)
	print(json.dumps(result), flush=True)


if __name__ == "__main__":
	measure(sys.argv[1], Path(sys.argv[2]))
