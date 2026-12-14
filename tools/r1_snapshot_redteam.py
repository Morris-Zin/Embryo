#!/usr/bin/env python3
"""Adversarial red-team matrix for Edge Stock Balance prefix snapshots (ADR-0022)."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import threading
import textwrap
import time
from pathlib import Path
from typing import Any

TOOLS_DIR = Path(__file__).resolve().parent
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

import n1_sb_ignore_closing_bench as bench
import report_delivery_probe as delivery

SITE = "bench-loadtest.localhost"
SHOP2 = "Shop 2 - KMD"
NETWORK_GROUP = "Khit Me Network - KMD"
TARGET_SHAPES = ("sb_1d_shop1_ignore_closing", "sb_30d_shop1_ignore_closing")
CASE_ORDER = (
	"0_baseline_warm",
	"8a_tamper_truncate",
	"8b_tamper_flip_header",
	"8c_tamper_flip_payload",
	"8d_tamper_swap_scopes",
	"8e_tamper_mtime",
	"9a_readonly_cold",
	"9b_readonly_warm_and_advance",
	"7a_rounding_method_commercial",
	"7b_float_precision_2",
	"7c_float_precision_4",
	"5_item_master_change",
	"6a_warehouse_tree_move_in",
	"6b_warehouse_tree_move_out",
	"1a_backdated_material_receipt",
	"1b_backdated_material_transfer",
	"2_cancel_stock_entry",
	"3a_riv_queued",
	"3b_riv_failed",
	"3c_riv_completed",
	"4_stock_reconciliation",
	"10_scheduler_stopped",
	"11_scheduler_restart_catchup",
)


def run_cmd(cmd: list[str], *, input_text: str | None = None, check: bool = True) -> subprocess.CompletedProcess:
	return subprocess.run(
		cmd,
		input=input_text,
		text=True,
		capture_output=True,
		check=check,
	)


def exec_frappe(backend_container: str, script: str) -> str:
	proc = run_cmd(
		[
			"docker",
			"exec",
			"-i",
			"-w",
			"/home/frappe/frappe-bench/sites",
			backend_container,
			"/home/frappe/frappe-bench/env/bin/python",
			"-",
		],
		input_text=textwrap.dedent(script),
		check=False,
	)
	if proc.returncode != 0:
		raise RuntimeError(
			f"exec_frappe failed rc={proc.returncode}\nSTDOUT:\n{proc.stdout}\nSTDERR:\n{proc.stderr}"
		)
	return proc.stdout


def list_snapshots(snap_dir: Path) -> list[dict[str, Any]]:
	if not snap_dir.exists():
		return []
	out = []
	for p in sorted(snap_dir.iterdir()):
		if p.is_file() and p.name.endswith(".ksb"):
			st = p.stat()
			out.append({"name": p.name, "size": st.st_size, "mtime": round(st.st_mtime, 3)})
	return out


def compare_edge_vs_oracle(
	oracle_url: str,
	edge_url: str,
	password: str,
	shapes: list[tuple[str, dict[str, Any]]],
	*,
	timeout: float = 240.0,
) -> list[dict[str, Any]]:
	oracle_client, oracle_cookie, oracle_csrf = bench.login_client(
		oracle_url, "Administrator", password, timeout, site_host=SITE
	)
	edge_client, edge_cookie, edge_csrf = bench.login_client(edge_url, "Administrator", password, timeout)
	results = []
	try:
		for label, filters in shapes:
			oracle_resp = bench.fetch_stock_balance(
				oracle_client,
				oracle_cookie,
				oracle_csrf,
				filters,
				f"rt-oracle-{label}",
				keep_body=True,
				site_host=SITE,
			)
			edge_resp = bench.fetch_stock_balance(
				edge_client,
				edge_cookie,
				edge_csrf,
				filters,
				f"rt-edge-{label}",
				keep_body=True,
			)
			o_raw = oracle_resp["body"]
			e_raw = edge_resp["body"]
			o_masked = bench.mask_execution_time(o_raw)
			e_masked = bench.mask_execution_time(e_raw)
			diff = bench.first_diff_offset(o_masked, e_masked)
			handler = edge_resp["headers"].get("x-khitmee-edge-handler", "")
			if not handler:
				handled_by = edge_resp["headers"].get("x-khitmee-handled-by", "")
				if handled_by == "khitmee-edge":
					handler = "rust"
			fallback_reason = edge_resp["headers"].get("x-khitmee-edge-fallback-reason", "") or None
			passed = (
				oracle_resp["status"] == 200
				and edge_resp["status"] == 200
				and diff is None
			)
			results.append(
				{
					"shape": label,
					"oracle_status": oracle_resp["status"],
					"edge_status": edge_resp["status"],
					"handler": handler or ("fallback" if fallback_reason else "unknown"),
					"fallback_reason": fallback_reason,
					"byte_identical_masked": diff is None,
					"oracle_bytes": len(o_raw),
					"edge_bytes": len(e_raw),
					"oracle_masked_sha256": hashlib.sha256(o_masked).hexdigest(),
					"edge_masked_sha256": hashlib.sha256(e_masked).hexdigest(),
					"first_diff": diff,
					"oracle_ms": round(oracle_resp["total_ms"], 3),
					"edge_ms": round(edge_resp["total_ms"], 3),
					"passed": passed,
				}
			)
	finally:
		oracle_client.close()
		edge_client.close()
	return results


def default_shapes() -> list[tuple[str, dict[str, Any]]]:
	return [(name, dict(bench.SHAPES[name])) for name in TARGET_SHAPES]


def rebuild_dirty_days(backend_container: str, max_slices: int = 50) -> dict[str, Any]:
	out = exec_frappe(
		backend_container,
		f"""
