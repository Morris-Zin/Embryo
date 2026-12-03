import base64
import hashlib
import json
import math
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "seasonal"))
sys.path.insert(0, str(Path(__file__).resolve().parent))

import evaluate_seasonal
import verify_run

ROOT = Path(__file__).resolve().parent


def start_event(client_id, voucher_type="sale", line_count=10, segment="baseline", phase="baseline"):
    return {
        "event": "voucher_start",
        "client_voucher_id": client_id,
        "type": voucher_type,
        "line_count": line_count,
        "segment": segment,
        "phase": phase,
    }


def complete_event(client_id, voucher_no, voucher_type="sale", line_count=10, phase="baseline"):
    return {
        "event": "voucher_complete",
        "client_voucher_id": client_id,
        "voucher_no": voucher_no,
        "type": voucher_type,
        "line_count": line_count,
        "phase": phase,
        "duration_ms": 100,
    }


def unknown_event(client_id, voucher_type="sale", line_count=10, phase="baseline", reason="lookup missing"):
    return {
        "event": "voucher_unknown",
        "client_voucher_id": client_id,
        "type": voucher_type,
        "line_count": line_count,
        "phase": phase,
        "duration_ms": 100,
        "reason": reason,
    }


def events_bundle(events, config=None):
    return {
        "events": events,
        "started": {e["client_voucher_id"]: e for e in events if e.get("event") == "voucher_start"},
        "completed": {e["client_voucher_id"]: e for e in events if e.get("event") == "voucher_complete"},
        "rejected": {e["client_voucher_id"]: e for e in events if e.get("event") == "voucher_reject"},
        "unknown": {e["client_voucher_id"]: e for e in events if e.get("event") == "voucher_unknown"},
        "config": config or {"run_prefix": "K6S-test-", "managers_enabled": True, "export_enabled": True},
    }


def passing_sale_rows(client_id="cid-sale", name="SI-0001"):
    return {
        "idempotency": {client_id: [{"doctype": "Sales Invoice", "name": name}]},
        "purchase_receipts": {},
        "purchase_invoices": {},
        "child_counts": {("Sales Invoice", name): [name, "10"]},
        "stock_ledger": {("Sales Invoice", name): [name, "10", "-10"]},
        "gl_entries": {("Sales Invoice", name): [name, "4", "0"]},
        "purchase_invoice_links": {},
    }


