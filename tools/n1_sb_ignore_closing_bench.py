#!/usr/bin/env python3
"""Paired ABBA latency benchmark and masked byte-level HTTP parity verifier for Stock Balance."""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import statistics
import sys
import urllib.parse
from pathlib import Path
from typing import Any

TOOLS_DIR = Path(__file__).resolve().parent
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

import report_delivery_probe as delivery

EXECUTION_TIME_RE = re.compile(rb'"execution_time"\s*:\s*-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?')

SHAPES: dict[str, dict[str, Any]] = {
	"sb_1d_shop1_ignore_closing": {
		"company": delivery.COMPANY,
		"from_date": delivery.DATE_1D,
		"to_date": delivery.DATE_TO,
		"warehouse": delivery.SHOP1,
		"ignore_closing_balance": 1,
	},
	"sb_30d_shop1_ignore_closing": {
		"company": delivery.COMPANY,
		"from_date": delivery.DATE_30D_FROM,
		"to_date": delivery.DATE_TO,
		"warehouse": delivery.SHOP1,
		"ignore_closing_balance": 1,
	},
	"sb_1d_shop1_closing": {
		"company": delivery.COMPANY,
		"from_date": delivery.DATE_1D,
		"to_date": delivery.DATE_TO,
		"warehouse": delivery.SHOP1,
	},
	"sb_30d_shop1_closing": {
		"company": delivery.COMPANY,
		"from_date": delivery.DATE_30D_FROM,
		"to_date": delivery.DATE_TO,
		"warehouse": delivery.SHOP1,
	},
}


def mask_execution_time(raw: bytes) -> bytes:
	return EXECUTION_TIME_RE.sub(b'"execution_time":0', raw, count=1)


def first_diff_offset(left: bytes, right: bytes) -> dict[str, Any] | None:
	if left == right:
		return None
	limit = min(len(left), len(right))
	idx = 0
	while idx < limit and left[idx] == right[idx]:
		idx += 1
	return {
		"offset": idx,
		"left_len": len(left),
		"right_len": len(right),
		"left_snippet": left[max(0, idx - 32) : idx + 64].decode("utf-8", "replace"),
		"right_snippet": right[max(0, idx - 32) : idx + 64].decode("utf-8", "replace"),
	}


def fetch_stock_balance(
	client: delivery.ProbeHttp,
	cookie: str,
	csrf: str,
	filters: dict[str, Any],
	request_id: str,
	*,
	keep_body: bool = True,
	site_host: str | None = None,
) -> dict[str, Any]:
	query = urllib.parse.urlencode(
		{
			"report_name": "Stock Balance",
			"filters": json.dumps(filters, separators=(",", ":")),
			"ignore_prepared_report": "1",
		}
	)
	headers = {
		"Cookie": cookie,
		"X-Frappe-CSRF-Token": csrf,
		"Accept": "application/json",
		"Accept-Encoding": "identity",
	}
	if site_host:
		headers["Host"] = site_host
		headers["X-Frappe-Site-Name"] = site_host
	resp = client.request(
		"GET",
		f"/api/method/frappe.desk.query_report.run?{query}",
		headers=headers,
		request_id=request_id,
		keep_body=keep_body,
	)
	return resp


def login_client(base_url: str, user: str, password: str, timeout: float, site_host: str | None = None):
	client = delivery.ProbeHttp(base_url, timeout=timeout)
	if not site_host:
		cookie, csrf, _ = delivery.login_and_csrf(client, user, password)
		return client, cookie, csrf
	form = urllib.parse.urlencode({"usr": user, "pwd": password})
	login = client.request(
		"POST",
		"/api/method/login",
		body=form,
		headers={
			"Content-Type": "application/x-www-form-urlencoded",
			"Host": site_host,
			"X-Frappe-Site-Name": site_host,
		},
		request_id="n1-login",
		keep_body=True,
	)
	if login["status"] != 200:
		raise RuntimeError(f"login failed against {base_url}: HTTP {login['status']}")
	from http.cookies import SimpleCookie

	cookies = SimpleCookie()
	for key, value in login.get("raw_headers", []):
		if key.lower() == "set-cookie":
			cookies.load(value)
	cookie_header = "; ".join(f"{k}={m.value}" for k, m in cookies.items())
	desk = client.request(
		"GET",
		"/desk",
		headers={"Cookie": cookie_header, "Host": site_host, "X-Frappe-Site-Name": site_host},
		request_id="n1-desk",
		keep_body=True,
	)
	match = re.search(r'frappe\.csrf_token\s*=\s*"([0-9a-f]+)"', desk["body"].decode("utf-8", "replace"))
	if desk["status"] != 200 or not match:
		raise RuntimeError(f"desk bootstrap failed against {base_url}: HTTP {desk['status']}")
	return client, cookie_header, match.group(1)