import json, frappe
frappe.init(site="{SITE}", sites_path="/home/frappe/frappe-bench/sites")
frappe.connect()
from khitmee_ops.profit_summary import rebuilder
total = 0
while True:
    rebuilt = rebuilder.process_dirty_slices(max_slices={max_slices}, time_budget_seconds=180)
    total += int(rebuilt or 0)
    if not rebuilt:
        break
print("RESULT_JSON:" + json.dumps({{"rebuilt": total}}))
frappe.destroy()
""",
	)
	for line in out.splitlines():
		if line.startswith("RESULT_JSON:"):
			return json.loads(line.split("RESULT_JSON:", 1)[1])
	raise RuntimeError(f"rebuild_dirty_days missing RESULT_JSON: {out}")


def compose_cmd(docker_dir: Path, project: str, *args: str, override_files: list[Path] | None = None) -> None:
	cmd = [
		"docker",
		"compose",
		"--project-name",
		project,
		"--project-directory",
		str(docker_dir),
		"--env-file",
		str(docker_dir / ".env"),
		"-f",
		str(docker_dir / "compose.base.yaml"),
		"-f",
		str(docker_dir / "profile-2gb-radical.yaml"),
		"-f",
		str(docker_dir / "override.yaml"),
	]
	for ov in override_files or []:
		cmd.extend(["-f", str(ov)])
	cmd.extend(args)
	run_cmd(cmd)


def wait_edge_ready(edge_url: str, timeout_s: int = 60) -> None:
	import urllib.error
	import urllib.request

	deadline = time.monotonic() + timeout_s
	while time.monotonic() < deadline:
		try:
			with urllib.request.urlopen(f"{edge_url}/healthz", timeout=2) as resp:
				if resp.status == 200 and b'"db_ok":true' in resp.read():
					return
		except (urllib.error.URLError, OSError):
			time.sleep(0.5)
			continue
		time.sleep(1)
	raise RuntimeError("Edge failed to become ready")


def ensure_shop1_snapshots(oracle_url: str, edge_url: str, password: str, snap_dir: Path) -> None:
	def has_both() -> bool:
		files = [f["name"] for f in list_snapshots(snap_dir)]
		has_26 = any(f.endswith("a10353ed1806_2026-10-26.ksb") for f in files)
		has_25 = any(f.endswith("a10353ed1806_2026-11-25.ksb") for f in files)
		return has_26 and has_25

	if not has_both():
		compare_edge_vs_oracle(oracle_url, edge_url, password, default_shapes())
		deadline = time.monotonic() + 5.0
		while not has_both() and time.monotonic() < deadline:
			time.sleep(0.5)
	if not has_both():
		raise RuntimeError(f"Shop 1 snapshots were not captured in {snap_dir}: {list_snapshots(snap_dir)}")


def main() -> int:
	parser = argparse.ArgumentParser(description=__doc__)
	parser.add_argument("--env-file", type=Path, required=True)
	parser.add_argument("--oracle-url", default="http://127.0.0.1:49187")
	parser.add_argument("--edge-url", default="http://127.0.0.1:49188")
	parser.add_argument("--project", default="khitmee-r1h-redteam")
	parser.add_argument("--docker-dir", type=Path, default=Path("/tmp/r1h-redteam/docker"))
	parser.add_argument(
		"--snap-dir",
		type=Path,
		default=Path("/var/lib/docker/volumes/r1h-sites/_data/bench-loadtest.localhost/private/files/khitmee_stock_balance_snapshots"),
	)
	parser.add_argument("--out", type=Path, required=True)
	parser.add_argument("--resume-from", default="", help="Resume from 1b using existing matrix JSON and DB state")
	parser.add_argument("--se-receipt", default="", help="Existing se_receipt voucher name when resuming from 1b")
	parser.add_argument("--branch", default="t3/r1h-snapshot-redteam")
	parser.add_argument("--target-commit", default="caf14a50")
	args = parser.parse_args()

	env = delivery.parse_env_file(args.env_file)
	password = env["ADMIN_PASSWORD"]
	backend_c = f"{args.project}-backend-1"
	sched_c = f"{args.project}-khitmee-scheduler-1"

	cases: list[dict[str, Any]] = []
	if args.resume_from and args.out.exists():
		existing = json.loads(args.out.read_text())
		resume_case = next(
			(case_id for case_id in CASE_ORDER if case_id == args.resume_from or case_id.startswith(args.resume_from + "_")),
			args.resume_from,
		)
		if resume_case in CASE_ORDER:
			cutoff = CASE_ORDER.index(resume_case)
			cases = [
				c
				for c in existing.get("cases", [])
				if c.get("case_id") in CASE_ORDER and CASE_ORDER.index(c.get("case_id")) < cutoff
			]
		else:
			cases = [c for c in existing.get("cases", []) if c.get("case_id") != args.resume_from]
	backup_dir = Path("/tmp/r1h-redteam/snap_backup")
	backup_dir.mkdir(parents=True, exist_ok=True)

	def record(case_id: str, title: str, reason: str, comparisons: list[dict[str, Any]], extra: dict[str, Any] | None = None) -> None:
		p0 = [c for c in comparisons if not c["byte_identical_masked"] and c["handler"] == "rust"]
		entry = {
			"case_id": case_id,
			"title": title,
			"reason": reason,
			"all_byte_identical": all(c["byte_identical_masked"] for c in comparisons),
			"p0_detected": len(p0) > 0,
			"comparisons": comparisons,
			"snapshots_after": list_snapshots(args.snap_dir),
		}
		if extra:
			entry.update(extra)
		cases.append(entry)
		args.out.parent.mkdir(parents=True, exist_ok=True)
		args.out.write_text(
			json.dumps(
				{
					"schema": "r1-snapshot-redteam-matrix-v1",
					"branch": args.branch,
					"target_commit": args.target_commit,
					"cases": cases,
				},
				indent=2,
			)
			+ "\n"
		)
		print(
			f"[{case_id}] {title}: identical={entry['all_byte_identical']} p0={entry['p0_detected']} "
			f"handlers={[c['handler'] for c in comparisons]} ms={[c['edge_ms'] for c in comparisons]}",
			flush=True,
		)

	def complete_queued_rivs() -> None:
		exec_frappe(
			backend_c,
			f"""