def coordinated_test_allocations(scale_num, scale_den):
    order = [
        ("sale_small", 54),
        ("sale_medium", 16),
        ("sale_large", 4),
        ("transfer", 9),
        ("purchase_cycle", 5),
    ]
    previous = {mix_key: 0 for mix_key, _per_minute in order}
    rows = []
    for minute in range(scale_den):
        step = minute + 1
        row_total = (88 * scale_num * step) // scale_den
        current = {}
        candidates = []
        for mix_key, per_minute in order:
            numerator = per_minute * scale_num * step
            lower = numerator // scale_den
            upper = -(-numerator // scale_den)
            current[mix_key] = max(previous[mix_key], lower)
            if upper > current[mix_key]:
                candidates.append(((numerator % scale_den) / scale_den, mix_key))
        needed = row_total - sum(current.values())
        for _fraction, mix_key in sorted(candidates, reverse=True)[:needed]:
            current[mix_key] += 1
        rows.append({mix_key: current[mix_key] - previous[mix_key] for mix_key, _per_minute in order})
        previous = current
    return rows


def schedule_test_segment(name="baseline", duration=60, scale_num=1, scale_den=1):
    order = [
        ("sale_small", 54, "sale", 10),
        ("sale_medium", 16, "sale", 50),
        ("sale_large", 4, "sale", 200),
        ("transfer", 9, "transfer", 50),
        ("purchase_cycle", 5, "purchase_cycle", 50),
    ]
    template = []
    allocations = coordinated_test_allocations(scale_num, scale_den)
    for minute in range(scale_den):
        for mix_key, per_minute, voucher_type, line_count in order:
            count = allocations[minute][mix_key]
            for sequence in range(count):
                template.append({
                    "mix_key": mix_key,
                    "type": voucher_type,
                    "line_count": line_count,
                    "minute": minute,
                    "sequence": sequence,
                })
    contention = []
    for minute in range(scale_den):
        for sequence in range(evaluate_seasonal.allocated_count(1, minute, scale_num, scale_den)):
            contention.append({"minute": minute, "sequence": sequence})

    def bounds(base):
        nominal = (duration / 60.0) * base * scale_num / scale_den
        minimum = max(1, math.ceil(nominal - 1e-9))
        endpoint_aligned = abs(nominal - round(nominal)) < 1e-9
        return {"nominal": nominal, "minimum": minimum, "maximum": minimum + (1 if endpoint_aligned else 0), "endpoint_aligned": endpoint_aligned}

    return {
        "name": name,
        "phase": name if name in {"baseline", "margin", "recovery"} else "overload",
        "duration_seconds": duration,
        "scale": scale_num / scale_den,
        "scale_num": scale_num,
        "scale_den": scale_den,
        "template_iterations_per_block": len(template),
        "voucher_template": template,
        "contention_template": contention,
        "arrival_bounds": {
            "regular_iterations": bounds(88),
            "contention_iterations": bounds(1),
            "search_iterations": bounds(80),
        },
        "regular_rate": {"rate": 88 * scale_num, "timeUnit": f"{scale_den}m"},
        "contention_rate": {"rate": scale_num, "timeUnit": f"{scale_den}m"},
        "search_rate": {"rate": 80 * scale_num, "timeUnit": f"{scale_den}m"},
    }


def scheduled_test_starts(segment, regular_count, contention_count):
    events = []
    template = segment["voucher_template"]
    scale_den = segment["scale_den"]
    for iteration in range(regular_count):
        entry = template[iteration % len(template)]
        entry_minute, mix_key = evaluate_seasonal.template_entry_parts(entry)
        minute = entry_minute + (iteration // len(template)) * scale_den
        shapes = evaluate_seasonal.REGULAR_TEMPLATE_SHAPES[mix_key]
        for voucher_type, line_count in shapes:
            events.append({
                "event": "voucher_start",
                "client_voucher_id": f"{segment['name']}-r{iteration}-{voucher_type}",
                "type": voucher_type,
                "line_count": line_count,
                "minute": minute,
                "segment": segment["name"],
                "phase": segment["phase"],
            })
    contention_template = segment["contention_template"]
    for iteration in range(contention_count):
        entry = contention_template[iteration % len(contention_template)]
        minute = entry["minute"] + (iteration // len(contention_template)) * scale_den
        for shop in range(6):
            events.append({
                "event": "voucher_start",
                "client_voucher_id": f"{segment['name']}-c{iteration}-sale-{shop}",
                "type": "sale",
                "line_count": 10,
                "minute": minute,
                "segment": segment["name"],
                "phase": segment["phase"],
                "contention": True,
                "warehouse": f"Shop {shop}",
                "shared_contention_item": "HOT",
            })
        events.append({
            "event": "voucher_start",
            "client_voucher_id": f"{segment['name']}-c{iteration}-transfer",
            "type": "transfer",
            "line_count": 50,
            "minute": minute,
            "segment": segment["name"],
            "phase": segment["phase"],
            "contention": True,
            "shared_contention_item": "HOT",
        })
    return events


def completions_for(starts):
    return [
        dict(
            complete_event(event["client_voucher_id"], "V-" + str(index), event["type"], event["line_count"], event["phase"]),
            segment=event["segment"],
        )
        for index, event in enumerate(starts)
    ]


class SeasonalVerifierTests(unittest.TestCase):
    def test_reconciler_passes_confirmed_sale_with_balanced_ledgers(self):
        events = events_bundle([start_event("cid-sale"), complete_event("cid-sale", "SI-0001")])
        outcome = verify_run.Reconciler(events, passing_sale_rows()).reconcile()
        self.assertTrue(outcome["passed"], outcome)
        self.assertEqual(outcome["by_type"]["sale"]["confirmed"], 1)

    def test_verifier_reconciles_large_sales_in_the_declared_posting_mode(self):
        client_id = "K6S-test-baseline-sale_large-m0-s0"
        name = "SI-0001"

        class Querier:
            def query(self, sql):
                if "`tabKhitmee Idempotency Log`" in sql:
                    return [[f"cashier@example.invalid:sale:{client_id}", "Sales Invoice", name]]
                if "`tabPurchase Receipt`" in sql or "`tabPurchase Invoice`" in sql:
                    return []
                if "`tabSales Invoice Item`" in sql:
                    return [[name, "200"]]
                if "`tabStock Ledger Entry`" in sql:
                    return [[name, "200", "-200"]]
                if "`tabGL Entry`" in sql:
                    return [[name, "4", "0"]]
                raise AssertionError(sql)

        queued_events = [
            {"event": "sale_accepted", "client_voucher_id": client_id},
            {"event": "sale_status_poll", "client_voucher_id": client_id},
            {"event": "sale_terminal", "client_voucher_id": client_id, "terminal_status": "posted"},
        ]
        synchronous = {"steady_target_rate": 100, "background_sale_min_lines": 0}
        queued = {"steady_target_rate": 0, "background_sale_min_lines": 100}
        cases = [
            ("steady", synchronous, [], set(), 0),
            ("synchronous comparison", {**synchronous, "steady_target_rate": 0}, [], set(), 0),
            ("queued", queued, queued_events, set(), 1),
            ("historical queued evidence", {}, queued_events, set(), 1),
            ("queued without queue events", queued, [], {"acceptance_event_count", "terminal_event_count"}, 1),
        ]
        cases.extend(
            (event["event"], synchronous, [event], {"unexpected_background_sale_event"}, 0)
            for event in queued_events
        )
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "k6.log"
            for label, mode, lifecycle, defects, background_rows in cases:
                with self.subTest(label=label):
                    config = {"run_id": "test", "run_prefix": "K6S-test-", **mode}
                    events = [
                        {"event": "config", "config": config},
                        start_event(client_id, line_count=200),
                        *lifecycle,
                        complete_event(client_id, name, line_count=200),
                    ]
                    path.write_text("".join(verify_run.EVENT_PREFIX + json.dumps(event) + "\n" for event in events))
                    outcome = verify_run.verify(verify_run.parse_events(path), Querier())
                    self.assertEqual({item["kind"] for item in outcome["defects"]}, defects)
                    self.assertEqual(outcome["passed"], not defects)
                    self.assertEqual(outcome["by_type"]["sale"]["confirmed"], 1)
                    self.assertEqual(len(outcome["background_posting"]["rows"]), background_rows)

    def test_verifier_requires_explicit_synchronous_mode_for_steady_run(self):
        for cutoff_setting in ({}, {"background_sale_min_lines": 100}):
            with self.subTest(cutoff_setting=cutoff_setting):
                config = {"steady_target_rate": 125, **cutoff_setting}
                events = events_bundle([start_event("cid-sale", line_count=200)], config=config)
                with self.assertRaisesRegex(ValueError, "steady run must declare synchronous sale posting"):
                    verify_run.Reconciler(events, passing_sale_rows()).reconcile()

    def test_reconciler_detects_duplicate_purchase_receipt_identity(self):
        events = events_bundle([
            start_event("cid-pr", "purchase_receipt", 50),
            complete_event("cid-pr", "PR-0001", "purchase_receipt", 50),
        ])
        rows = passing_sale_rows()
        rows["idempotency"] = {}
        rows["child_counts"] = {("Purchase Receipt", "PR-0001"): ["PR-0001", "50"]}
        rows["stock_ledger"] = {("Purchase Receipt", "PR-0001"): ["PR-0001", "50", "100"]}
        rows["gl_entries"] = {}
        rows["purchase_receipts"] = {
            "cid-pr": [
                {"name": "PR-0001", "docstatus": "1"},
                {"name": "PR-0002", "docstatus": "1"},
            ]
        }
        outcome = verify_run.Reconciler(events, rows).reconcile()
        self.assertFalse(outcome["passed"])
        self.assertIn("duplicate_document", {item["kind"] for item in outcome["defects"]})

    def test_reconciler_detects_duplicate_identity_for_all_four_voucher_types(self):
        cases = (
            ("sale", "Sales Invoice", "idempotency"),
            ("transfer", "Stock Entry", "idempotency"),
            ("purchase_receipt", "Purchase Receipt", "purchase_receipts"),
            ("purchase_invoice", "Purchase Invoice", "purchase_invoices"),
        )
        for voucher_type, doctype, source in cases:
            with self.subTest(voucher_type=voucher_type):
                client_id = "cid-" + voucher_type
                events = events_bundle([
                    start_event(client_id, voucher_type, 2),
                    complete_event(client_id, "DOC-0001", voucher_type, 2),
                ])
                refs = [
                    {"doctype": doctype, "name": "DOC-0001", "docstatus": "1"},
                    {"doctype": doctype, "name": "DOC-0002", "docstatus": "1"},
                ]
                rows = {
                    "idempotency": {},
                    "purchase_receipts": {},
                    "purchase_invoices": {},
                    "child_counts": {("Sales Invoice", "DOC-0001"): ["DOC-0001", "2"], (doctype, "DOC-0001"): ["DOC-0001", "2"]},
                    "stock_ledger": {(doctype, "DOC-0001"): ["DOC-0001", "2", "0"]},
                    "gl_entries": {(doctype, "DOC-0001"): ["DOC-0001", "2", "0"]},
                    "purchase_invoice_links": {"DOC-0001": ["DOC-0001", "0", "0"]},
                }
                rows[source][client_id] = refs
                outcome = verify_run.Reconciler(events, rows).reconcile()
                self.assertFalse(outcome["passed"])
                self.assertIn("duplicate_document", {item["kind"] for item in outcome["defects"]})
                self.assertEqual(outcome["by_type"][voucher_type]["duplicates"], 1)

    def test_reconciler_detects_missing_and_unbalanced_transfer(self):
        events = events_bundle([
            start_event("cid-transfer", "transfer", 50),
            complete_event("cid-transfer", "STE-0001", "transfer", 50),
        ])
        rows = passing_sale_rows()
        rows["idempotency"] = {"cid-transfer": [{"doctype": "Stock Entry", "name": "STE-0001"}]}
        rows["child_counts"] = {("Stock Entry", "STE-0001"): ["STE-0001", "50"]}
        rows["stock_ledger"] = {("Stock Entry", "STE-0001"): ["STE-0001", "100", "2"]}
        rows["gl_entries"] = {}
        outcome = verify_run.Reconciler(events, rows).reconcile()
        self.assertFalse(outcome["passed"])
        self.assertIn("stock_transfer_unbalanced", {item["kind"] for item in outcome["defects"]})

    def test_parse_events_extracts_json_from_k6_console_noise(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "k6.log"
            payload = {"event": "config", "config": {"run_prefix": "K6S-abc-"}}
            encoded = json.dumps(payload).replace(chr(34), chr(92) + chr(34))
            path.write_text(
                'time="x" level=info msg="KHITMEE_SEASONAL_EVENT ' + encoded + '" source=console' + chr(10),
                encoding="utf-8",
            )
            parsed = verify_run.parse_events(path)
            self.assertEqual(parsed["config"]["run_prefix"], "K6S-abc-")
            path.write_text(json.dumps({"msg": "KHITMEE_SEASONAL_EVENT " + json.dumps(payload), "level": "info"}) + chr(10), encoding="utf-8")
            parsed = verify_run.parse_events(path)
            self.assertEqual(parsed["config"]["run_prefix"], "K6S-abc-")

    def test_parse_idempotency_rows_extracts_client_id_from_user_scoped_key(self):
        rows = [["Administrator:sale:K6S-abc-baseline-sale_small-m0-s0", "Sales Invoice", "SI-0009"]]
        parsed = verify_run.parse_idempotency_rows(rows)
        self.assertEqual(parsed["K6S-abc-baseline-sale_small-m0-s0"][0]["name"], "SI-0009")

    def test_rejected_voucher_without_commit_is_not_a_correctness_defect(self):
        events = events_bundle([
            start_event("cid-sale"),
            {
                "event": "voucher_reject",
                "client_voucher_id": "cid-sale",
                "type": "sale",
                "line_count": 10,
                "phase": "baseline",
            },
        ])
        rows = passing_sale_rows()
        rows["idempotency"] = {}
        rows["child_counts"] = {}
        rows["stock_ledger"] = {}
        rows["gl_entries"] = {}
        outcome = verify_run.Reconciler(events, rows).reconcile()
        self.assertTrue(outcome["passed"], outcome)

    def test_unknown_voucher_status_is_preserved_and_missing_document_is_safe(self):
        events = events_bundle([
            start_event("cid-pr", "purchase_receipt", 50),
            unknown_event("cid-pr", "purchase_receipt", 50),
        ])
        rows = passing_sale_rows()
        rows["idempotency"] = {}
        rows["child_counts"] = {}
        rows["stock_ledger"] = {}
        rows["gl_entries"] = {}
        outcome = verify_run.Reconciler(events, rows).reconcile()
        self.assertTrue(outcome["passed"], outcome)
        self.assertEqual(outcome["by_type"]["purchase_receipt"]["unknown"], 1)

    def test_unknown_voucher_with_committed_document_is_unconfirmed(self):
        events = events_bundle([
            start_event("cid-pr", "purchase_receipt", 50),
            unknown_event("cid-pr", "purchase_receipt", 50),
        ])
        rows = passing_sale_rows()
        rows["idempotency"] = {}
        rows["child_counts"] = {("Purchase Receipt", "PR-0001"): ["PR-0001", "50"]}
        rows["stock_ledger"] = {("Purchase Receipt", "PR-0001"): ["PR-0001", "50", "100"]}
        rows["gl_entries"] = {}
        rows["purchase_receipts"] = {"cid-pr": [{"name": "PR-0001", "docstatus": "1"}]}
        outcome = verify_run.Reconciler(events, rows).reconcile()
        self.assertFalse(outcome["passed"])
        self.assertIn("unconfirmed_document", {item["kind"] for item in outcome["defects"]})

    def test_sql_like_literal_escapes_wildcards(self):
        rendered = verify_run.sql_like_contains("K6S-a%b_c")
        self.assertIn("%", rendered)
        self.assertIn("\\%", rendered)
        self.assertIn("\\_", rendered)
        self.assertTrue(rendered.endswith("ESCAPE '\\\\'"))


class SeasonalEvaluatorTests(unittest.TestCase):
    def test_steady_backlog_flags_sustained_growth_before_the_final_samples(self):
        from datetime import datetime, timezone

        def backlog_gate(backlog, wait_ms=1600):
            events = []

            def confirmed_at(scheduled, finished):
                client_id = f"sale-{len(events)}"
                events.extend([
                    {**start_event(client_id), "scheduled_at_ms": scheduled},
                    {
                        **complete_event(client_id, f"SI-{client_id}"),
                        "scheduled_to_confirmation_ms": finished - scheduled,
                        "at": datetime.fromtimestamp(finished / 1000, tz=timezone.utc).isoformat(),
                    },
                ])

            confirmed_at(0, 100)
            for index, count in enumerate(backlog, 1):
                boundary = index * 300000
                for offset in range(count):
                    confirmed_at(boundary - wait_ms - offset, boundary + 100)
            _, gate = evaluate_seasonal.steady_schedule_gates(events_bundle(events, {"steady_target_rate": 100}))
            return gate

        for growth in ([1, 2, 3, 4], [1, 2, 2, 3]):
            with self.subTest(backlog=growth):
                self.assertEqual(backlog_gate([*growth, *([0] * 8)]).status, "FAIL")
        self.assertEqual(backlog_gate([1, 1, 1, 4, *([0] * 8)]).status, "PASS")
        self.assertEqual(backlog_gate([1, 2, 3, 4, *([0] * 8)], wait_ms=500).status, "PASS")

    def test_steady_backlog_requires_latency_to_match_the_two_clocks(self):
        start = {**start_event("sale-1"), "scheduled_at_ms": 1795964400000.25}
        complete = {
            **complete_event("sale-1", "SI-1"),
            "scheduled_to_confirmation_ms": 1599.75,
            "at": "2026-11-29T15:00:01.600Z",
        }
        bundle = events_bundle([start, complete], {"steady_target_rate": 100})
        _, gate = evaluate_seasonal.steady_schedule_gates(bundle)
        self.assertEqual(gate.status, "PASS", gate)
        complete["scheduled_to_confirmation_ms"] = 1499
        _, gate = evaluate_seasonal.steady_schedule_gates(bundle)
        self.assertEqual(gate.status, "FAIL", gate)
        self.assertIn("inconsistent", gate.observed)

    def test_login_lifecycle_reports_attempts_and_cost(self):
        bundle = events_bundle([
            {"event": "auth_login_begin", "actor_user": "cashier@test.invalid"},
            {"event": "auth_login_end", "actor_user": "cashier@test.invalid", "login_http_ms": 100, "bootstrap_ms": 300},
            {"event": "auth_login_begin", "actor_user": "cashier@test.invalid"},
        ])
        report = evaluate_seasonal.login_lifecycle(bundle)
        self.assertEqual(report["begin_count"], 2)
        self.assertEqual(report["end_count"], 1)
        self.assertEqual(report["failed_or_incomplete_count"], 1)
        self.assertEqual(report["login_http_ms"]["total"], 100)
        self.assertEqual(report["bootstrap_ms"]["total"], 300)
        self.assertEqual(report["combined_ms"]["p95"], 400)
        self.assertIn("per active k6 VU actor", report["session_lifecycle"])

    def test_detail_failure_is_independent_from_cashier_latency(self):
        events = []
        for phase in ("baseline", "margin", "recovery"):
            for voucher_type in ("sale", "transfer", "purchase_receipt", "purchase_invoice"):
                line_counts = (10, 50, 200) if voucher_type == "sale" else (50,)
                for line_count in line_counts:
                    events.append(complete_event(f"{phase}-{voucher_type}-{line_count}", "V-1", voucher_type, line_count, phase))
            events.append({
                "event": "manager_detail_reject",
                "phase": phase,
                "reason": "pagination not honored: detail endpoint ignored page_length=50",
                "pagination_honored": False,
            })
        bundle = events_bundle(events)
        cashier = evaluate_seasonal.voucher_latency_gate(bundle)
        detail = evaluate_seasonal.detail_gate(bundle, True)
        self.assertEqual(cashier.status, "PASS", cashier)
        self.assertEqual(detail.status, "FAIL", detail)
        self.assertIn("pagination", detail.detail)

    def manager_core_events(self):
        events = []
        for phase in ("baseline", "margin", "recovery"):
            for group_by in ("Warehouse", "Monthly"):
                events.append({
                    "event": "manager_summary",
                    "phase": phase,
                    "group_by": group_by,
                    "warm": True,
                    "duration_ms": 100,
                })
            events.append({
                "event": "manager_detail",
                "phase": phase,
                "pagination_honored": True,
                "first_50_duration_ms": 100,
            })
        return events

    def test_manager_rejects_fail_despite_one_fast_success(self):
        for endpoint in ("detail", "summary"):
            with self.subTest(endpoint=endpoint):
                events = self.manager_core_events()
                if endpoint == "detail":
                    events.extend({
                        "event": "manager_detail_reject",
                        "phase": "baseline",
                        "reason": "synthetic timeout",
                    } for _ in range(100))
                    gate = evaluate_seasonal.detail_gate(events_bundle(events), True)
                else:
                    events.extend({
                        "event": "manager_summary_reject",
                        "phase": "baseline",
                        "group_by": "Warehouse",
                        "reason": "synthetic timeout",
                    } for _ in range(100))
                    gate = evaluate_seasonal.summary_gate(events_bundle(events), True)
                self.assertEqual(gate.status, "FAIL", gate)
                self.assertIn("reject", gate.detail + gate.observed)
                self.assertIn("100", gate.detail + gate.observed)

    def test_manager_latency_rejects_an_invalid_sample_alongside_valid_samples(self):
        cases = (
            ("manager_summary", "duration_ms", evaluate_seasonal.summary_gate),
            ("manager_detail", "first_50_duration_ms", evaluate_seasonal.detail_gate),
        )
        for kind, field, score in cases:
            events = self.manager_core_events()
            self.assertEqual(score(events_bundle(events), True).status, "PASS")
            observed = next(event for event in events if event["event"] == kind)
            for value in (None, -1, float("inf"), float("nan"), True, "100", 10**400):
                with self.subTest(kind=kind, value=value):
                    malformed = {**observed, field: value}
                    gate = score(events_bundle([*events, malformed]), True)
                    self.assertEqual(gate.status, "FAIL", gate)

    def test_normal_manager_core_phases_pass_reliability_and_latency(self):
        bundle = events_bundle(self.manager_core_events())
        self.assertEqual(evaluate_seasonal.summary_gate(bundle, True).status, "PASS")
        self.assertEqual(evaluate_seasonal.detail_gate(bundle, True).status, "PASS")

    def test_intended_overload_rejections_are_not_core_manager_failures(self):
        events = self.manager_core_events()
        events.extend([
            {"event": "voucher_reject", "client_voucher_id": "overload-sale", "phase": "overload", "reason": "admission control 429"},
            {"event": "search_reject", "phase": "overload", "reason": "admission control 429"},
            {"event": "manager_detail_reject", "phase": "overload", "reason": "overload timeout outside scored core phases"},
            {"event": "export_complete", "phase": "baseline", "row_count": 10, "body_bytes": 100, "sha256": "a" * 64},
            {"event": "export_reject", "phase": "overload", "reason": "overload timeout outside scored core phases"},
        ])
        bundle = events_bundle(events)
        overload = evaluate_seasonal.overload_failure_gate(bundle)
        self.assertEqual(overload.status, "PASS", overload)
        self.assertEqual(evaluate_seasonal.detail_gate(bundle, True).status, "PASS")
        self.assertEqual(evaluate_seasonal.summary_gate(bundle, True).status, "PASS")
        self.assertEqual(evaluate_seasonal.export_gate(bundle, True).status, "PASS")

    def test_export_success_cannot_mask_export_rejection(self):
        events = [
            {"event": "export_complete", "phase": "baseline", "row_count": 10, "body_bytes": 100, "sha256": "a" * 64},
            {"event": "export_reject", "phase": "margin", "reason": "export worker timeout"},
        ]
        gate = evaluate_seasonal.export_gate(events_bundle(events), True)
        self.assertEqual(gate.status, "FAIL", gate)
        self.assertIn("zero export rejections", gate.threshold)
        self.assertIn("export worker timeout", gate.detail)

    def test_manager_iteration_exceptions_become_endpoint_reject_evidence(self):
        scenario = (ROOT / "scenarios/seasonal.js").read_text(encoding="utf-8")
        self.assertIn("noteManagerIterationError", scenario)
        self.assertIn("'manager_summary_reject'", scenario)
        self.assertIn("'manager_detail_reject'", scenario)
        self.assertIn("'export_reject'", scenario)
        self.assertIn("attempted-request denominator", scenario)
        self.assertIn("errors{endpoint_class:${endpointClass},phase:${phase}}", scenario)
        self.assertIn("endpoint_class: 'manager_summary'", (ROOT / "lib/seasonal_runtime.js").read_text(encoding="utf-8"))
        for worker in ("summaryWarehouseReader", "summaryMonthlyReader", "invoiceDetailReader", "fullYearExportWorker"):
            start = scenario.index(f"export function {worker}(")
            body = scenario[start:scenario.index(chr(10) + "}" + chr(10), start)]
            self.assertIn("const iterationPhase = currentPhase();", body)
            self.assertIn("}, iterationPhase);", body)
            self.assertNotIn("plan, currentPhase()", body)

    def test_offered_counts_detect_missing_completion_accounting(self):
        segment = schedule_test_segment()
        starts = scheduled_test_starts(segment, 88, 1)
        config = {"run_prefix": "K6S-test-", "phases": [segment]}
        events = events_bundle(starts + completions_for(starts), config)
        gate, _rows = evaluate_seasonal.offered_counts_gate(events, {"metrics": {}})
        self.assertEqual(gate.status, "PASS", gate)
        events["started"]["orphan"] = start_event("orphan")
        gate, _rows = evaluate_seasonal.offered_counts_gate(events, {"metrics": {}})
        self.assertEqual(gate.status, "FAIL")
        self.assertIn("unaccounted", gate.detail + gate.observed)

    def test_offered_accounting_binds_each_terminal_to_its_scheduled_start(self):
        segments = [schedule_test_segment(), schedule_test_segment("overload_1", scale_num=2)]
        starts = scheduled_test_starts(segments[0], 88, 1) + scheduled_test_starts(segments[1], 176, 2)
        outcomes = completions_for(starts)
        config = {"run_prefix": "K6S-test-", "phases": segments}
        core, second = outcomes[:2]
        overload = next(event for event in outcomes if event["phase"] == "overload")
        overload_rejection = dict(overload, event="voucher_reject", status=429)
        outcomes[outcomes.index(overload)] = overload_rejection

        def accounting(raw_events):
            decision = evaluate_seasonal.evaluate_events(
                [{"event": "config", "config": config}, *raw_events], {"metrics": {}},
            )
            return next(gate for gate in decision["gates"] if gate["name"].startswith("Offered/started"))

        self.assertEqual(accounting(starts + outcomes)["status"], "PASS")
        for changed_starts, changed_outcomes, expected_detail in (
            (starts, outcomes + [core], "2 terminal outcomes"),
            (starts, [dict(core, client_voucher_id="orphan"), *outcomes[1:]], "has no voucher_start"),
            (starts, [dict(second, event="voucher_reject"), *outcomes[1:]], "2 terminal outcomes"),
            (starts, [dict(core, event="voucher_unknown", phase="overload"), *outcomes[1:]], "disagrees"),
            (
                [dict(starts[0], phase="overload"), *starts[1:]],
                [dict(core, event="voucher_unknown", phase="overload"), *outcomes[1:]],
                "invalid phase",
            ),
            (starts, [dict(core, segment="overload_1"), *outcomes[1:]], "segment"),
            (starts, [dict(core, type="transfer"), *outcomes[1:]], "type"),
            (starts, [dict(core, line_count=50), *outcomes[1:]], "line_count"),
        ):
            with self.subTest(expected_detail=expected_detail):
                gate = accounting(changed_starts + changed_outcomes)
                self.assertEqual(gate["status"], "FAIL", gate)
                self.assertIn(expected_detail, gate["detail"])

    def test_endpoint_boundary_iteration_counts_match_integer_schedule_candidates(self):
        segment = schedule_test_segment()
        config = {"run_prefix": "K6S-test-", "phases": [segment]}
        for regular_count, contention_count in ((88, 1), (89, 1), (88, 2), (89, 2)):
            starts = scheduled_test_starts(segment, regular_count, contention_count)
            events = events_bundle(starts + completions_for(starts), config)
            gate, _rows = evaluate_seasonal.offered_counts_gate(events, {"metrics": {}})
            self.assertEqual(gate.status, "PASS", (regular_count, contention_count, gate))
            result = evaluate_seasonal.evaluate_events([{"event": "config", "config": config}] + events["events"], {"metrics": {}})
            row = result["arrival_schedule"][0]
            self.assertTrue(row["matched"])
            self.assertEqual(row["regular_iterations"], regular_count)
            self.assertEqual(row["contention_iterations"], contention_count)
            json.dumps(row)
        starts = scheduled_test_starts(segment, 90, 1)
        events = events_bundle(starts + completions_for(starts), config)
        gate, _rows = evaluate_seasonal.offered_counts_gate(events, {"metrics": {}})
        self.assertEqual(gate.status, "FAIL")
        self.assertIn("integer schedule", gate.detail)

    def test_unknown_terminal_events_count_as_accounted_but_not_workflow_completion(self):
        segment = schedule_test_segment()
        starts = scheduled_test_starts(segment, 88, 1)
        outcomes = completions_for(starts)
        first = starts[0]
        outcomes[0] = unknown_event(
            first["client_voucher_id"], first["type"], first["line_count"], first["phase"], "permission-aware lookup missing"
        )
        outcomes[0]["segment"] = first["segment"]
        events = events_bundle(starts + outcomes, {"run_prefix": "K6S-test-", "phases": [segment]})
        gate, _rows = evaluate_seasonal.offered_counts_gate(events, {"metrics": {}})
        self.assertEqual(gate.status, "PASS", gate)
        self.assertIn("unknown 1", gate.observed)
        completion = evaluate_seasonal.workflow_completion_gate(events)
        self.assertEqual(completion.status, "FAIL")
        self.assertIn("unknown", completion.detail)

    def test_database_pass_must_describe_the_same_workload_without_resolving_http_unknowns(self):
        config = {"event": "config", "config": {"run_id": "run-1", "run_prefix": "K6S-run-1-"}}
        log = "".join(
            verify_run.EVENT_PREFIX + json.dumps(event) + "\n"
            for event in (config, start_event("cid"), unknown_event("cid"))
        ).encode("utf-8")
        verification = {
            "passed": True, "run_id": "run-1", "run_prefix": "K6S-run-1-",
            "k6_log_sha256": hashlib.sha256(log).hexdigest(),
            "started": 1, "completed": 0, "rejected": 0, "unknown": 1,
        }
        with tempfile.TemporaryDirectory() as td:
            logfile = Path(td) / "k6.log"
            logfile.write_bytes(log)
            events = verify_run.parse_events(logfile)
            logfile.write_bytes(log.replace(b'"cid"', b'"other-cid"'))
            different_log = verify_run.parse_events(logfile)
            logfile.write_bytes(log.splitlines(keepends=True)[0])
            empty_run = verify_run.parse_events(logfile)
        self.assertEqual(evaluate_seasonal.correctness_gate(verification, events).status, "PASS")
        self.assertEqual(evaluate_seasonal.workflow_completion_gate(events).status, "FAIL")
        self.assertEqual(evaluate_seasonal.correctness_gate(verification, different_log).status, "FAIL")
        empty_receipt = {**verification, **verify_run.workload_identity(empty_run)}
        self.assertEqual(evaluate_seasonal.correctness_gate(empty_receipt, empty_run).status, "FAIL")
        no_digest = {key: value for key, value in verification.items() if key != "k6_log_sha256"}
        self.assertEqual(evaluate_seasonal.correctness_gate(no_digest, events).status, "FAIL")
        for changes in ({"run_id": "other-run"}, {"run_prefix": "other-prefix"}, {"unknown": 0}, {"started": True}):
            with self.subTest(changes=changes):
                gate = evaluate_seasonal.correctness_gate({**verification, **changes}, events)
                self.assertEqual(gate.status, "FAIL", gate)

    def retry_witness_events(self, voucher_type, mix_key, *, purchase_recovery):
        client_id = f"K6S-test-baseline-{mix_key}-m0-s0"
        start = dict(start_event(client_id, voucher_type, 50), minute=0, sequence=0, mix_key=mix_key)
        voucher_no = "DOC-0001"
        complete = dict(
            complete_event(client_id, voucher_no, voucher_type, 50),
            minute=0,
            sequence=0,
            mix_key=mix_key,
            lost_ack=True,
            retried=True,
            retry_confirmed=True,
            first_committed_voucher=voucher_no,
            attempts=1 if purchase_recovery else 2,
            recovery_attempted=purchase_recovery,
            recovery_reads=2 if purchase_recovery else 0,
            reconciled=purchase_recovery,
            resubmitted=not purchase_recovery,
            retry_overlap=True,
            retry_overlap_mode="submit_plus_readonly_recovery_batch" if purchase_recovery else "duplicate_idempotent_submit_batch",
            concurrent_attempts=2,
        )
        overlap = dict(
            start,
            event="voucher_retry_overlap",
            mode=complete["retry_overlap_mode"],
            concurrent_attempts=2,
            first_inflight=True,
        )
        return [start, overlap, complete]

    def test_retry_identity_accepts_purchase_read_only_recovery(self):
        events = []
        events += self.retry_witness_events("sale", "sale_small", purchase_recovery=False)
        events += self.retry_witness_events("transfer", "transfer", purchase_recovery=False)
        events += self.retry_witness_events("purchase_receipt", "purchase_receipt", purchase_recovery=True)
        events += self.retry_witness_events("purchase_invoice", "purchase_invoice", purchase_recovery=True)
        gate = evaluate_seasonal.retry_identity_gate(events_bundle(events))
        self.assertEqual(gate.status, "PASS", gate)

    def test_retry_identity_rejects_post_commit_only_retry_evidence(self):
        events = []
        for voucher_type, mix_key, purchase in (
            ("sale", "sale_small", False),
            ("transfer", "transfer", False),
            ("purchase_receipt", "purchase_receipt", True),
            ("purchase_invoice", "purchase_invoice", True),
        ):
            events += self.retry_witness_events(voucher_type, mix_key, purchase_recovery=purchase)
        for event in events:
            if event.get("event") == "voucher_complete":
                event["retry_overlap"] = False
        gate = evaluate_seasonal.retry_identity_gate(events_bundle(events))
        self.assertEqual(gate.status, "FAIL")
        self.assertIn("in flight", gate.threshold)

    def test_retry_identity_rejects_purchase_resubmission_evidence(self):
        events = []
        events += self.retry_witness_events("sale", "sale_small", purchase_recovery=False)
        events += self.retry_witness_events("transfer", "transfer", purchase_recovery=False)
        events += self.retry_witness_events("purchase_receipt", "purchase_receipt", purchase_recovery=False)
        events += self.retry_witness_events("purchase_invoice", "purchase_invoice", purchase_recovery=True)
        gate = evaluate_seasonal.retry_identity_gate(events_bundle(events))
        self.assertNotEqual(gate.status, "PASS", gate)
        self.assertIn("purchase_receipt", gate.detail + gate.observed)

    def actor_config(self):
        return {
            "cashier": {"actor": "cashier", "user": "cashier@test.invalid", "authorization": "submit"},
            "summary_warehouse": {"actor": "summary_warehouse", "user": "warehouse@test.invalid", "authorization": "read"},
            "summary_monthly": {"actor": "summary_monthly", "user": "monthly@test.invalid", "authorization": "read"},
            "detail_reader": {"actor": "detail_reader", "user": "detail@test.invalid", "authorization": "read"},
            "export_requester": {"actor": "export_requester", "user": "export@test.invalid", "authorization": "export"},
        }

    def report_windows(self):
        return {
            "year_to_date": {"scope": "year_to_date", "from_date": "2026-01-01", "to_date": "2026-11-26"},
            "full_year": {"scope": "full_year", "from_date": "2025-11-27", "to_date": "2026-11-26"},
        }

    def test_evaluate_events_exposes_reusable_json_result_and_hash_only_outputs(self):
        config = {
            "run_prefix": "K6S-test-",
            "managers_enabled": True,
            "export_enabled": True,
            "actors": self.actor_config(),
            "report_windows": self.report_windows(),
            "phases": [],
        }
        digest = "a" * 64
        events = [
            {"event": "config", "config": config},
            {
                "event": "manager_summary",
                "observation_id": "summary/0",
                "phase": "baseline",
                "segment": "baseline",
                "group_by": "Warehouse",
                "actor": "summary_warehouse",
                "actor_user": "warehouse@test.invalid",
                "window_scope": "year_to_date",
                "window_from_date": "2026-01-01",
                "window_to_date": "2026-11-26",
                "result_sha256": digest,
            },
            {
                "event": "manager_detail",
                "observation_id": "detail/0",
                "phase": "baseline",
                "segment": "baseline",
                "actor": "detail_reader",
                "actor_user": "detail@test.invalid",
                "window_scope": "year_to_date",
                "window_from_date": "2026-01-01",
                "window_to_date": "2026-11-26",
                "first_page_sha256": "b" * 64,
            },
            {
                "event": "export_complete",
                "observation_id": "export/0",
                "phase": "baseline",
                "segment": "baseline",
                "actor": "export_requester",
                "actor_user": "export@test.invalid",
                "window_scope": "full_year",
                "window_from_date": "2025-11-27",
                "window_to_date": "2026-11-26",
                "sha256": "c" * 64,
                "row_count": 2,
                "body_bytes": 128,
            },
        ]
        result = evaluate_seasonal.evaluate_events(events, {"metrics": {}})
        self.assertIn("passed", result)
        self.assertEqual(result["scope"], "standalone seasonal workload")
        self.assertEqual(result["report_windows"], self.report_windows())
        self.assertEqual([output["output_type"] for output in result["manager_outputs"]], [
            "ordered_financial_summary",
            "invoice_detail_first_page",
            "full_year_export_body",
        ])
        serialized = json.dumps(result)
        self.assertIn("canonical_json", serialized)
        forbidden_output_keys = {"customer", "customer_name", "items", "rows", "result", "body"}
        for output in result["manager_outputs"]:
            self.assertTrue(forbidden_output_keys.isdisjoint(output.keys()), output)
        self.assertTrue(all(len(output["sha256"]) == 64 for output in result["manager_outputs"]))

    def test_actor_and_report_window_gates_fail_closed(self):
        empty = events_bundle([], {"managers_enabled": True, "phases": []})
        self.assertEqual(evaluate_seasonal.actor_separation_gate(empty).status, "FAIL")
        self.assertEqual(evaluate_seasonal.report_window_gate(empty).status, "FAIL")
        config = {
            "managers_enabled": True,
            "actors": self.actor_config(),
            "report_windows": self.report_windows(),
        }
        config["actors"]["export_requester"]["user"] = "warehouse@test.invalid"
        duplicate = events_bundle([], config)
        self.assertEqual(evaluate_seasonal.actor_separation_gate(duplicate).status, "FAIL")

    def test_manager_output_interpretation_requires_group_by(self):
        digest = "a" * 64
        base = {
            "event": "manager_summary",
            "observation_id": "summary/0",
            "actor": "summary_warehouse",
            "actor_user": "warehouse@test.invalid",
            "window_scope": "year_to_date",
            "window_from_date": "2026-01-01",
            "window_to_date": "2026-11-26",
            "result_sha256": digest,
        }
        missing = events_bundle([dict(base)])
        gate = evaluate_seasonal.comparable_manager_output_gate(missing, True)
        self.assertEqual(gate.status, "FAIL")
        self.assertIn("ordered_financial_summary/Warehouse", gate.detail)
        grouped = events_bundle([dict(base, group_by="Warehouse")])
        outputs = evaluate_seasonal.collect_manager_outputs(grouped)
        self.assertEqual(outputs[0]["group_by"], "Warehouse")

    def test_margin_uses_nonintegral_stream_bounds_and_integer_shape_vectors(self):
        segment = schedule_test_segment("margin", 900, 5, 4)
        regular = segment["arrival_bounds"]["regular_iterations"]
        contention = segment["arrival_bounds"]["contention_iterations"]
        self.assertEqual((regular["nominal"], regular["minimum"], regular["maximum"]), (1650.0, 1650, 1651))
        self.assertEqual((contention["nominal"], contention["minimum"], contention["maximum"]), (18.75, 19, 19))
        vectors = []
        for regular_count in (regular["minimum"], regular["maximum"]):
            for contention_count in sorted({contention["minimum"], contention["maximum"]}):
                matrix = evaluate_seasonal.scheduled_arrival_matrix(segment, regular_count, contention_count)
                totals = evaluate_seasonal.matrix_shape_totals(matrix)
                self.assertTrue(all(isinstance(value, int) for value in totals.values()))
                vectors.append((sum(totals.values()), tuple(sorted(totals.items()))))
        self.assertEqual(len(set(vectors[0][1])), len(vectors[0][1]))
        shape_vectors = [dict(vector[1]) for vector in vectors]
        for totals in shape_vectors:
            self.assertEqual(totals[("sale", 50)], 300)
            self.assertEqual(totals[("sale", 200)], 75)
            self.assertIn(totals[("purchase_receipt", 50)], (93, 94))
            self.assertEqual(totals[("purchase_receipt", 50)], totals[("purchase_invoice", 50)])
        self.assertEqual(evaluate_seasonal.validate_template_structure(segment), [])

        compressed = dict(segment)
        compressed["voucher_template"] = [evaluate_seasonal.template_entry_parts(entry) for entry in segment["voucher_template"]]
        regular_count = regular["minimum"]
        contention_count = contention["minimum"]
        starts = scheduled_test_starts(compressed, regular_count, contention_count)
        events = events_bundle(starts + completions_for(starts), {"run_prefix": "K6S-test-", "phases": [compressed]})
        gate, _rows = evaluate_seasonal.offered_counts_gate(events, {"metrics": {}})
        self.assertEqual(gate.status, "PASS", gate)


    def test_canonical_json_replay_vector(self):
        value = {"b": [2, {"a": "x"}], "a": 1}
        self.assertEqual(evaluate_seasonal.canonical_json_text(value), '{"a":1,"b":[2,{"a":"x"}]}')
        self.assertEqual(
            evaluate_seasonal.canonical_json_sha256(value),
            "2c77e8e42231c5a2b199e37b8c1225614c241a3b2e7623a7ebd6f17815a4a738",
        )
        self.assertEqual(evaluate_seasonal.canonical_json_text({"n": 1.0}), '{"n":1}')


    def test_sale_basket_latency_classes_are_independent_and_missing_classes_fail(self):
        def sale_events():
            events = []
            for phase in ("baseline", "margin", "recovery"):
                for line_count in (10, 200):
                    events.append(complete_event(f"{phase}-sale-{line_count}", "V", "sale", line_count, phase))
                for index in range(20):
                    event = complete_event(f"{phase}-sale-50-{index}", "V", "sale", 50, phase)
                    event["duration_ms"] = 2000 if index >= 18 else 100
                    events.append(event)
                for voucher_type in ("transfer", "purchase_receipt", "purchase_invoice"):
                    events.append(complete_event(f"{phase}-{voucher_type}", "V", voucher_type, 50, phase))
            return events

        gate = evaluate_seasonal.voucher_latency_gate(events_bundle(sale_events()))
        self.assertEqual(gate.status, "FAIL", gate)
        self.assertIn("sale/50-lines", gate.detail)
        self.assertIn("baseline/sale/50-lines: 2000.0 ms (n=20)", gate.observed)

        missing_50 = [event for event in sale_events() if not (event["type"] == "sale" and event["line_count"] == 50)]
        missing_gate = evaluate_seasonal.voucher_latency_gate(events_bundle(missing_50))
        self.assertEqual(missing_gate.status, "FAIL", missing_gate)
        self.assertIn("sale/50-lines: no data (n=0)", missing_gate.observed)

    def test_steady_cashier_latency_requires_every_confirmation_sample(self):
        events = [
            complete_event(f"sale-{size}", "SI", "sale", size) for size in (10, 50, 200)
        ] + [
            complete_event(kind, "V", kind, 50) for kind in ("transfer", "purchase_receipt", "purchase_invoice")
        ]
        for event in events:
            event["scheduled_to_confirmation_ms"] = 100
        suspect = complete_event("another-50", "SI2", "sale", 50)
        suspect["scheduled_to_confirmation_ms"] = 100
        bundle = events_bundle([*events, suspect], {"steady_target_rate": 100})
        for scheduled, field in ((False, "duration_ms"), (True, "scheduled_to_confirmation_ms")):
            self.assertEqual(evaluate_seasonal.voucher_latency_gate(bundle, scheduled).status, "PASS")
            for value in (None, -1, float("inf"), float("nan"), True):
                with self.subTest(field=field, value=value):
                    suspect[field] = value
                    gate = evaluate_seasonal.voucher_latency_gate(bundle, scheduled)
                    self.assertEqual(gate.status, "FAIL", gate)
                    self.assertIn("sale/50-lines", gate.detail)
            suspect[field] = 100

    def test_adr0006_amendment_checks_both_clocks_for_only_200_line_sales(self):
        for rate in (100, 125):
            with self.subTest(rate=rate):
                sales = [complete_event(f"sale-{size}", "SI", "sale", size) for size in (10, 50, 200)]
                others = [
                    complete_event(kind, "V", kind, 50)
                    for kind in ("transfer", "purchase_receipt", "purchase_invoice")
                ]
                for event in [*sales, *others]:
                    event["duration_ms"] = 100
                    event["scheduled_to_confirmation_ms"] = 100
                large = sales[-1]
                large.update(duration_ms=4000, scheduled_to_confirmation_ms=4000, http_submit_to_confirmation_ms=4000)
                bundle = events_bundle([*sales, *others], {"steady_target_rate": rate})

                def amended_gate(scheduled):
                    return evaluate_seasonal.voucher_latency_gate(
                        bundle, scheduled, adr0006_large_sale_amendment=True,
                    )

                for scheduled in (False, True):
                    self.assertEqual(evaluate_seasonal.voucher_latency_gate(bundle, scheduled).status, "FAIL")
                    self.assertEqual(amended_gate(scheduled).status, "PASS")
                for scheduled, field in ((False, "http_submit_to_confirmation_ms"), (True, "scheduled_to_confirmation_ms")):
                    for value in (4000.01, None):
                        large[field] = value
                        self.assertEqual(amended_gate(scheduled).status, "FAIL")
                    large[field] = 4000
                sales[1]["duration_ms"] = 1500
                self.assertIn("sale/50-lines", amended_gate(False).detail)
                others[0]["scheduled_to_confirmation_ms"] = 1500
                self.assertIn("transfer", amended_gate(True).detail)

    def test_workload_evaluator_requires_explicit_matching_amendment(self):
        config = {
            "steady_target_rate": 100,
            "adr0006_large_sale_amendment": True,
            "managers_enabled": True,
        }
        with self.assertRaisesRegex(ValueError, "ADR 0006"):
            evaluate_seasonal.evaluate_events(events_bundle([], config), {})
        for change in ({"steady_target_rate": 0}, {"managers_enabled": False}, {"adr0006_large_sale_amendment": False}):
            with self.subTest(change=change), self.assertRaisesRegex(ValueError, "ADR 0006"):
                evaluate_seasonal.evaluate_events(
                    events_bundle([], {**config, **change}), {}, adr0006_large_sale_amendment=True,
                )
        with self.assertRaisesRegex(ValueError, "ADR 0006"):
            evaluate_seasonal.evaluate_events(
                events_bundle([], config), {}, cashier_only=True, adr0006_large_sale_amendment=True,
            )

    def test_cashier_only_cli_verdict_uses_shared_actor_gate(self):
        config = {
            "run_prefix": "K6S-test-",
            "managers_enabled": False,
            "export_enabled": False,
            "actors": {"cashier": {"actor": "cashier", "user": "cashier@test.invalid", "authorization": "submit"}},
            "report_windows": self.report_windows(),
            "phases": [],
        }
        mismatch = {"event": "voucher_start", "actor": "cashier", "actor_user": "wrong@test.invalid", "client_voucher_id": "x"}
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            log = root / "k6.log"
            log.write_text(
                "noise KHITMEE_SEASONAL_EVENT " + json.dumps({"event": "config", "config": config}) + chr(10)
                + "noise KHITMEE_SEASONAL_EVENT " + json.dumps(mismatch) + chr(10)
            )
            summary = root / "summary.json"
            summary.write_text('{"metrics": {}}')
            stats = root / "stats.csv"
            stats.write_text('')
            args = SimpleNamespace(
                k6_log=str(log), k6_summary=str(summary), stats_csv=str(stats), verification=None,
                attribution=None, cashier_only=True, run_label="actor-regression",
            )

            def passing_gate(*_args, **_kwargs):
                return evaluate_seasonal.Gate("pass", "PASS", "ok", "required")

            originals = {}
            replacements = {
                "discovery_gate": passing_gate,
                "report_window_gate": passing_gate,
                "offered_counts_gate": lambda *_a, **_k: (evaluate_seasonal.Gate("counts", "PASS", "ok", "required"), []),
                "per_minute_mix_gate": passing_gate,
                "approved_margin_rate_gate": passing_gate,
                "voucher_latency_gate": passing_gate,
                "contention_gate": passing_gate,
                "latency_gate": lambda name, *_a, **_k: evaluate_seasonal.Gate(name, "PASS", "ok", "required"),
                "correctness_gate": passing_gate,
                "retry_identity_gate": passing_gate,
                "workflow_completion_gate": passing_gate,
                "overload_failure_gate": passing_gate,
                "recovery_gate": passing_gate,
                "memory_gates": lambda *_a, **_k: [],
                "summary_gate": passing_gate,
                "detail_gate": passing_gate,
                "export_gate": passing_gate,
                "comparable_manager_output_gate": passing_gate,
            }
            for name, replacement in replacements.items():
                originals[name] = getattr(evaluate_seasonal, name)
                setattr(evaluate_seasonal, name, replacement)
            try:
                verdict, _markdown = evaluate_seasonal.evaluate(args)
            finally:
                for name, original in originals.items():
                    setattr(evaluate_seasonal, name, original)
        self.assertEqual(verdict, "NO-GO")
        self.assertIn("Authorized exact distinct actor users", evaluate_seasonal.CASHIER_REQUIRED_GATE_NAMES)

class SeasonalPlanNodeTests(unittest.TestCase):
    def context(self):
        distribution = ["Dist Hub 1", "Dist Hub 2"]
        retail = ["Shop 1", "Shop 2", "Shop 3", "Shop 4"]
        warehouses = [{"name": name, "role": "distribution"} for name in distribution] + [
            {"name": name, "role": "retail"} for name in retail
        ]
        items = [{"item_code": f"ITEM-{i:04d}", "item_name": f"Item {i}", "uom": "Nos", "rate": 20 + i} for i in range(1, 221)]
        in_stock = {}
        for name in distribution:
            in_stock[name.lower()] = {"warehouse": name, "items": [{"item_code": item["item_code"], "qty": 10000, "uom": "Nos"} for item in items[:200]]}
        for name in retail:
            in_stock[name.lower()] = {"warehouse": name, "items": [{"item_code": item["item_code"], "qty": 10000, "uom": "Nos"} for item in items[:50]]}
        return {
            "raw": {"seed_id": "offline-test"},
            "items": items,
            "warehouses": warehouses,
            "inStock": in_stock,
            "suppliers": ["Supplier 1"],
            "company": "Khitmee",
            "reportWindow": {"from_date": "2025-01-01", "to_date": "2025-12-31"},
            "defaultUom": "Nos",
            "defaultCustomer": "Walk-in Customer",
            "defaultPriceList": "Standard Selling",
            "defaultCurrency": "USD",
            "paymentMode": "Cash",
        }

    def test_queue_age_parser_never_fabricates_a_zero(self):
        node = shutil.which("node") or shutil.which("node.exe")
        if not node:
            self.skipTest("node is unavailable")
        source = (ROOT / "lib/seasonal_runtime.js").read_text(encoding="utf-8")
        start = source.index("function finiteNumberOrNull(value) {")
        end = source.index("\n}\n", start) + 2
        script = source[start:end] + """
const cases = [false, true, '', '   ', [], [0], {}, null, undefined, NaN, Infinity, 'abc', '1e', 0, 3.5, '7', ' 2.25 ', '-1'];
console.log(JSON.stringify(cases.map((value) => finiteNumberOrNull(value))));
"""
        result = subprocess.run([node, "-"], input=script, text=True, capture_output=True, check=False)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(
            json.loads(result.stdout),
            [None, None, None, None, None, None, None, None, None, None, None, None, None, 0, 3.5, 7, 2.25, -1],
        )

    def test_plan_mix_and_exact_200_line_baskets(self):
        node = shutil.which("node") or shutil.which("node.exe")
        if not node:
            self.skipTest("node is unavailable")
        module = (ROOT / "lib/seasonal_plan.js").read_bytes()
        plan_uri = "data:text/javascript;base64," + base64.b64encode(module).decode("ascii")
        script = f"""
globalThis.__ENV = {{SEASONAL_PROFILE:'smoke', RUN_ID:'offline-test', PERF_USER:'cashier@test.invalid',
  PERF_PASSWORD:'fixture', REPORT_TO_DATE:'2026-11-26', EXPORT_FROM_DATE:'2025-11-27'}};
for (const role of ['WAREHOUSE', 'MONTHLY', 'DETAIL', 'EXPORT']) {{
  __ENV['SEASONAL_MANAGER_' + role + '_USER'] = role.toLowerCase() + '@test.invalid';
  __ENV['SEASONAL_MANAGER_' + role + '_PASSWORD'] = 'fixture';
}}
const planModule = await import('{plan_uri}');
const context = {json.dumps(self.context())};
const plan = planModule.buildSeasonalPlan(__ENV, context);
const env100 = Object.assign({{}}, __ENV, {{SEASONAL_REGULAR_VOUCHERS_PER_MINUTE: '100'}});
const plan100 = planModule.buildSeasonalPlan(env100, context);
const baseline = plan.segments[0];
const perMinute = {{}};
for (const entry of baseline.template) perMinute[entry.mixKey] = (perMinute[entry.mixKey] || 0) + 1;
const large = baseline.template.find((entry) => entry.mixKey === 'sale_large');
const lines = planModule.deterministicLines(context, plan.warehouses.distribution[0], 200, 'test-basket', {{distribution: true}});
console.log(JSON.stringify({{
  templateLength: baseline.template.length,
  perMinute,
  lines: lines.length,
  distinct: new Set(lines.map((line) => line.item_code)).size,
  rate88: baseline.regularRate.rate,
  rate100: plan100.segments[0].regularRate.rate,
  timeUnit100: plan100.segments[0].regularRate.timeUnit,
  marginRate100: plan100.segments[1].regularRate.rate,
  marginTimeUnit100: plan100.segments[1].regularRate.timeUnit,
  publicConfig: planModule.publicPlanConfig(plan),
  retryClasses: ['sale_small', 'sale_large', 'transfer', 'purchase_receipt', 'purchase_invoice'].filter(
    mixKey => planModule.retryWitness({{segment: 'baseline', minute: 0, sequence: 0, mixKey}})),
  secondRetry: planModule.retryWitness({{segment: 'baseline', minute: 0, sequence: 1, mixKey: 'sale_small'}}),
}}));
"""
        result = subprocess.run([node, "--input-type=module", "-"], input=script,
                                text=True, capture_output=True, check=False)
        self.assertEqual(result.returncode, 0, result.stderr)
        payload = json.loads(result.stdout)
        self.assertEqual(payload["templateLength"], 88)
        self.assertEqual(payload["retryClasses"], ["sale_small", "transfer", "purchase_receipt", "purchase_invoice"])
        self.assertFalse(payload["secondRetry"])
        self.assertEqual(payload["rate88"], 88)
        self.assertEqual((payload["rate100"], payload["timeUnit100"]), (2200, "22m"))
        self.assertEqual((payload["marginRate100"], payload["marginTimeUnit100"]), (11000, "88m"))
        self.assertEqual(payload["perMinute"]["sale_small"], 54)
        self.assertEqual(payload["perMinute"]["sale_medium"], 16)
        self.assertEqual(payload["perMinute"]["sale_large"], 4)
        self.assertEqual(payload["perMinute"]["transfer"], 9)
        self.assertEqual(payload["perMinute"]["purchase_cycle"], 5)
        self.assertEqual(payload["lines"], 200)
        self.assertEqual(payload["distinct"], 200)
        public_config = payload["publicConfig"]
        baseline_public = public_config["phases"][0]
        margin_public = public_config["phases"][1]
        self.assertEqual(evaluate_seasonal.validate_template_structure(margin_public), [])
        self.assertEqual(len(margin_public["voucher_template"]), 440)
        bounds = baseline_public["arrival_bounds"]
        self.assertEqual((bounds["regular_iterations"]["minimum"], bounds["regular_iterations"]["maximum"]), (176, 177))
        self.assertEqual((bounds["contention_iterations"]["minimum"], bounds["contention_iterations"]["maximum"]), (2, 3))
        matrix = evaluate_seasonal.scheduled_arrival_matrix(baseline_public, 176, 2)
        totals = evaluate_seasonal.matrix_shape_totals(matrix)
        self.assertEqual(totals[("sale", 10)], 120)
        self.assertEqual(totals[("sale", 50)], 32)
        self.assertEqual(totals[("sale", 200)], 8)
        self.assertEqual(totals[("transfer", 50)], 20)
        self.assertEqual(totals[("purchase_receipt", 50)], 10)
        self.assertEqual(totals[("purchase_invoice", 50)], 10)
        document_lines = sum(line_count * count for (_voucher_type, line_count), count in totals.items())
        self.assertEqual(document_lines, 6400)
        self.assertEqual(public_config["report_windows"]["year_to_date"]["from_date"], "2026-01-01")
        self.assertEqual(public_config["report_windows"]["full_year"]["from_date"], "2025-11-27")
        self.assertEqual(len({actor["user"] for actor in public_config["actors"].values()}), 5)
        self.assertNotIn("expected_vouchers", json.dumps(public_config))
        self.assertIsInstance(baseline_public["voucher_template"][0], list)
        self.assertNotIn("fixture", json.dumps(public_config))


    def test_contention_transfer_client_ids_are_unique_across_fractional_bursts(self):
        node = shutil.which("node") or shutil.which("node.exe")
        if not node:
            self.skipTest("node is unavailable")
        module = (ROOT / "lib/seasonal_plan.js").read_bytes()
        plan_uri = "data:text/javascript;base64," + base64.b64encode(module).decode("ascii")
        script = f"""
const planModule = await import('{plan_uri}');
const settings = {{runId: 'offline-test', seed: 'seed'}};
const ids = [];
for (const sequence of [0, 1]) {{
  const work = {{
    segment: 'overload_step_1', mixKey: 'contention_transfer', minute: 2,
    sequence: planModule.contentionTransferSequence(sequence),
  }};
  ids.push(planModule.makeClientVoucherId(settings, work));
}}
const saleIds = [];
for (const sequence of [0, 1]) {{
  for (let shop = 0; shop < 6; shop += 1) {{
    saleIds.push(planModule.makeClientVoucherId(settings, {{
      segment: 'overload_step_1', mixKey: 'contention_sale', minute: 2,
      sequence: planModule.contentionSaleSequence(sequence, shop),
    }}));
  }}
}}
console.log(JSON.stringify({{ids, unique: new Set(ids).size, saleUnique: new Set(saleIds).size}}));
"""
        result = subprocess.run([node, "--input-type=module", "-"], input=script,
                                text=True, capture_output=True, check=False)
        self.assertEqual(result.returncode, 0, result.stderr)
        payload = json.loads(result.stdout)
        self.assertEqual(payload["unique"], 2, payload)
        self.assertEqual(payload["saleUnique"], 12, payload)
        self.assertIn("-s0", payload["ids"][0])
        self.assertIn("-s1", payload["ids"][1])



class SeasonalPurchaseRecoveryNodeTests(unittest.TestCase):
    def test_lookup_uses_client_identity_and_validation_requires_identical_linked_document(self):
        node = shutil.which("node") or shutil.which("node.exe")
        if not node:
            self.skipTest("node is unavailable")
        module = (ROOT / "lib/purchase_recovery.js").read_bytes()
        module_uri = "data:text/javascript;base64," + base64.b64encode(module).decode("ascii")
        script = """
const recovery = await import(%s);
function built(type) {
  const clientVoucherId = 'K6S-seed-baseline-' + type + '-m0-s0';
  const childDoctype = type === 'purchase_receipt' ? 'Purchase Receipt Item' : 'Purchase Invoice Item';
  const doctype = type === 'purchase_receipt' ? 'Purchase Receipt' : 'Purchase Invoice';
  const row = {
    doctype: childDoctype,
    name: 'draft-item-1',
    parent: 'draft-parent',
    parenttype: doctype,
    parentfield: 'items',
    idx: 1,
    item_code: 'ITEM-0001',
    qty: 2,
    uom: 'Nos',
    warehouse: 'Dist Hub 1',
    rate: 14.25,
  };
  if (type === 'purchase_invoice') {
    row.purchase_receipt = 'PR-0001';
    row.pr_detail = 'PR-0001-item-1';
  }
  const doc = {
    doctype,
    name: 'draft-parent',
    docstatus: 0,
    supplier: 'Supplier 1',
    company: 'Khitmee',
    posting_date: '2026-11-27',
    set_warehouse: 'Dist Hub 1',
    currency: 'USD',
    conversion_rate: 1,
    remarks: 'Khitmee seasonal client_voucher_id=' + clientVoucherId,
    items: [row],
  };
  if (type === 'purchase_invoice') doc.bill_no = clientVoucherId;
  return {clientVoucherId, work: {type}, document: doc};
}
const receipt = built('purchase_receipt');
const invoice = built('purchase_invoice');
const observerOnlyName = 'PR-OBSERVER-ONLY';
const receiptSpec = recovery.purchaseLookupSpec(receipt);
const invoiceSpec = recovery.purchaseLookupSpec(invoice);
const receiptDoc = Object.assign({}, receipt.document, {name: 'PR-0001', docstatus: 1, __islocal: 0});
const invoiceDoc = Object.assign({}, invoice.document, {name: 'PI-0001', docstatus: 1, __islocal: 0});
const changedRate = JSON.parse(JSON.stringify(receiptDoc));
changedRate.items[0].rate = 14.26;
const badLink = JSON.parse(JSON.stringify(invoiceDoc));
badLink.items[0].pr_detail = 'different-row';
console.log(JSON.stringify({
  receiptSpec,
  invoiceSpec,
  specHasObserverName: JSON.stringify(receiptSpec).includes(observerOnlyName),
  validReceipt: recovery.validateRecoveredPurchaseDocument(receiptDoc, receipt).ok,
  validInvoice: recovery.validateRecoveredPurchaseDocument(invoiceDoc, invoice).ok,
  missingZeroRejected: !recovery.validateRecoveredPurchaseDocument(
    {...invoiceDoc, update_stock: null}, {...invoice, document: {...invoice.document, update_stock: 0}}).ok,
  changedRateRejected: !recovery.validateRecoveredPurchaseDocument(changedRate, receipt).ok,
  badLinkRejected: !recovery.validateRecoveredPurchaseDocument(badLink, invoice).ok,
  purchaseTimeoutResubmits: recovery.mayResubmitAfterSubmitResponse('purchase_receipt', null),
  purchase408Resubmits: recovery.mayResubmitAfterSubmitResponse('purchase_receipt', {status: 408, body: ''}),
  sale408Resubmits: recovery.mayResubmitAfterSubmitResponse('sale', {status: 408, body: ''}),
  transferServerErrorResubmits: recovery.mayResubmitAfterSubmitResponse('transfer', {status: 500, body: ''}),
}));
""" % (json.dumps(module_uri),)
        result = subprocess.run([node, "--input-type=module", "-"], input=script,
                                text=True, capture_output=True, check=False)
        self.assertEqual(result.returncode, 0, result.stderr)
        payload = json.loads(result.stdout)
        self.assertFalse(payload["specHasObserverName"])
        self.assertEqual(payload["receiptSpec"]["filters"], [[
            "Purchase Receipt", "remarks", "=", "Khitmee seasonal client_voucher_id=K6S-seed-baseline-purchase_receipt-m0-s0"
        ]])
        self.assertEqual(payload["invoiceSpec"]["filters"], [[
            "Purchase Invoice", "bill_no", "=", "K6S-seed-baseline-purchase_invoice-m0-s0"
        ]])
        self.assertEqual(payload["receiptSpec"]["limitPageLength"], 2)
        self.assertTrue(payload["validReceipt"], payload)
        self.assertTrue(payload["validInvoice"], payload)
        self.assertTrue(payload["missingZeroRejected"], payload)
        self.assertTrue(payload["changedRateRejected"], payload)
        self.assertTrue(payload["badLinkRejected"], payload)
        self.assertFalse(payload["purchaseTimeoutResubmits"], payload)
        self.assertFalse(payload["purchase408Resubmits"], payload)
        self.assertTrue(payload["sale408Resubmits"], payload)
        self.assertTrue(payload["transferServerErrorResubmits"], payload)



class PayloadsNodeTests(unittest.TestCase):
    def node(self):
        node = shutil.which("node") or shutil.which("node.exe")
        if not node:
            self.skipTest("node is unavailable")
        return node

    def import_payloads_script(self, manifest_path):
        source = (ROOT / "lib/payloads.js").read_text(encoding="utf-8")
        shim = "class SharedArray { constructor(_name, factory) { return factory(); } }"
        source = source.replace("import { SharedArray } from 'k6/data';", shim)
        module_uri = "data:text/javascript;base64," + base64.b64encode(source.encode()).decode("ascii")
        return f"""
import fs from 'node:fs';
globalThis.__ENV = {{SEED_MANIFEST_PATH: {json.dumps(str(manifest_path))}, SITE_NAME: 'bench-loadtest.localhost'}};
globalThis.open = (path) => fs.readFileSync(path, 'utf8');
const payloads = await import({json.dumps(module_uri)});
"""

    def write_manifest(self, root, payload):
        path = Path(root) / "seed_manifest.json"
        path.write_text(json.dumps(payload), encoding="utf-8")
        return path

    def object_manifest(self):
        warehouses = [
            {"name": "Dist Hub 1", "role": "distribution"},
            {"name": "Dist Hub 2", "role": "distribution"},
            {"name": "Shop 1", "role": "retail"},
            {"name": "Shop 2", "role": "retail"},
            {"name": "Shop 3", "role": "retail"},
            {"name": "Shop 4", "role": "retail"},
        ]
        items = [
            {"item_code": f"ITEM-{index:03d}", "item_name": f"June Item {index}", "barcode": f"890{index:07d}", "uom": "Nos", "rate": 10 + index}
            for index in range(1, 9)
        ]
        in_stock = {}
        for warehouse in warehouses:
            count = 8 if warehouse["role"] == "distribution" else 5
            in_stock[warehouse["name"]] = [
                {"item_code": item["item_code"], "qty": 500, "uom": "Nos"}
                for item in items[:count]
            ]
        return {
            "site_name": "bench-loadtest.localhost",
            "items": items,
            "warehouses": warehouses,
            "in_stock_items": in_stock,
            "price_lists": ["Standard Selling"],
            "customers": ["Walk-in Customer"],
            "uoms": ["Nos"],
            "company": "Khitmee",
        }

    def test_june_iteration_builders_accept_compact_manifest_context(self):
        node = self.node()
        with tempfile.TemporaryDirectory() as td:
            manifest = self.write_manifest(td, self.object_manifest())
            script = self.import_payloads_script(manifest) + r"""
const sustainedSale = payloads.buildKhitmeeSalePayload({warehouse: 'Shop 1', contention: false, lineCount: 3});
const burstTransfer = payloads.buildKhitmeeTransferPayload({sourceWarehouse: 'Dist Hub 1', contention: true, lineCount: 3, transferMode: 'direct'});
const browseItem = payloads.pickItem({contention: false});
const exactItem = payloads.pickItem({contention: true});
console.log(JSON.stringify({
  saleLines: sustainedSale.items,
  transferLines: burstTransfer.items,
  transferMode: burstTransfer.transfer_mode,
  browseTerm: payloads.searchTermForItem(browseItem, false),
  exactTerm: payloads.searchTermForItem(exactItem, true),
  itemObject: browseItem,
  contextItemsType: typeof payloads.manifestContext.items[0],
  warehouseCount: payloads.manifestContext.warehouses.length,
}));
"""
            result = subprocess.run([node, "--input-type=module", "-"], input=script, text=True, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        payload = json.loads(result.stdout)
        self.assertEqual(payload["contextItemsType"], "string")
        self.assertEqual(len(payload["saleLines"]), 3)
        self.assertEqual(len(payload["transferLines"]), 3)
        self.assertEqual(payload["transferMode"], "direct")
        self.assertTrue(all(line["item_code"].startswith("ITEM-") for line in payload["saleLines"]))
        self.assertTrue(all("rate" in line for line in payload["saleLines"]))
        self.assertTrue(all("rate" not in line for line in payload["transferLines"]))
        self.assertIsInstance(payload["itemObject"], dict)
        self.assertTrue(payload["itemObject"]["item_code"].startswith("ITEM-"))
        self.assertTrue(payload["browseTerm"])
        self.assertTrue(payload["exactTerm"])
        self.assertEqual(payload["warehouseCount"], 6)

    def test_array_only_manifest_initializes_after_default_warehouses(self):
        node = self.node()
        with tempfile.TemporaryDirectory() as td:
            manifest = self.write_manifest(td, ["ITEM-001", "ITEM-002"])
            script = self.import_payloads_script(manifest) + r"""
console.log(JSON.stringify({
  loaded: true,
  warehouses: payloads.manifestContext.warehouses.map((warehouse) => warehouse.name),
  compactItemCount: payloads.manifestContext.items.length,
}));
"""
            result = subprocess.run([node, "--input-type=module", "-"], input=script, text=True, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        payload = json.loads(result.stdout)
        self.assertTrue(payload["loaded"])
        self.assertEqual(payload["warehouses"][:2], ["Dist Hub 1", "Dist Hub 2"])
        self.assertIn("Shop 4", payload["warehouses"])
        self.assertEqual(payload["compactItemCount"], 2)


class SeasonalStaticContractTests(unittest.TestCase):
    def test_seasonal_duration_materialization_uses_trend_aggregations(self):
        scenario = (ROOT / "scenarios/seasonal.js").read_text(encoding="utf-8")
        self.assertIn("corePhase ? ['p(95)<=1500'] : ['max>=0']", scenario)
        self.assertIn("corePhase ? ['p(95)<=10000'] : ['max>=0']", scenario)
        self.assertRegex(scenario, r"settings\.adr0006LargeSaleAmendment\s*\? \['max>=0'\] : \['p\(95\)<1500'\]")
        self.assertIn("thresholds[`http_reqs{endpoint_class:${endpointClass}}`] = ['count>=0']", scenario)
        self.assertIn("'p(95)', 'count'", scenario)

    def test_detail_terminal_survives_a_failing_export_fallback(self):
        node = shutil.which("node") or shutil.which("node.exe")
        if not node:
            self.skipTest("node is unavailable")
        runtime = (ROOT / "lib/seasonal_runtime.js").read_text(encoding="utf-8")
        start = runtime.index("function enqueueExplicitExport")
        end = runtime.index("function extractExportLogName", start)
        script = runtime[start:end] + r"""
let trace;
let mode;
const execution = { scenario: { name: 'baseline-invoice-detail', iterationInTest: 2 } };
const errors = { add: () => trace.push('detail_error') };
const errorRate = { add: () => trace.push('detail_error_rate') };
const seasonalDetailFallbacks = { add: () => trace.push('fallback_count') };
const seasonalDetailFirstRowsDuration = { add: () => {} };
const reportFilters = () => ({});
const managerTags = () => ({});
const windowEventFields = () => ({});
const canonicalHash = () => 'combined';
const logSeasonalEvent = (event) => trace.push(event.event);
const executeReportCall = (_session, _report, filters) => ({ response: filters.invoice_page, durationMs: 120 });
const validReportRows = (page) => page === 2 && mode !== 'detail_success'
    ? { ok: false, rows: [], reason: 'second detail page failed' }
    : { ok: true, rows: [{ sales_invoice: String(page) }], digest: 'page-' + page };
const messageBody = (response) => response || {};
const responseOk = (response) => Boolean(response && response.status === 200);
function postMethod() {
    trace.push('fallback_request');
    if (mode === 'fallback_throw') throw new Error('fallback interrupted');
    return mode === 'fallback_denied' ? { status: 403 } : { status: 200, export_log_name: 'job' };
}
const cases = {};
for (mode of ['detail_success', 'fallback_success', 'fallback_denied', 'fallback_throw']) {
    trace = [];
    const result = performDetailReport({ user: 'reader' }, {
        settings: { detailReportName: 'profit', detailPageCount: 2, detailTimeoutSeconds: 30 },
    }, { phase: 'baseline', name: 'baseline' });
    cases[mode] = { result, trace };
}
console.log(JSON.stringify(cases));
"""
        outcome = subprocess.run([node, "--input-type=module", "-"], input=script, text=True, capture_output=True)
        self.assertEqual(outcome.returncode, 0, outcome.stderr)
        cases = json.loads(outcome.stdout)
        self.assertEqual(cases["detail_success"], {"result": True, "trace": ["manager_detail"]})
        failure_trace = ["detail_error", "detail_error_rate", "manager_detail_reject", "fallback_request"]
        self.assertEqual(cases["fallback_success"], {
            "result": False, "trace": [*failure_trace, "fallback_count", "detail_fallback_export"],
        })
        for mode in ("fallback_denied", "fallback_throw"):
            self.assertEqual(cases[mode], {
                "result": False, "trace": [*failure_trace, "detail_fallback_export_reject"],
            })

    def test_constant_arrival_scenarios_use_canonical_k6_option_casing(self):
        scenario_dir = ROOT / "scenarios"
        bad_key = re.compile(r"(?:^|[{\s])(preAllocatedVus|maxVus|timeunit|time_unit|gracefulstop|graceful_stop|starttime|start_time|maxduration|max_duration)\s*:")
        for path in scenario_dir.glob("*.js"):
            source = path.read_text(encoding="utf-8")
            self.assertIsNone(bad_key.search(source), f"mis-cased k6 option in {path.name}")
        seasonal = (scenario_dir / "seasonal.js").read_text(encoding="utf-8")
        constant_arrivals = seasonal.count("executor: 'constant-arrival-rate'")
        self.assertGreaterEqual(constant_arrivals, 4)
        self.assertEqual(constant_arrivals, len(re.findall(r"^\s+preAllocatedVUs(?:\s*:|,)", seasonal, re.MULTILINE)))
        self.assertEqual(constant_arrivals, len(re.findall(r"^\s+maxVUs(?:\s*:|,)", seasonal, re.MULTILINE)))
        self.assertNotIn("preAllocatedVus,", seasonal)
        for canonical in ("timeUnit", "startTime", "gracefulStop"):
            self.assertIn(canonical, seasonal)

    def test_detail_first_row_identity_uses_real_same_day_invoice_identifiers(self):
        runtime = (ROOT / "lib/seasonal_runtime.js").read_text(encoding="utf-8")
        start = runtime.index("function firstRowIdentity")
        end = runtime.index("export function performDetailReport", start)
        function_source = runtime[start:end]
        script = function_source + r"""
const displayed = {
  parent_invoice: '',
  indent: 0,
  posting_date: '2026-06-15',
  warehouse: 'Shop 1',
  item_code: 'ITEM-001',
  qty: 10,
};
const first = Object.assign({ sales_invoice: 'ACC-SINV-2026-0001' }, displayed);
const second = Object.assign({ sales_invoice: 'ACC-SINV-2026-0002' }, displayed);
const child = Object.assign({ sales_invoice: 'ITEM-001', parent_invoice: 'ACC-SINV-2026-0001', indent: 1 }, displayed);
console.log(JSON.stringify({
  sameDayInvoicesDiffer: firstRowIdentity(first) !== firstRowIdentity(second),
  childDiffersFromParent: firstRowIdentity(child) !== firstRowIdentity(first),
  firstIdentity: firstRowIdentity(first),
}));
"""
        node = shutil.which("node") or shutil.which("node.exe")
        if not node:
            self.skipTest("node is unavailable")
        result = subprocess.run([node, "--input-type=module", "-"], input=script, text=True, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        payload = json.loads(result.stdout)
        self.assertTrue(payload["sameDayInvoicesDiffer"])
        self.assertTrue(payload["childDiffersFromParent"])
        self.assertIn("ACC-SINV-2026-0001", payload["firstIdentity"])

    def test_ux_latency_includes_simulated_rtt_but_server_latency_excludes_it(self):
        runtime = (ROOT / "lib/seasonal_runtime.js").read_text(encoding="utf-8")
        report_start = runtime.index("function executeReportCall")
        report_end = runtime.index("function validReportRows", report_start)
        report_source = runtime[report_start:report_end]
        search_start = runtime.index("export function performSeasonalSearch")
        search_end = runtime.index("export function performCashierDiscovery", search_start)
        search_source = runtime[search_start:search_end].replace("export function performSeasonalSearch", "function performSeasonalSearch", 1)
        script = r"""
let now = 0;
Date.now = () => now;
function sleepForSimulatedRtt() { now += 50; }
function postMethod() { now += 275; return { status: 200 }; }
""" + report_source + search_source + r"""
const captured = { events: [] };
function choose(values) { return values[0]; }
const manifestContext = { defaultPriceList: 'Standard Selling' };
function deterministicLines() { return [{ item_code: 'ITEM-001' }]; }
function stableHash32() { return 0; }
function getMethod() { now += 275; return { status: 200, body: JSON.stringify({ message: { items: [{ item_code: 'ITEM-001' }] } }) }; }
function messageBody(response) { return JSON.parse(response.body).message; }
function responseOk() { return true; }
function managerTags(_phase, tags) { return tags || {}; }
const searchDuration = { add(ms) { captured.searchUxMs = ms; } };
const searchServerDuration = { add(ms) { captured.searchServerMs = ms; } };
const errors = { add() {} };
const errorRate = { add() {} };
function logSeasonalEvent(payload) { captured.events.push(payload); }
const reportMeasured = executeReportCall({}, 'Report', {}, '10s');
now = 0;
const plan = {
  warehouses: { all: ['Shop 1'], distribution: ['Shop 1'] },
  settings: { runId: 'run', seed: 'seed' },
};
performSeasonalSearch({ user: 'cashier' }, plan, { name: 'baseline', phase: 'baseline' }, 0);
console.log(JSON.stringify({
  reportUxMs: reportMeasured.durationMs,
  reportServerMs: reportMeasured.serverDurationMs,
  reportPasses300msUxGate: reportMeasured.durationMs < 300,
  searchUxMs: captured.searchUxMs,
  searchServerMs: captured.searchServerMs,
  searchPasses300msUxGate: captured.searchUxMs < 300,
  loggedSearchUxMs: captured.events[0].duration_ms,
}));
"""
        node = shutil.which("node") or shutil.which("node.exe")
        if not node:
            self.skipTest("node is unavailable")
        result = subprocess.run([node, "--input-type=module", "-"], input=script, text=True, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        payload = json.loads(result.stdout)
        self.assertEqual(payload["reportUxMs"], 325)
        self.assertEqual(payload["reportServerMs"], 275)
        self.assertFalse(payload["reportPasses300msUxGate"])
        self.assertEqual(payload["searchUxMs"], 325)
        self.assertEqual(payload["searchServerMs"], 275)
        self.assertFalse(payload["searchPasses300msUxGate"])
        self.assertEqual(payload["loggedSearchUxMs"], 325)
        self.assertIn("const uxStart = Date.now();\n  sleepForSimulatedRtt(1);\n  const serverStart = Date.now();", report_source)
        self.assertIn("const uxStart = Date.now();\n  sleepForSimulatedRtt(1);\n  const serverStart = Date.now();", search_source)

    def test_background_sale_contract_is_wired_in_runtime_and_scenario(self):
        runtime = (ROOT / "lib/seasonal_runtime.js").read_text(encoding="utf-8")
        scenario = (ROOT / "scenarios/seasonal.js").read_text(encoding="utf-8")
        self.assertIn("built.payload.displayed_terms = displayedTerms(lines)", runtime)
        self.assertIn("sleep(retryAfterSeconds(lastResponse));", runtime)
        self.assertIn("endpointClass: 'cashier_status'", runtime)
        self.assertIn("event: 'sale_accepted'", runtime)
        self.assertIn("event: 'sale_terminal'", runtime)
        self.assertIn("acceptanceLatency.add", runtime)
        self.assertIn("confirmationLatency.add", runtime)
        self.assertNotIn("Number(acceptanceMessage.pending_age_seconds || 0)", runtime)
        self.assertIn("let lastPendingAge = finiteNumberOrNull(acceptanceMessage.pending_age_seconds);", runtime)
        self.assertIn("let lastPendingAgeObserved = lastPendingAge !== null;", runtime)
        self.assertIn("pending_age_observed", runtime)
        self.assertIn("segment:${segment.name}", scenario)
        self.assertIn("basket_class:large", scenario)
        self.assertIn("sale_status_polls{${largeSaleTags}}", scenario)
        self.assertIn("sale_status_unresolved{${largeSaleTags}}", scenario)
        self.assertIn("sale_terminal_failure{${largeSaleTags},terminal_status:failed,error_code:${code}}", scenario)
        self.assertIn("acceptance_latency{${largeSaleTags}}", scenario)
        self.assertIn("confirmation_latency{${largeSaleTags}}", scenario)
        self.assertIn("plan.segments.forEach((segment)", scenario)

        start = runtime.index("function moneyText")
        end = runtime.index("function responseHeader", start)
        function_source = runtime[start:end]
        script = function_source + r"""
const lines = [
  { item_code: 'A', qty: 2, rate: 12.5, uom: 'Nos' },
  { item_code: 'B', qty: 1.5, rate: 3, uom: 'Nos' },
];
console.log(JSON.stringify(displayedTerms(lines)));
"""
        node = shutil.which("node") or shutil.which("node.exe")
        if not node:
            self.skipTest("node is unavailable")
        result = subprocess.run([node, "--input-type=module", "-"], input=script, text=True, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout), {"rates": ["12.50", "3.00"], "amounts": ["25.00", "4.50"], "total": "29.50"})

    def test_exact_open_arrival_schedule_uses_iteration_in_test(self):
        source = (ROOT / "scenarios/seasonal.js").read_text(encoding="utf-8")
        self.assertIn("iterationInTest", source)
        self.assertNotIn("scenario.progress", source)

    def test_purchase_timeout_recovery_is_read_only_and_never_posts_again(self):
        runtime = (ROOT / "lib/seasonal_runtime.js").read_text(encoding="utf-8")
        self.assertIn("recoverPurchaseDocument(session, settings, built, firstRecoveryListResponse)", runtime)
        self.assertIn("voucher_unknown", runtime)
        self.assertIn("resubmitted", runtime)
        self.assertIn("mayResubmitAfterSubmitResponse", runtime)
        recovery_start = runtime.index("function recoverPurchaseDocument")
        recovery_end = runtime.index("function resolvePurchaseVoucher", recovery_start)
        recovery_source = runtime[recovery_start:recovery_end]
        self.assertIn("getResource", recovery_source)
        self.assertNotIn("postMethod", recovery_source)
        self.assertNotIn("sendVoucherAttempt", recovery_source)
        self.assertNotIn("firstCommittedVoucher", recovery_source)
        purchase_start = runtime.index("function resolvePurchaseVoucher(session")
        purchase_end = runtime.index("function resolvePurchaseVoucherInFlight", purchase_start)
        purchase_source = runtime[purchase_start:purchase_end]
        self.assertEqual(purchase_source.count("sendVoucherAttempt"), 1)
        self.assertNotIn("while (", purchase_source)

    def test_retry_witnesses_are_started_while_first_request_is_in_flight(self):
        runtime = (ROOT / "lib/seasonal_runtime.js").read_text(encoding="utf-8")
        self.assertIn("function resolveDirectVoucherInFlight", runtime)
        self.assertIn("function resolvePurchaseVoucherInFlight", runtime)
        self.assertIn("duplicate_idempotent_submit_batch", runtime)
        self.assertIn("submit_plus_readonly_recovery_batch", runtime)
        self.assertIn("http.batch([batchEntry(firstRequest), batchEntry(retryRequest)])", runtime)
        self.assertIn("http.batch([batchEntry(submitRequest), batchEntry(listRequest)])", runtime)
        self.assertIn("event: 'voucher_retry_overlap'", runtime)
        self.assertIn("first_inflight: true", runtime)

    def test_no_invented_capabilities_or_server_reconciliation_contract(self):
        combined = "\n".join(
            (ROOT / path).read_text(encoding="utf-8")
            for path in ("scenarios/seasonal.js", "lib/seasonal_runtime.js", "lib/seasonal_plan.js", "lib/purchase_recovery.js")
        )
        for forbidden in (
            "seasonal.capabilities",
            "seasonal.reconcile_run",
            "submit_purchase_receipt",
            "submit_linked_purchase_invoice",
            "get_export_status",
            "runSeasonalReconciliation",
        ):
            self.assertNotIn(forbidden, combined)
        self.assertIn("frappe.desk.form.save.savedocs", combined)
        self.assertIn("actor_user", combined)
        self.assertIn("window_scope", combined)
        self.assertIn("first_page_sha256", combined)
        self.assertIn("hash_canonicalization", combined)
        self.assertIn("khitmee_ops.profit_summary.export_service.enqueue_profit_csv_export", combined)
        self.assertIn("khitmee_ops.profit_summary.export_service.download_profit_csv_export", combined)

    def test_contention_transfer_preserves_burst_sequence_in_runtime(self):
        runtime = (ROOT / "lib/seasonal_runtime.js").read_text(encoding="utf-8")
        self.assertIn("sequence: contentionTransferSequence(work.sequence)", runtime)
        self.assertNotIn("sequence: 0,\n    contention: true,\n  });\n  const builtTransfer", runtime)

    def test_detail_pagination_uses_candidate_invoice_page_filter(self):
        runtime = (ROOT / "lib/seasonal_runtime.js").read_text(encoding="utf-8")
        start = runtime.index("export function performDetailReport")
        end = runtime.index("function extractExportLogName", start)
        detail = runtime[start:end]
        self.assertIn("invoice_page: page + 1", detail)
        self.assertNotIn("start: page * 50", detail)
        self.assertNotIn("page_length: 50", detail)

    def test_desk_bootstrap_uses_authenticated_sid_regresses_real_csrf_misses(self):
        real_fixture = (ROOT.parent / "seasonal" / "fixtures" / "real" / "k6-csrf-bootstrap-missing.log").read_text(encoding="utf-8")
        self.assertIn("detail-reader@seasonal.invalid", real_fixture)
        self.assertIn("no CSRF token could be read", real_fixture)
        auth = (ROOT / "lib/auth.js").read_text(encoding="utf-8")
        self.assertIn("function fetchCsrfToken(baseUrl, timeout, sid)", auth)
        self.assertIn("bootstrapHeaders.Cookie = `sid=${sid}`;", auth)
        self.assertIn("fetchCsrfToken(normalized, options.timeout, sid)", auth)
        self.assertIn("cookieValue(response, 'csrf_token') || extractCsrfToken(response.body)", auth)

    def test_request_observability_headers_and_endpoint_classes_are_emitted(self):
        auth = (ROOT / "lib/auth.js").read_text(encoding="utf-8")
        runtime = (ROOT / "lib/seasonal_runtime.js").read_text(encoding="utf-8")
        self.assertIn("X-K6-Request-Id", auth)
        self.assertIn("X-K6-Endpoint-Class", auth)
        self.assertIn("observabilityHeaders(options)", auth)
        self.assertIn("endpointClass: 'manager_detail'", runtime)
        self.assertIn("endpointClass = 'manager_summary'", runtime)
        self.assertIn("verifyUnauthorizedDetailDenied", runtime)

    def test_preflight_covers_every_idle_request_type_and_negative_authorization(self):
        source = (ROOT / "scenarios/seasonal_preflight.js").read_text(encoding="utf-8")
        for token in (
            "sale", "transfer", "purchase_receipt", "purchase_invoice", "search",
            "warm_summary_warehouse", "warm_summary_monthly", "detail_page_1_and_deep_page",
            "export_enqueue_status_download", "unauthorized_detail_denied",
        ):
            self.assertIn(token, source)
        self.assertIn("detailPageCount: Math.max(10", source)
        self.assertIn("errors: ['count==0']", source)
        self.assertIn("preflight_result", source)

    def test_remote_docker_runner_copies_inputs_and_fails_closed_on_copyback(self):
        source = (ROOT / "run_k6.sh").read_text(encoding="utf-8")
        remote_start = source.index('if [[ "$K6_REMOTE_GENERATOR" == "1" ]]; then', source.index('PASSTHROUGH_VARS'))
        remote_end = source.index('  else' + chr(10) + '    DOCKER_CMD=(', remote_start)
        remote = source[remote_start:remote_end]
        local = source[remote_end:source.index('else' + chr(10) + '  echo "Running k6 scenario', remote_end)]
        self.assertIn("create", remote)
        self.assertIn('k6_docker cp "$REMOTE_STAGE/perf-suite/." "$CONTAINER_ID:/perf-suite"', remote)
        self.assertIn('k6_docker start -a "$CONTAINER_ID"', remote)
        self.assertIn('k6_docker cp "$CONTAINER_ID:$CONTAINER_SUMMARY" "$K6_SUMMARY"', remote)
        self.assertIn("COPY_BACK_STATUS", remote)
        self.assertIn("K6_STATUS=7", remote)
        self.assertNotIn('-v "$PERF_ROOT:/perf-suite"', remote)
        # The old one-shot run path remains only for the daemon-local branch,
        # where bind mounts resolve on the same machine that hosts this checkout.
        self.assertIn('-v "$PERF_ROOT:/perf-suite"', local)
        self.assertIn("run --rm", local)
        self.assertIn('NETWORK="${K6_NETWORK:-bridge}"', source)

    def test_remote_docker_runner_requires_explicit_guest_reachable_target(self):
        source = (ROOT / "run_k6.sh").read_text(encoding="utf-8")
        self.assertIn("TARGET_URL_EXPLICIT=0", source)
        remote_start = source.index('if [[ "$K6_REMOTE_GENERATOR" == "1" ]]; then', source.index('DOCKER_TARGET_URL="$TARGET_URL"'))
        remote_end = source.index('  elif [[ "$TARGET_HOST"', remote_start)
        remote = source[remote_start:remote_end]
        self.assertIn('"$TARGET_URL_EXPLICIT" != "1"', remote)
        self.assertIn("set TARGET_URL explicitly", remote)
        self.assertIn('"$TARGET_HOST" == "frontend"', remote)
        self.assertIn("resolves on the remote generator", remote)
        rewrite = source[remote_end:source.index('EFFECTIVE_HOST_HEADER', remote_end)]
        self.assertIn('DOCKER_TARGET_URL="http://frontend:8080"', rewrite)
        # Red/green: the old remote path reused the local loopback-to-frontend
        # rewrite. In the fixed ordering that rewrite is unreachable for a
        # validated remote generator because frontend/loopback are rejected first.
        self.assertNotIn('DOCKER_TARGET_URL="http://frontend:8080"', remote)

    def test_endpoint_class_tags_and_measured_window_events_are_emitted(self):
        auth = (ROOT / "lib/auth.js").read_text(encoding="utf-8")
        scenario = (ROOT / "scenarios/seasonal.js").read_text(encoding="utf-8")
        runner = (ROOT / "run_k6.sh").read_text(encoding="utf-8")
        self.assertIn("function tagsWithEndpointClass", auth)
        self.assertIn("endpoint_class: observabilityEndpointClass(options)", auth)
        self.assertGreaterEqual(auth.count("tagsWithEndpointClass"), 5)
        self.assertIn("event: 'measured_window_start'", scenario)
        self.assertIn("event: 'measured_window_end'", scenario)
        self.assertIn("http_reqs{endpoint_class:${endpointClass}}", scenario)
        self.assertIn("'search'", scenario)
        self.assertIn("count>=0", scenario)
        self.assertIn("Object.assign(endpointAttributionThresholds(), phaseThresholds())", scenario)
        self.assertIn('--k6-summary "$K6_SUMMARY"', runner)
        self.assertIn('--k6-log "$K6_LOG"', runner)

    def test_runner_wires_independent_verifier_and_feature_scorecard(self):
        source = (ROOT / "run_k6.sh").read_text(encoding="utf-8")
        self.assertIn("perf_root/seasonal/verify_run.py".replace("perf_root", "$PERF_ROOT"), source)
        self.assertIn("evaluate_seasonal.py", source)
        self.assertIn("evaluate_preflight.py", source)
        self.assertIn("attribution.py", source)
        self.assertIn("--attribution", source)
        self.assertIn("--k6-log \"$K6_LOG\"", source)
        self.assertIn("SEASONAL_ENABLE_MANAGERS", source)
        verifier_start = source.index('"$PYTHON_BIN" "$PERF_ROOT/seasonal/verify_run.py"')
        verifier_end = source.index('VERIFY_STATUS=$?', verifier_start)
        invocation_lines = [line.rstrip() for line in source[verifier_start:verifier_end].splitlines() if line.strip()]
        for line in invocation_lines[:-1]:
            self.assertTrue(line.endswith(chr(92)), f'missing shell line continuation: {line}')


if __name__ == "__main__":
    unittest.main()