def run_byte_parity(args: argparse.Namespace, password: str) -> dict[str, Any]:
	oracle_client, oracle_cookie, oracle_csrf = login_client(
		args.oracle_url, args.user, password, args.timeout, site_host=args.site_host
	)
	cand_client, cand_cookie, cand_csrf = login_client(
		args.candidate_url, args.user, password, args.timeout
	)
	selected = [s.strip() for s in args.shapes.split(",") if s.strip()]
	cases = []
	all_passed = True
	try:
		for shape_name in selected:
			filters = SHAPES[shape_name]
			oracle_resp = fetch_stock_balance(
				oracle_client,
				oracle_cookie,
				oracle_csrf,
				filters,
				f"n1-bp-oracle-{shape_name}",
				keep_body=True,
				site_host=args.site_host,
			)
			cand_resp = fetch_stock_balance(
				cand_client,
				cand_cookie,
				cand_csrf,
				filters,
				f"n1-bp-cand-{shape_name}",
				keep_body=True,
			)
			oracle_raw = oracle_resp["body"]
			cand_raw = cand_resp["body"]
			if len(oracle_raw) != oracle_resp["payload_bytes"] or len(cand_raw) != cand_resp["payload_bytes"]:
				raise RuntimeError("response body exceeded ProbeHttp keep_body cap")
			oracle_masked = mask_execution_time(oracle_raw)
			cand_masked = mask_execution_time(cand_raw)
			diff = first_diff_offset(oracle_masked, cand_masked)
			handler = cand_resp["headers"].get("x-khitmee-edge-handler", "")
			fallback_reason = cand_resp["headers"].get("x-khitmee-edge-fallback-reason", "")
			passed = (
				oracle_resp["status"] == 200
				and cand_resp["status"] == 200
				and handler == "rust"
				and not fallback_reason
				and diff is None
			)
			if not passed:
				all_passed = False
			case_row = {
				"shape": shape_name,
				"oracle_status": oracle_resp["status"],
				"candidate_status": cand_resp["status"],
				"handler": handler,
				"fallback_reason": fallback_reason or None,
				"oracle_bytes": len(oracle_raw),
				"candidate_bytes": len(cand_raw),
				"oracle_masked_sha256": hashlib.sha256(oracle_masked).hexdigest(),
				"candidate_masked_sha256": hashlib.sha256(cand_masked).hexdigest(),
				"byte_identical_masked": diff is None,
				"first_diff": diff,
				"oracle_ms": round(oracle_resp["total_ms"], 3),
				"candidate_ms": round(cand_resp["total_ms"], 3),
				"passed": passed,
			}
			cases.append(case_row)
			print(
				f"byte-parity {shape_name}: passed={passed} handler={handler} "
				f"oracle={case_row['oracle_ms']}ms cand={case_row['candidate_ms']}ms",
				flush=True,
			)
	finally:
		oracle_client.close()
		cand_client.close()

	return {
		"schema": "n1-sb-byte-parity-v1",
		"masking": "execution_time number zeroed in both arms; no other normalization",
		"passed": all_passed,
		"cases": cases,
	}