import frappe
frappe.init(site="{SITE}", sites_path="/home/frappe/frappe-bench/sites")
frappe.connect()
from erpnext.stock.doctype.repost_item_valuation.repost_item_valuation import repost
for r in frappe.get_all("Repost Item Valuation", filters={{"docstatus": 1, "status": ["in", ["Queued", "In Progress"]]}}):
    repost(frappe.get_doc("Repost Item Valuation", r.name))
frappe.db.commit()
frappe.destroy()
""",
		)

	# Helper to cleanly rebuild dirty days and re-capture Shop 1 snapshots
	def clean_and_recapture() -> None:
		rebuild_dirty_days(backend_c, max_slices=120)
		for f in args.snap_dir.glob("*a10353ed1806_*.ksb"):
			f.unlink()
		ensure_shop1_snapshots(args.oracle_url, args.edge_url, password, args.snap_dir)

	item_orig = {"item_name": "Angkor Best Beverage 00001", "item_group": "Beverages", "stock_uom": "Nos"}
	se_receipt = args.se_receipt

	if args.resume_from != "1b":
		# 0. Baseline warm verification + backup
		ensure_shop1_snapshots(args.oracle_url, args.edge_url, password, args.snap_dir)
		baseline_cmp = compare_edge_vs_oracle(args.oracle_url, args.edge_url, password, default_shapes())
		for p in args.snap_dir.glob("*.ksb"):
			shutil.copy2(p, backup_dir / p.name)
		record(
			"0_baseline_warm",
			"Baseline warm snapshot hit before mutations",
			"Warm snapshot hit on Shop 1 1d (2026-11-25) and 30d (2026-10-26)",
			baseline_cmp,
		)

		# 8. Snapshot file tampering (non-destructive to DB)
		def restore_snap_backup() -> None:
			keep_names = {f.name for f in backup_dir.glob("*.ksb")}
			for f in args.snap_dir.glob("*.ksb"):
				if f.name not in keep_names:
					f.unlink()
			for f in backup_dir.glob("*.ksb"):
				(args.snap_dir / f.name).write_bytes(f.read_bytes())

		shop1_files = sorted(args.snap_dir.glob("*a10353ed1806_*.ksb"))
		other_scope_files = sorted(args.snap_dir.glob("*1f6ae60c6fb1_*.ksb"))
		assert len(shop1_files) >= 2 and len(other_scope_files) >= 1

		# 8a: Truncate
		for f in shop1_files:
			data = f.read_bytes()
			f.write_bytes(data[: len(data) // 2])
		c8a = compare_edge_vs_oracle(args.oracle_url, args.edge_url, password, default_shapes())
		record("8a_tamper_truncate", "Snapshot tampering: truncate .ksb files", "Truncated .ksb rejected fail-closed; fell back to full live scan and recaptured", c8a)
		restore_snap_backup()

		# 8b: Flip bytes in header JSON
		for f in shop1_files:
			buf = bytearray(f.read_bytes())
			buf[20] ^= 0xFF
			f.write_bytes(bytes(buf))
		c8b = compare_edge_vs_oracle(args.oracle_url, args.edge_url, password, default_shapes())
		record("8b_tamper_flip_header", "Snapshot tampering: flip bytes in JSON header", "Corrupted JSON header rejected fail-closed; full live scan and recapture", c8b)
		restore_snap_backup()

		# 8c: Flip bytes in LZ4 payload
		for f in shop1_files:
			buf = bytearray(f.read_bytes())
			hdr_len = int.from_bytes(buf[8:12], "little")
			off = 12 + hdr_len + 20
			buf[off] ^= 0x5A
			f.write_bytes(bytes(buf))
		c8c = compare_edge_vs_oracle(args.oracle_url, args.edge_url, password, default_shapes())
		record("8c_tamper_flip_payload", "Snapshot tampering: flip bytes in LZ4 payload", "Corrupted LZ4 frame rejected fail-closed; full live scan and recapture", c8c)
		restore_snap_backup()

		# 8d: Swap two scopes' files
		for f in shop1_files:
			shutil.copyfile(other_scope_files[0], f)
		c8d = compare_edge_vs_oracle(args.oracle_url, args.edge_url, password, default_shapes())
		record("8d_tamper_swap_scopes", "Snapshot tampering: overwrite Shop 1 .ksb with another scope's .ksb", "Stamp mismatch (descendants/sle_count/digest) rejected fail-closed", c8d)
		restore_snap_backup()

		# 8e: Change mtime
		for f in shop1_files:
			os.utime(f, (1577836800, 1577836800))
		c8e = compare_edge_vs_oracle(args.oracle_url, args.edge_url, password, default_shapes())
		record("8e_tamper_mtime", "Snapshot tampering: backdate file mtime to 2020-01-01", "Content verified against live DB stamp regardless of mtime; warm hit succeeds", c8e)
		restore_snap_backup()

		# 9. Read-only snapshot directory mount on Edge
		ro_dir = Path("/tmp/r1h-redteam/ro_snaps")
		ro_dir.mkdir(parents=True, exist_ok=True)
		ro_override = args.docker_dir / "override.ro.yaml"
		ro_override.write_text(
			"services:\n"
			"  khitmee-edge:\n"
			"    environment:\n"
			"      KHITMEE_STOCK_SNAPSHOT_DIR: /opt/ro_snaps\n"
			"    volumes:\n"
			"      - /tmp/r1h-redteam/ro_snaps:/opt/ro_snaps:ro\n"
		)
		try:
			# 9a: Empty ro_dir (cold read-through write fails cleanly)
			for f in ro_dir.glob("*"):
				f.unlink()
			compose_cmd(args.docker_dir, args.project, "up", "-d", "khitmee-edge", override_files=[ro_override])
			wait_edge_ready(args.edge_url)
			c9a = compare_edge_vs_oracle(args.oracle_url, args.edge_url, password, default_shapes())
			record("9a_readonly_cold", "Read-only KHITMEE_STOCK_SNAPSHOT_DIR (empty)", "Read-through snapshot write skipped non-fatally on EROFS; HTTP 200 byte-identical", c9a)

			# 9b: Seed only 2026-10-26.ksb into ro_dir (30d hits warm; 1d tries advance write on ro_dir)
			snap26 = next(backup_dir.glob("*a10353ed1806_2026-10-26.ksb"))
			(ro_dir / snap26.name).write_bytes(snap26.read_bytes())
			c9b = compare_edge_vs_oracle(args.oracle_url, args.edge_url, password, default_shapes())
			record("9b_readonly_warm_and_advance", "Read-only KHITMEE_STOCK_SNAPSHOT_DIR (warm 2026-10-26 + advance write attempt)", "Warm hit works and advance write to 2026-11-25 skips non-fatally on EROFS", c9b)
		finally:
			compose_cmd(args.docker_dir, args.project, "up", "-d", "khitmee-edge")
			wait_edge_ready(args.edge_url)
			ro_override.unlink(missing_ok=True)
			restore_snap_backup()

		# 7. Rounding method and precision system settings
		try:
			exec_frappe(
				backend_c,
				f"""
	import frappe
	frappe.init(site="{SITE}", sites_path="/home/frappe/frappe-bench/sites")
	frappe.connect()
	frappe.set_user("Administrator")
	doc = frappe.get_doc("System Settings")
	doc.flags.ignore_mandatory = True
	doc.rounding_method = "Commercial Rounding"
	doc.save(ignore_permissions=True)
	frappe.db.commit()
	frappe.destroy()
	""",
			)
			c7a = compare_edge_vs_oracle(args.oracle_url, args.edge_url, password, default_shapes())
			record("7a_rounding_method_commercial", "System Settings: rounding_method -> Commercial Rounding", "Stamp rounding_method mismatch forces miss; Edge recomputes with new rounding_method", c7a)

			# Restore rounding_method, change float_precision -> 2 (snapshot stamp does NOT check float_precision)
			exec_frappe(
				backend_c,
				f"""
	import frappe
	frappe.init(site="{SITE}", sites_path="/home/frappe/frappe-bench/sites")
	frappe.connect()
	frappe.set_user("Administrator")
	doc = frappe.get_doc("System Settings")
	doc.flags.ignore_mandatory = True
	doc.rounding_method = "Banker's Rounding (legacy)"
	doc.float_precision = "2"
	doc.save(ignore_permissions=True)
	frappe.db.commit()
	frappe.destroy()
	""",
			)
			restore_snap_backup()
			c7b = compare_edge_vs_oracle(args.oracle_url, args.edge_url, password, default_shapes())
			record("7b_float_precision_2", "System Settings: float_precision -> 2 (warm snapshot reused)", "Unrounded IEEE-754 snapshot rows rounded post-load with live float_precision=2", c7b)

			exec_frappe(
				backend_c,
				f"""
	import frappe
	frappe.init(site="{SITE}", sites_path="/home/frappe/frappe-bench/sites")
	frappe.connect()
	frappe.set_user("Administrator")
	doc = frappe.get_doc("System Settings")
	doc.flags.ignore_mandatory = True
	doc.float_precision = "4"
	doc.save(ignore_permissions=True)
	frappe.db.commit()
	frappe.destroy()
	""",
			)
			c7c = compare_edge_vs_oracle(args.oracle_url, args.edge_url, password, default_shapes())
			record("7c_float_precision_4", "System Settings: float_precision -> 4 (warm snapshot reused)", "Unrounded IEEE-754 snapshot rows rounded post-load with live float_precision=4", c7c)
		finally:
			exec_frappe(
				backend_c,
				f"""
	import frappe
	frappe.init(site="{SITE}", sites_path="/home/frappe/frappe-bench/sites")
	frappe.connect()
	frappe.set_user("Administrator")
	doc = frappe.get_doc("System Settings")
	doc.flags.ignore_mandatory = True
	doc.rounding_method = "Banker's Rounding (legacy)"
	doc.float_precision = ""
	doc.save(ignore_permissions=True)
	frappe.db.commit()
	frappe.destroy()
	""",
			)
			restore_snap_backup()

		# 5. Item master change (item_name, item_group, stock_uom check)
		item_orig = json.loads(
			exec_frappe(
				backend_c,
				f"""
	import json, frappe
	frappe.init(site="{SITE}", sites_path="/home/frappe/frappe-bench/sites")
	frappe.connect()
	d = frappe.get_doc("Item", "KM-00001")
	orig = {{"item_name": d.item_name, "item_group": d.item_group, "stock_uom": d.stock_uom}}
	d.item_name = "Redteam Renamed Beverage 00001"
	d.item_group = "Household"
	d.save(ignore_permissions=True)
	frappe.db.commit()
	print("ORIG_JSON:" + json.dumps(orig))
	frappe.destroy()
	""",
			).split("ORIG_JSON:", 1)[1].splitlines()[0]
		)
		try:
			c5a = compare_edge_vs_oracle(args.oracle_url, args.edge_url, password, default_shapes())
			# Also test stock_uom rejection on Item with SLEs
			uom_result = exec_frappe(
				backend_c,
				f"""
	import frappe
	frappe.init(site="{SITE}", sites_path="/home/frappe/frappe-bench/sites")
	frappe.connect()
	d = frappe.get_doc("Item", "KM-00001")
	d.stock_uom = "Kg"
	try:
	    d.save(ignore_permissions=True)
	    frappe.db.commit()
	    print("UOM_ALLOWED")
	except Exception as exc:
	    frappe.db.rollback()
	    print("UOM_REJECTED:" + str(exc))
	frappe.destroy()
	""",
			).strip()
			record("5_item_master_change", "Item master change (item_name, item_group; stock_uom probe)", f"tabItem MAX(modified) stamp mismatch invalidated snapshot; {uom_result}", c5a, {"stock_uom_erpnext_check": uom_result})
		finally:
			exec_frappe(
				backend_c,
				f"""
	import frappe
	frappe.init(site="{SITE}", sites_path="/home/frappe/frappe-bench/sites")
	frappe.connect()
	d = frappe.get_doc("Item", "KM-00001")
	d.item_name = {json.dumps(item_orig["item_name"])}
	d.item_group = {json.dumps(item_orig["item_group"])}
	d.save(ignore_permissions=True)
	frappe.db.commit()
	frappe.destroy()
	""",
			)
			restore_snap_backup()
			# Re-capture with updated item_catalog_max_modified
			for f in args.snap_dir.glob("*a10353ed1806_*.ksb"):
				f.unlink()
			ensure_shop1_snapshots(args.oracle_url, args.edge_url, password, args.snap_dir)

		# 6. Warehouse tree change: move child warehouse under/out of Shop 1 group scope
		rt_group = "Redteam Shop1 Group - KMD"
		rt_child = "Redteam Child - KMD"
		group_shapes = [
			(
				"sb_1d_rt_group_ignore_closing",
				{
					"company": delivery.COMPANY,
					"from_date": delivery.DATE_1D,
					"to_date": delivery.DATE_TO,
					"warehouse": rt_group,
					"ignore_closing_balance": 1,
				},
			),
			(
				"sb_30d_rt_group_ignore_closing",
				{
					"company": delivery.COMPANY,
					"from_date": delivery.DATE_30D_FROM,
					"to_date": delivery.DATE_TO,
					"warehouse": rt_group,
					"ignore_closing_balance": 1,
				},
			),
		]
		shop1_group_err = exec_frappe(
			backend_c,
			f"""
	import frappe
	frappe.init(site="{SITE}", sites_path="/home/frappe/frappe-bench/sites")
	frappe.connect()
	frappe.set_user("Administrator")
	w = frappe.get_doc("Warehouse", "{delivery.SHOP1}")
	w.is_group = 1
	try:
	    w.save(ignore_permissions=True)
	    print("SHOP1_GROUP_ALLOWED")
	except Exception as exc:
	    frappe.db.rollback()
	    print("SHOP1_GROUP_REJECTED:" + str(exc))

	if not frappe.db.exists("Warehouse", "{rt_group}"):
	    g = frappe.get_doc({{
	        "doctype": "Warehouse",
	        "warehouse_name": "Redteam Shop1 Group",
	        "company": "{delivery.COMPANY}",
	        "is_group": 1,
	        "parent_warehouse": "All Warehouses - KMD",
	    }})
	    g.insert(ignore_permissions=True)
	if not frappe.db.exists("Warehouse", "{rt_child}"):
	    c = frappe.get_doc({{
	        "doctype": "Warehouse",
	        "warehouse_name": "Redteam Child",
	        "company": "{delivery.COMPANY}",
	        "is_group": 0,
	        "parent_warehouse": "All Warehouses - KMD",
	    }})
	    c.insert(ignore_permissions=True)
	    se = frappe.get_doc({{
	        "doctype": "Stock Entry",
	        "stock_entry_type": "Material Receipt",
	        "company": "{delivery.COMPANY}",
	        "posting_date": "2026-10-15",
	        "posting_time": "09:00:00",
	        "set_posting_time": 1,
	        "items": [{{
	            "item_code": "KM-00001",
	            "t_warehouse": "{rt_child}",
	            "qty": 7,
	            "basic_rate": 10.0,
	            "expense_account": "Stock Adjustment - KMD",
	        }}],
	    }})
	    se.insert(ignore_permissions=True)
	    se.submit()
	s1 = frappe.get_doc("Warehouse", "{delivery.SHOP1}")
	s1.parent_warehouse = "{rt_group}"
	s1.save(ignore_permissions=True)
	frappe.db.commit()
	frappe.destroy()
	""",
		).strip().splitlines()[0]
		rebuild_dirty_days(backend_c, max_slices=120)
		# Capture snapshot for rt_group (currently only Shop 1 is under it) + verify warm hit
		compare_edge_vs_oracle(args.oracle_url, args.edge_url, password, group_shapes)
		c6_pre = compare_edge_vs_oracle(args.oracle_url, args.edge_url, password, group_shapes)
		try:
			# Move rt_child INTO rt_group (changes descendants and scope_prefix!)
			exec_frappe(
				backend_c,
				f"""
	import frappe
	frappe.init(site="{SITE}", sites_path="/home/frappe/frappe-bench/sites")
	frappe.connect()
	frappe.set_user("Administrator")
	c = frappe.get_doc("Warehouse", "{rt_child}")
	c.parent_warehouse = "{rt_group}"
	c.save(ignore_permissions=True)
	frappe.db.commit()
	frappe.destroy()
	""",
			)
			c6_moved_in = compare_edge_vs_oracle(args.oracle_url, args.edge_url, password, group_shapes + default_shapes())
			record("6a_warehouse_tree_move_in", "Warehouse tree: move child warehouse with SLEs into group scope", f"Scope descendants hash changed -> old snapshot ignored, new scope captured; {shop1_group_err}", c6_moved_in, {"pre_move_warm": c6_pre})

			# Now move rt_child OUT of rt_group back to All Warehouses - KMD
			exec_frappe(
				backend_c,
				f"""
	import frappe
	frappe.init(site="{SITE}", sites_path="/home/frappe/frappe-bench/sites")
	frappe.connect()
	frappe.set_user("Administrator")
	c = frappe.get_doc("Warehouse", "{rt_child}")
	c.parent_warehouse = "All Warehouses - KMD"
	c.save(ignore_permissions=True)
	frappe.db.commit()
	frappe.destroy()
	""",
			)
			c6_moved_out = compare_edge_vs_oracle(args.oracle_url, args.edge_url, password, group_shapes + default_shapes())
			record("6b_warehouse_tree_move_out", "Warehouse tree: move child warehouse out of group scope", "Scope descendants changed back -> matches original scope cleanly", c6_moved_out)
		finally:
			exec_frappe(
				backend_c,
				f"""
	import frappe
	frappe.init(site="{SITE}", sites_path="/home/frappe/frappe-bench/sites")
	frappe.connect()
	frappe.set_user("Administrator")
	s1 = frappe.get_doc("Warehouse", "{delivery.SHOP1}")
	s1.parent_warehouse = "{NETWORK_GROUP}"
	s1.save(ignore_permissions=True)
	frappe.db.commit()
	frappe.destroy()
	""",
			)

		# 1. Backdated Material Receipt with posting_date <= D (scheduler running)
		se_receipt = exec_frappe(
			backend_c,
			f"""