def summarize_ms(values: list[float]) -> dict[str, float | int]:
	ordered = sorted(values)
	n = len(ordered)
	return {
		"n": n,
		"median_ms": round(statistics.median(ordered), 3),
		"mean_ms": round(statistics.fmean(ordered), 3),
		"p25_ms": round(ordered[n // 4], 3),
		"p75_ms": round(ordered[(n * 3) // 4], 3),
		"min_ms": round(ordered[0], 3),
		"max_ms": round(ordered[-1], 3),
	}


def run_abba(args: argparse.Namespace, password: str) -> dict[str, Any]:
	base_client, base_cookie, base_csrf = login_client(
		args.baseline_url, args.user, password, args.timeout
	)
	cand_client, cand_cookie, cand_csrf = login_client(
		args.candidate_url, args.user, password, args.timeout
	)
	selected = [s.strip() for s in args.shapes.split(",") if s.strip()]
	results: dict[str, Any] = {}
	all_identical = True

	try:
		for shape_name in selected:
			filters = SHAPES[shape_name]
			for w in range(args.warmups):
				fetch_stock_balance(
					base_client, base_cookie, base_csrf, filters, f"n1-abba-w{w}-a-{shape_name}", keep_body=False
				)
				fetch_stock_balance(
					cand_client, cand_cookie, cand_csrf, filters, f"n1-abba-w{w}-b-{shape_name}", keep_body=False
				)

			arm_a_samples: list[dict[str, Any]] = []
			arm_b_samples: list[dict[str, Any]] = []
			sequence: list[dict[str, Any]] = []
			for block in range(args.blocks):
				order = ("A", "B", "B", "A")
				for step_idx, arm in enumerate(order):
					req_id = f"n1-abba-{shape_name}-b{block}-s{step_idx}-{arm.lower()}"
					if arm == "A":
						resp = fetch_stock_balance(
							base_client, base_cookie, base_csrf, filters, req_id, keep_body=True
						)
					else:
						resp = fetch_stock_balance(
							cand_client, cand_cookie, cand_csrf, filters, req_id, keep_body=True
						)
					if len(resp["body"]) != resp["payload_bytes"]:
						raise RuntimeError("response body exceeded ProbeHttp keep_body cap")
					masked_sha = hashlib.sha256(mask_execution_time(resp["body"])).hexdigest()
					entry = {
						"block": block,
						"step": step_idx,
						"arm": arm,
						"status": resp["status"],
						"handler": resp["headers"].get("x-khitmee-edge-handler", ""),
						"fallback_reason": resp["headers"].get("x-khitmee-edge-fallback-reason", "") or None,
						"total_ms": round(resp["total_ms"], 3),
						"ttfb_ms": round(resp["ttfb_ms"], 3),
						"payload_bytes": resp["payload_bytes"],
						"masked_sha256": masked_sha,
					}
					sequence.append(entry)
					if arm == "A":
						arm_a_samples.append(entry)
					else:
						arm_b_samples.append(entry)
					print(
						f"abba {shape_name} b{block} {arm}: {entry['total_ms']:.1f}ms "
						f"status={entry['status']} handler={entry['handler']} sha={masked_sha[:12]}",
						flush=True,
					)

			a_shas = sorted({s["masked_sha256"] for s in arm_a_samples})
			b_shas = sorted({s["masked_sha256"] for s in arm_b_samples})
			identical = len(a_shas) == 1 and a_shas == b_shas
			if not identical:
				all_identical = False
			a_stats = summarize_ms([s["total_ms"] for s in arm_a_samples])
			b_stats = summarize_ms([s["total_ms"] for s in arm_b_samples])
			a_med = float(a_stats["median_ms"])
			b_med = float(b_stats["median_ms"])
			speedup = round(a_med / b_med, 3) if b_med > 0 else 0.0
			reduction_pct = round((1.0 - b_med / a_med) * 100.0, 2) if a_med > 0 else 0.0
			block_wins = 0
			for block in range(args.blocks):
				a_blk = statistics.fmean([s["total_ms"] for s in arm_a_samples if s["block"] == block])
				b_blk = statistics.fmean([s["total_ms"] for s in arm_b_samples if s["block"] == block])
				if b_blk < a_blk:
					block_wins += 1

			results[shape_name] = {
				"blocks": args.blocks,
				"samples_per_arm": len(arm_a_samples),
				"baseline": {
					**a_stats,
					"statuses": sorted({s["status"] for s in arm_a_samples}),
					"handlers": sorted({s["handler"] for s in arm_a_samples}),
					"masked_sha256": a_shas,
				},
				"candidate": {
					**b_stats,
					"statuses": sorted({s["status"] for s in arm_b_samples}),
					"handlers": sorted({s["handler"] for s in arm_b_samples}),
					"masked_sha256": b_shas,
				},
				"byte_identical_between_arms": identical,
				"speedup_median": speedup,
				"reduction_pct_median": reduction_pct,
				"candidate_block_wins": block_wins,
				"sequence": sequence,
			}
	finally:
		base_client.close()
		cand_client.close()

	return {
		"schema": "n1-sb-abba-v1",
		"blocks": args.blocks,
		"samples_per_arm": args.blocks * 2,
		"all_arms_byte_identical": all_identical,
		"shapes": results,
	}


def main() -> int:
	parser = argparse.ArgumentParser(description=__doc__)
	parser.add_argument("--mode", choices=("byte-parity", "abba"), required=True)
	parser.add_argument("--env-file", type=Path, required=True)
	parser.add_argument("--user", default="Administrator")
	parser.add_argument("--baseline-url", default="")
	parser.add_argument("--candidate-url", required=True)
	parser.add_argument("--oracle-url", default="")
	parser.add_argument("--site-host", default="")
	parser.add_argument(
		"--shapes",
		default="sb_1d_shop1_ignore_closing,sb_30d_shop1_ignore_closing",
	)
	parser.add_argument("--blocks", type=int, default=4)
	parser.add_argument("--warmups", type=int, default=1)
	parser.add_argument("--timeout", type=float, default=240.0)
	parser.add_argument("--out", type=Path, required=True)
	args = parser.parse_args()

	env = delivery.parse_env_file(args.env_file)
	password = env.get("ADMIN_PASSWORD", "")
	if not password:
		raise SystemExit("missing ADMIN_PASSWORD")

	if args.mode == "byte-parity":
		if not args.oracle_url:
			raise SystemExit("--oracle-url is required for byte-parity")
		payload = run_byte_parity(args, password)
		ok = bool(payload["passed"])
	else:
		if not args.baseline_url:
			raise SystemExit("--baseline-url is required for abba")
		payload = run_abba(args, password)
		ok = bool(payload["all_arms_byte_identical"])

	args.out.parent.mkdir(parents=True, exist_ok=True)
	args.out.write_text(json.dumps(payload, indent=2, sort_keys=True) + "\n")
	return 0 if ok else 1


if __name__ == "__main__":
	sys.exit(main())