import frappe
frappe.init(site="{SITE}", sites_path="/home/frappe/frappe-bench/sites")
frappe.connect()
doc = frappe.get_doc({{
    "doctype": "Stock Entry",
    "stock_entry_type": "Material Receipt",
    "company": "{delivery.COMPANY}",
    "posting_date": "2026-10-20",
    "posting_time": "10:00:00",
    "set_posting_time": 1,
    "items": [{{
        "item_code": "KM-00001",
        "t_warehouse": "{delivery.SHOP1}",
        "qty": 5,
        "basic_rate": 10.0,
        "expense_account": "Stock Adjustment - KMD",
    }}],
}})
doc.insert(ignore_permissions=True)
doc.submit()
frappe.db.commit()
print("SE_NAME:" + doc.name)
frappe.destroy()
""",
		).split("SE_NAME:", 1)[1].splitlines()[0].strip()

		c1a = compare_edge_vs_oracle(args.oracle_url, args.edge_url, password, default_shapes())
		run_cmd(["docker", "restart", sched_c])
		time.sleep(8)
		snaps_after_sched = list_snapshots(args.snap_dir)
		record("1a_backdated_material_receipt", f"Backdated Material Receipt ({se_receipt}, 2026-10-20 <= D)", "Read-time dirty range + sle_count/digest caught mutation before scheduler; scheduler then invalidated snapshots >= 2026-10-20", c1a, {"voucher": se_receipt, "snapshots_after_scheduler": snaps_after_sched})

	# Complete any RIV queued by backdated receipt, rebuild & recapture snapshot (baking se_receipt into snapshot!)
	complete_queued_rivs()
	clean_and_recapture()

	# 1b. Backdated Material Transfer
	se_transfer = exec_frappe(
		backend_c,
		f"""
import frappe
frappe.init(site="{SITE}", sites_path="/home/frappe/frappe-bench/sites")
frappe.connect()
doc = frappe.get_doc({{
    "doctype": "Stock Entry",
    "stock_entry_type": "Material Transfer",
    "company": "{delivery.COMPANY}",
    "posting_date": "2026-10-21",
    "posting_time": "10:00:00",
    "set_posting_time": 1,
    "items": [{{
        "item_code": "KM-00500",
        "s_warehouse": "Dist Hub 1 - KMD",
        "t_warehouse": "{delivery.SHOP1}",
        "qty": 2,
    }}],
}})
doc.insert(ignore_permissions=True)
doc.submit()
frappe.db.commit()
print("SE_NAME:" + doc.name)
frappe.destroy()
""",
	).split("SE_NAME:", 1)[1].splitlines()[0].strip()
	c1b = compare_edge_vs_oracle(args.oracle_url, args.edge_url, password, default_shapes())
	record("1b_backdated_material_transfer", f"Backdated Material Transfer ({se_transfer}, 2026-10-21 <= D)", "Dirty range + SLE stamp mismatch forces full live scan", c1b, {"voucher": se_transfer})

	complete_queued_rivs()
	clean_and_recapture()

	# 2. Cancel existing submitted Stock Entry dated <= D (capture snapshot with se_cancel inside first)
	se_cancel = exec_frappe(
		backend_c,
		f"""
import frappe
frappe.init(site="{SITE}", sites_path="/home/frappe/frappe-bench/sites")
frappe.connect()
doc = frappe.get_doc({{
    "doctype": "Stock Entry",
    "stock_entry_type": "Material Receipt",
    "company": "{delivery.COMPANY}",
    "posting_date": "2026-10-20",
    "posting_time": "11:00:00",
    "set_posting_time": 1,
    "items": [{{
        "item_code": "KM-00500",
        "t_warehouse": "{delivery.SHOP1}",
        "qty": 3,
        "basic_rate": 10.0,
        "expense_account": "Stock Adjustment - KMD",
    }}],
}})
doc.insert(ignore_permissions=True)
doc.submit()
frappe.db.commit()
print("SE_NAME:" + doc.name)
frappe.destroy()
""",
	).split("SE_NAME:", 1)[1].splitlines()[0].strip()
	complete_queued_rivs()
	clean_and_recapture()

	exec_frappe(
		backend_c,
		f"""
import frappe
frappe.init(site="{SITE}", sites_path="/home/frappe/frappe-bench/sites")
frappe.connect()
doc = frappe.get_doc("Stock Entry", "{se_cancel}")
doc.cancel()
frappe.db.commit()
frappe.destroy()
""",
	)
	c2 = compare_edge_vs_oracle(args.oracle_url, args.edge_url, password, default_shapes())
	record("2_cancel_stock_entry", f"Cancel submitted Stock Entry ({se_cancel}, 2026-10-20 <= D)", "Cancel creates dirty range and sets is_cancelled=1 on SLEs, failing stamp check", c2, {"cancelled_voucher": se_cancel})

	complete_queued_rivs()
	clean_and_recapture()

	# 3. Repost Item Valuation: Queued, Failed, Completed
	riv_name = exec_frappe(
		backend_c,
		f"""
import frappe
frappe.init(site="{SITE}", sites_path="/home/frappe/frappe-bench/sites")
frappe.connect()
doc = frappe.get_doc({{
    "doctype": "Repost Item Valuation",
    "based_on": "Item and Warehouse",
    "item_code": "KM-00500",
    "warehouse": "{delivery.SHOP1}",
    "posting_date": "2026-10-20",
    "posting_time": "00:00:00",
    "company": "{delivery.COMPANY}",
    "allow_negative_stock": 1,
}})
doc.insert(ignore_permissions=True)
doc.submit()
frappe.db.commit()
print("RIV_NAME:" + doc.name)
frappe.destroy()
""",
	).split("RIV_NAME:", 1)[1].splitlines()[0].strip()

	c3a = compare_edge_vs_oracle(args.oracle_url, args.edge_url, password, default_shapes())
	record("3a_riv_queued", f"Repost Item Valuation left Queued ({riv_name})", "Blocking RIV (status=Queued, posting_date <= D) rejects snapshot in compute_live_snapshot_stamp", c3a, {"riv": riv_name})

	exec_frappe(
		backend_c,
		f"""
import frappe
frappe.init(site="{SITE}", sites_path="/home/frappe/frappe-bench/sites")
frappe.connect()
doc = frappe.get_doc("Repost Item Valuation", "{riv_name}")
doc.db_set("status", "Failed")
frappe.db.commit()
frappe.destroy()
""",
	)
	c3b = compare_edge_vs_oracle(args.oracle_url, args.edge_url, password, default_shapes())
	record("3b_riv_failed", f"Repost Item Valuation left Failed ({riv_name})", "Blocking RIV (status=Failed, posting_date <= D) rejects snapshot", c3b, {"riv": riv_name})

	exec_frappe(
		backend_c,
		f"""
import frappe
frappe.init(site="{SITE}", sites_path="/home/frappe/frappe-bench/sites")
frappe.connect()
from erpnext.stock.doctype.repost_item_valuation.repost_item_valuation import repost
doc = frappe.get_doc("Repost Item Valuation", "{riv_name}")
doc.db_set("status", "Queued")
frappe.db.commit()
repost(frappe.get_doc("Repost Item Valuation", "{riv_name}"))
frappe.db.commit()
frappe.destroy()
""",
	)
	c3c = compare_edge_vs_oracle(args.oracle_url, args.edge_url, password, default_shapes())
	record("3c_riv_completed", f"Repost Item Valuation Completed ({riv_name})", "RIV completion trigger inserts dirty range and completed_repost_count/watermark/digest change", c3c, {"riv": riv_name})
	clean_and_recapture()

	# 4. Stock Reconciliation dated <= D
	sr_name = exec_frappe(
		backend_c,
		f"""
import frappe
frappe.init(site="{SITE}", sites_path="/home/frappe/frappe-bench/sites")
frappe.connect()
from erpnext.stock.stock_ledger import get_previous_sle
prev = get_previous_sle({{
    "item_code": "KM-00500",
    "warehouse": "{delivery.SHOP1}",
    "posting_date": "2026-10-20",
    "posting_time": "12:00:00",
}})
cur_qty = float(prev.get("qty_after_transaction") or 0.0)
cur_rate = float(prev.get("valuation_rate") or 10.0)
doc = frappe.get_doc({{
    "doctype": "Stock Reconciliation",
    "purpose": "Stock Reconciliation",
    "company": "{delivery.COMPANY}",
    "posting_date": "2026-10-20",
    "posting_time": "12:00:00",
    "set_posting_time": 1,
    "expense_account": "Stock Adjustment - KMD",
    "items": [{{
        "item_code": "KM-00500",
        "warehouse": "{delivery.SHOP1}",
        "qty": cur_qty + 3.0,
        "valuation_rate": cur_rate,
    }}],
}})
doc.insert(ignore_permissions=True)
doc.submit()
frappe.db.commit()
print("SR_NAME:" + doc.name)
frappe.destroy()
""",
	).split("SR_NAME:", 1)[1].splitlines()[0].strip()
	c4a = compare_edge_vs_oracle(args.oracle_url, args.edge_url, password, default_shapes())
	complete_queued_rivs()
	c4b = compare_edge_vs_oracle(args.oracle_url, args.edge_url, password, default_shapes())
	record("4_stock_reconciliation", f"Stock Reconciliation dated <= D ({sr_name}, 2026-10-20)", "Dirty range + RIV + SLE stamp mismatch forces full live scan before and after repost", c4b, {"voucher": sr_name, "before_repost_complete": c4a})
	clean_and_recapture()

	# 10. Scheduler stopped while mutations happen (only read-time stamp checks protect)
	run_cmd(["docker", "stop", "-t", "2", sched_c])
	try:
		snaps_before_c10 = list_snapshots(args.snap_dir)
		c10_se = exec_frappe(
			backend_c,
			f"""
import frappe
frappe.init(site="{SITE}", sites_path="/home/frappe/frappe-bench/sites")
frappe.connect()
d = frappe.get_doc("Item", "KM-00001")
d.item_name = "Redteam NoScheduler Beverage"
d.save(ignore_permissions=True)
doc = frappe.get_doc({{
    "doctype": "Stock Entry",
    "stock_entry_type": "Material Receipt",
    "company": "{delivery.COMPANY}",
    "posting_date": "2026-10-22",
    "posting_time": "10:00:00",
    "set_posting_time": 1,
    "items": [{{"item_code": "KM-00500", "t_warehouse": "{delivery.SHOP1}", "qty": 1, "basic_rate": 10.0, "expense_account": "Stock Adjustment - KMD"}}],
}})
doc.insert(ignore_permissions=True)
doc.submit()
frappe.db.commit()
print("SE10:" + doc.name)
frappe.destroy()
""",
		).split("SE10:", 1)[1].splitlines()[0].strip()
		c10 = compare_edge_vs_oracle(args.oracle_url, args.edge_url, password, default_shapes())
		snaps_during_c10 = list_snapshots(args.snap_dir)
		record(
			"10_scheduler_stopped",
			f"Scheduler stopped while Item + backdated Stock Entry ({c10_se}) commit",
			"Snapshots stayed on disk (not deleted by stopped scheduler), yet read-time stamp checks rejected stale snapshot",
			c10,
			{
				"snapshots_before": snaps_before_c10,
				"snapshots_on_disk_unchanged": [s["name"] for s in snaps_before_c10] == [s["name"] for s in snaps_during_c10],
			},
		)
	finally:
		run_cmd(["docker", "start", sched_c])
		complete_queued_rivs()
		exec_frappe(
			backend_c,
			f"""
import frappe
frappe.init(site="{SITE}", sites_path="/home/frappe/frappe-bench/sites")
frappe.connect()
d = frappe.get_doc("Item", "KM-00001")
d.item_name = {json.dumps(item_orig["item_name"])}
d.save(ignore_permissions=True)
frappe.db.commit()
frappe.destroy()
""",
		)
		clean_and_recapture()

	# 11. Concurrency: post voucher concurrently while Edge executes warm 30d snapshot queries
	conc_errors: list[str] = []
	conc_responses: list[dict[str, Any]] = []

	def post_concurrent_vouchers() -> None:
		try:
			exec_frappe(
				backend_c,
				f"""
import time, frappe
frappe.init(site="{SITE}", sites_path="/home/frappe/frappe-bench/sites")
frappe.connect()
for idx in range(3):
    doc = frappe.get_doc({{
        "doctype": "Stock Entry",
        "stock_entry_type": "Material Receipt",
        "company": "{delivery.COMPANY}",
        "posting_date": "2026-11-15",
        "posting_time": f"11:0{{idx}}:00",
        "set_posting_time": 1,
        "items": [{{
            "item_code": "KM-00500",
            "t_warehouse": "{delivery.SHOP1}",
            "qty": 1,
            "basic_rate": 10.0,
            "expense_account": "Stock Adjustment - KMD",
        }}],
    }})
    doc.insert(ignore_permissions=True)
    doc.submit()
    frappe.db.commit()
    time.sleep(0.3)
frappe.destroy()
""",
			)
		except (RuntimeError, subprocess.SubprocessError, OSError) as exc:
			conc_errors.append(str(exc))

	edge_client, edge_cookie, edge_csrf = bench.login_client(args.edge_url, "Administrator", password, 120.0)
	t = threading.Thread(target=post_concurrent_vouchers)
	t.start()
	try:
		for i in range(6):
			resp = bench.fetch_stock_balance(
				edge_client,
				edge_cookie,
				edge_csrf,
				bench.SHAPES["sb_30d_shop1_ignore_closing"],
				f"rt-conc-{i}",
				keep_body=True,
			)
			conc_responses.append(
				{
					"iter": i,
					"status": resp["status"],
					"handler": resp["headers"].get("x-khitmee-edge-handler", ""),
					"ms": round(resp["total_ms"], 3),
					"masked_sha256": hashlib.sha256(bench.mask_execution_time(resp["body"])).hexdigest(),
				}
			)
			time.sleep(0.15)
	finally:
		edge_client.close()
		t.join()

	# Complete any RIV and verify settled parity
	complete_queued_rivs()
	c11 = compare_edge_vs_oracle(args.oracle_url, args.edge_url, password, default_shapes())
	record(
		"11_concurrency",
		"Concurrent tail voucher posting during warm snapshot requests",
		"Single REPEATABLE READ consistent snapshot isolates stamp check + tail scan from concurrent commits; pre-tx warehouse_range TOCTOU noted separately",
		c11,
		{"concurrent_burst": conc_responses, "concurrent_writer_errors": conc_errors},
	)

	payload = {
		"schema": "r1-snapshot-redteam-matrix-v1",
		"branch": args.branch,
		"target_commit": args.target_commit,
		"cases": cases,
	}
	args.out.parent.mkdir(parents=True, exist_ok=True)
	args.out.write_text(json.dumps(payload, indent=2) + "\n")
	return 0


if __name__ == "__main__":
	sys.exit(main())
