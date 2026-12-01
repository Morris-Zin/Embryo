from __future__ import annotations

import json
import tempfile
import unittest
from pathlib import Path

from autoloop.profile.model import ScanResult, ToolActivity, UsageRecord
from autoloop.profile.provider_logs import read_t3_provider_logs
from autoloop.profile.reconcile import filter_project, reconcile_scan


class ReconcileTest(unittest.TestCase):
    def test_detailed_usage_wins_and_incremental_cost_survives_once(self) -> None:
        detailed = UsageRecord(
            provider="claude",
            source="claude_transcript",
            record_id="claude-request:req-1",
            granularity="request",
            native_session_id="session-1",
            uncached_input=10,
            cached_input=20,
            cache_write=5,
            output=8,
            reasoning=3,
            inclusion={"reasoning_in_output": True},
            native_request_id="msg-1",
            native_turn_id="turn-1",
        )
        turn = UsageRecord(
            provider="claude",
            source="t3_provider_log",
            record_id="t3-claude-result:result-1:model",
            granularity="turn",
            native_session_id="session-1",
            uncached_input=100,
            cached_input=200,
            cache_write=50,
            output=80,
            reasoning=30,
            cost=0.5,
            currency="USD",
            covered_request_ids=("msg-1",),
        )
        snapshot = UsageRecord(
            provider="claude",
            source="t3_state",
            record_id="t3-state:turn-1",
            granularity="turn_snapshot",
            native_session_id="session-1",
            native_turn_id="turn-1",
            uncached_input=10,
            cached_input=20,
            cache_write=5,
            output=8,
            reasoning=3,
        )
        scan = ScanResult(records=[detailed, turn, snapshot])
        reconcile_scan(scan)

        self.assertEqual(len(scan.records), 2)
        by_source = {record.source: record for record in scan.records}
        self.assertEqual(by_source["claude_transcript"].measured_tokens(), 43)
        self.assertIsNone(by_source["t3_provider_log"].measured_tokens())
        self.assertEqual(by_source["t3_provider_log"].cost, 0.5)
        self.assertEqual(by_source["t3_provider_log"].coverage, "cost_only")
        self.assertNotIn("t3_state", by_source)
        total = sum(record.measured_tokens() or 0 for record in scan.records)
        self.assertEqual(total, 43)

    def test_provider_log_second_request_survives_partial_detailed_coverage(self) -> None:
        detailed = UsageRecord(
            provider="codex",
            source="codex_rollout",
            record_id="codex-response:resp-1",
            granularity="request",
            observed_at="2026-11-28T01:00:00Z",
            native_session_id="session-1",
            native_request_id="resp-1",
            native_turn_id="turn-1",
            uncached_input=0,
            cached_input=0,
            cache_write=0,
            output=12,
            reasoning=0,
        )
        overlapping = UsageRecord(
            provider="codex",
            source="t3_provider_log",
            record_id="provider-1",
            granularity="request",
            observed_at="2026-11-28T01:00:01Z",
            native_session_id="session-1",
            native_turn_id="turn-1",
            uncached_input=0,
            cached_input=0,
            cache_write=0,
            output=12,
            reasoning=0,
        )
        unmatched = UsageRecord(
            provider="codex",
            source="t3_provider_log",
            record_id="provider-2",
            granularity="request",
            observed_at="2026-11-28T01:02:00Z",
            native_session_id="session-1",
            native_turn_id="turn-2",
            uncached_input=0,
            cached_input=0,
            cache_write=0,
            output=23,
            reasoning=0,
        )
        scan = ScanResult(records=[detailed, overlapping, unmatched])
        reconcile_scan(scan)

        total = sum(record.measured_tokens() or 0 for record in scan.records)
        self.assertEqual(total, 35)
        self.assertEqual({record.record_id for record in scan.records}, {"codex-response:resp-1", "provider-2"})

    def test_ambiguous_overlap_is_unresolved_and_not_measured(self) -> None:
        detailed = UsageRecord(
            provider="codex",
            source="codex_rollout",
            record_id="codex-response:resp-1",
            granularity="request",
            native_session_id="session-1",
            native_turn_id="turn-1",
            output=12,
        )
        ambiguous = UsageRecord(
            provider="codex",
            source="t3_provider_log",
            record_id="provider-ambiguous",
            granularity="request",
            native_session_id="session-1",
            native_turn_id="turn-1",
            output=23,
        )
        scan = ScanResult(records=[detailed, ambiguous])
        reconcile_scan(scan)

        self.assertEqual(len(scan.records), 2)
        self.assertEqual(ambiguous.coverage, "unresolved_overlap")
        self.assertIsNone(ambiguous.measured_tokens())
        self.assertEqual(sum(record.measured_tokens() or 0 for record in scan.records), 12)
        self.assertTrue(any("unresolved coverage" in notice.message for notice in scan.notices))

    def test_exact_timestamp_and_token_shape_is_demonstrable_overlap(self) -> None:
        detailed = UsageRecord(
            provider="codex",
            source="codex_rollout",
            record_id="codex-response:resp-1",
            granularity="request",
            observed_at="2026-11-28T01:00:00Z",
            native_session_id="session-1",
            cached_input=7,
            output=12,
        )
        duplicate = UsageRecord(
            provider="codex",
            source="t3_provider_log",
            record_id="provider-duplicate",
            granularity="request",
            observed_at="2026-11-28T01:00:00Z",
            native_session_id="session-1",
            cached_input=7,
            output=12,
        )
        scan = ScanResult(records=[detailed, duplicate])
        reconcile_scan(scan)

        self.assertEqual([record.record_id for record in scan.records], ["codex-response:resp-1"])
        self.assertEqual(sum(record.measured_tokens() or 0 for record in scan.records), 19)

    def test_identical_codex_provider_updates_assign_one_to_one(self) -> None:
        detailed = UsageRecord(
            provider="codex",
            source="codex_rollout",
            record_id="codex-response:resp-1",
            granularity="request",
            observed_at="2026-11-28T01:00:00Z",
            native_session_id="session-1",
            native_turn_id="turn-1",
            output=12,
        )
        providers = [
            UsageRecord(
                provider="codex",
                source="t3_provider_log",
                record_id=f"provider-{index}",
                granularity="request",
                observed_at=f"2026-11-28T01:00:0{index}Z",
                native_session_id="session-1",
                native_turn_id="turn-1",
                output=12,
            )
            for index in (1, 2)
        ]
        scan = ScanResult(records=[detailed, *providers])
        reconcile_scan(scan)

        self.assertEqual(len(scan.records), 2)
        self.assertEqual(sum(record.measured_tokens() or 0 for record in scan.records), 24)
        self.assertEqual(sum(1 for record in scan.records if record.source == "t3_provider_log"), 1)

    def test_project_membership_from_rollout_survives_project_filter_without_t3_state(self) -> None:
        # No T3 database row for the session: only the rollout knows the project.
        rollout = UsageRecord(
            provider="codex",
            source="codex_rollout",
            record_id="codex-response:resp-1",
            granularity="request",
            observed_at="2026-11-28T01:00:00Z",
            native_session_id="session-1",
            native_turn_id="turn-1",
            output=12,
            project_hit=True,
        )
        unmatched_provider = UsageRecord(
            provider="codex",
            source="t3_provider_log",
            record_id="provider-2",
            granularity="request",
            observed_at="2026-11-28T01:02:00Z",
            native_session_id="session-1",
            native_turn_id="turn-2",
            output=23,
        )
        other_session = UsageRecord(
            provider="codex",
            source="t3_provider_log",
            record_id="provider-other",
            granularity="request",
            observed_at="2026-11-28T01:03:00Z",
            native_session_id="session-2",
            native_turn_id="turn-9",
            output=40,
        )
        scan = ScanResult(records=[rollout, unmatched_provider, other_session])
        filter_project(reconcile_scan(scan), "Khitmee-ERPNext")

        self.assertEqual({record.record_id for record in scan.records}, {"codex-response:resp-1", "provider-2"})
        self.assertEqual(sum(record.measured_tokens() or 0 for record in scan.records), 35)

    def test_duplicate_detailed_rows_do_not_consume_extra_overlap_matches(self) -> None:
        # Two copies of one 12-token detailed request, plus provider-log records for that
        # request and for a separate 12-token request in the same turn: 24 tokens, not 12.
        detailed_copies = [
            UsageRecord(
                provider="codex",
                source="codex_rollout",
                record_id="codex-response:resp-1",
                granularity="request",
                observed_at="2026-11-28T01:00:00Z",
                native_session_id="session-1",
                native_turn_id="turn-1",
                output=12,
            )
            for _copy in range(2)
        ]
        providers = [
            UsageRecord(
                provider="codex",
                source="t3_provider_log",
                record_id=f"provider-{index}",
                granularity="request",
                observed_at=f"2026-11-28T01:00:0{index}Z",
                native_session_id="session-1",
                native_turn_id="turn-1",
                output=12,
            )
            for index in (1, 2)
        ]
        scan = ScanResult(records=[*detailed_copies, *providers])
        reconcile_scan(scan)

        self.assertEqual(sum(record.measured_tokens() or 0 for record in scan.records), 24)
        self.assertEqual(sum(1 for record in scan.records if record.source == "codex_rollout"), 1)
        self.assertEqual(sum(1 for record in scan.records if record.source == "t3_provider_log"), 1)
        self.assertTrue(any("duplicate_record_id" in notice.message for notice in scan.notices))

    def test_two_detailed_records_can_suppress_two_provider_updates(self) -> None:
        detailed = [
            UsageRecord(
                provider="codex",
                source="codex_rollout",
                record_id=f"codex-response:resp-{index}",
                granularity="request",
                observed_at=f"2026-11-28T01:00:0{index}Z",
                native_session_id="session-1",
                native_turn_id="turn-1",
                output=12,
            )
            for index in (1, 2)
        ]
        providers = [
            UsageRecord(
                provider="codex",
                source="t3_provider_log",
                record_id=f"provider-{index}",
                granularity="request",
                observed_at=f"2026-11-28T01:01:0{index}Z",
                native_session_id="session-1",
                native_turn_id="turn-1",
                output=12,
            )
            for index in (1, 2)
        ]
        scan = ScanResult(records=[*detailed, *providers])
        reconcile_scan(scan)

        self.assertEqual(len(scan.records), 2)
        self.assertEqual({record.source for record in scan.records}, {"codex_rollout"})
        self.assertEqual(sum(record.measured_tokens() or 0 for record in scan.records), 24)

    def test_t3_tool_activity_second_call_survives_partial_detailed_coverage(self) -> None:
        detailed = ToolActivity(
            provider="codex",
            source="codex_rollout",
            activity_id="detailed-1",
            observed_at="2026-11-28T01:00:00Z",
            native_session_id="session-1",
            tool_name="exec",
            input_bytes=5,
            output_bytes=10,
        )
        overlapping = ToolActivity(
            provider="codex",
            source="t3_state",
            activity_id="t3-1",
            observed_at="2026-11-28T01:00:00Z",
            native_session_id="session-1",
            tool_name="command_execution",
            input_bytes=5,
            output_bytes=10,
        )
        unmatched = ToolActivity(
            provider="codex",
            source="t3_state",
            activity_id="t3-2",
            observed_at="2026-11-28T01:02:00Z",
            native_session_id="session-1",
            tool_name="command_execution",
            input_bytes=6,
            output_bytes=23,
        )
        scan = ScanResult(activities=[detailed, overlapping, unmatched])
        reconcile_scan(scan)

        self.assertEqual(len(scan.activities), 2)
        self.assertEqual(sum(activity.output_bytes or 0 for activity in scan.activities), 33)
        self.assertEqual({activity.activity_id for activity in scan.activities}, {"detailed-1", "t3-2"})

    def test_t3_tool_activity_one_to_one_and_unknown_time_unresolved(self) -> None:
        detailed = ToolActivity(
            provider="codex",
            source="codex_rollout",
            activity_id="detailed-1",
            observed_at="2026-11-28T01:00:00Z",
            native_session_id="session-1",
            tool_name="exec",
            input_bytes=5,
            output_bytes=10,
        )
        duplicates = [
            ToolActivity(
                provider="codex",
                source="t3_state",
                activity_id=f"t3-{index}",
                observed_at=f"2026-11-28T01:00:0{index}Z",
                native_session_id="session-1",
                tool_name="command_execution",
                input_bytes=5,
                output_bytes=10,
            )
            for index in (1, 2)
        ]
        scan = ScanResult(activities=[detailed, *duplicates])
        reconcile_scan(scan)
        self.assertEqual(len(scan.activities), 2)
        self.assertEqual(sum(activity.output_bytes or 0 for activity in scan.activities), 20)

        timeless_detailed = ToolActivity(
            provider="codex", source="codex_rollout", activity_id="detailed-timeless", native_session_id="session-2", input_bytes=5, output_bytes=10
        )
        timeless_t3 = ToolActivity(
            provider="codex", source="t3_state", activity_id="t3-timeless", native_session_id="session-2", input_bytes=5, output_bytes=10
        )
        ambiguous = ScanResult(activities=[timeless_detailed, timeless_t3])
        reconcile_scan(ambiguous)
        self.assertEqual(timeless_t3.coverage, "unresolved_overlap")
        self.assertTrue(any("unresolved coverage" in notice.message for notice in ambiguous.notices))

    def test_t3_snapshot_second_turn_survives_partial_detailed_coverage(self) -> None:
        detailed = UsageRecord(
            provider="codex",
            source="codex_rollout",
            record_id="detailed-12",
            granularity="request",
            native_session_id="session-1",
            native_turn_id="turn-1",
            output=12,
        )
        overlapping = UsageRecord(
            provider="codex",
            source="t3_state",
            record_id="t3-turn-1",
            granularity="turn_snapshot",
            native_session_id="session-1",
            native_turn_id="turn-1",
            output=12,
        )
        unmatched = UsageRecord(
            provider="codex",
            source="t3_state",
            record_id="t3-turn-2",
            granularity="turn_snapshot",
            native_session_id="session-1",
            native_turn_id="turn-2",
            output=23,
        )
        scan = ScanResult(records=[detailed, overlapping, unmatched])
        reconcile_scan(scan)

        self.assertEqual({record.record_id for record in scan.records}, {"detailed-12", "t3-turn-2"})
        self.assertEqual(sum(record.measured_tokens() or 0 for record in scan.records), 35)

    def test_t3_snapshot_one_to_one_and_ambiguous_same_turn(self) -> None:
        detailed = UsageRecord(
            provider="codex",
            source="codex_rollout",
            record_id="detailed-12",
            granularity="request",
            native_session_id="session-1",
            native_turn_id="turn-1",
            output=12,
        )
        duplicates = [
            UsageRecord(
                provider="codex",
                source="t3_state",
                record_id=f"t3-duplicate-{index}",
                granularity="turn_snapshot",
                native_session_id="session-1",
                native_turn_id="turn-1",
                output=12,
            )
            for index in (1, 2)
        ]
        scan = ScanResult(records=[detailed, *duplicates])
        reconcile_scan(scan)
        self.assertEqual(len(scan.records), 2)
        self.assertEqual(sum(record.measured_tokens() or 0 for record in scan.records), 24)

        ambiguous_detail = UsageRecord(
            provider="codex", source="codex_rollout", record_id="detailed-amb", granularity="request", native_session_id="session-2", native_turn_id="turn-1", output=12
        )
        ambiguous_t3 = UsageRecord(
            provider="codex", source="t3_state", record_id="t3-amb", granularity="turn_snapshot", native_session_id="session-2", native_turn_id="turn-1", output=23
        )
        ambiguous = ScanResult(records=[ambiguous_detail, ambiguous_t3])
        reconcile_scan(ambiguous)
        self.assertEqual(ambiguous_t3.coverage, "unresolved_overlap")
        self.assertIsNone(ambiguous_t3.measured_tokens())
        self.assertTrue(any("unresolved coverage" in notice.message for notice in ambiguous.notices))

    def test_close_timestamp_distinct_read_paths_and_sizes_remain_measured(self) -> None:
        detailed = ToolActivity(
            provider="codex",
            source="codex_rollout",
            activity_id="detailed-file-a",
            observed_at="2026-11-28T01:00:00.000Z",
            native_session_id="session-1",
            tool_name="exec",
            output_bytes=10,
            read_path_hashes=("hash-file-a",),
        )
        distinct = ToolActivity(
            provider="codex",
            source="t3_state",
            activity_id="t3-file-b",
            observed_at="2026-11-28T01:00:00.005Z",
            native_session_id="session-1",
            tool_name="command_execution",
            output_bytes=23,
            read_path_hashes=("hash-file-b",),
        )
        scan = ScanResult(activities=[detailed, distinct])
        reconcile_scan(scan)

        self.assertEqual(len(scan.activities), 2)
        self.assertEqual(sum(activity.output_bytes or 0 for activity in scan.activities), 33)
        self.assertNotEqual(distinct.coverage, "unresolved_overlap")

    def test_activity_duplicate_requires_identity_or_corroborating_content(self) -> None:
        detailed = ToolActivity(
            provider="codex",
            source="codex_rollout",
            activity_id="detailed-call",
            observed_at="2026-11-28T01:00:00Z",
            native_session_id="session-1",
            tool_name="exec",
            output_bytes=10,
            read_path_hashes=("hash-file-a",),
        )
        by_content = ToolActivity(
            provider="codex",
            source="t3_state",
            activity_id="t3-content-duplicate",
            observed_at="2026-11-28T01:00:02Z",
            native_session_id="session-1",
            tool_name="command_execution",
            output_bytes=10,
            read_path_hashes=("hash-file-a",),
        )
        scan = ScanResult(activities=[detailed, by_content])
        reconcile_scan(scan)
        self.assertEqual([activity.activity_id for activity in scan.activities], ["detailed-call"])

        detailed_by_id = ToolActivity(
            provider="codex", source="codex_rollout", activity_id="detailed-id", native_call_id="call-1", native_session_id="session-2", tool_name="exec", output_bytes=10
        )
        t3_by_id = ToolActivity(
            provider="codex", source="t3_state", activity_id="t3-id", native_call_id="call-1", native_session_id="session-2", tool_name="command_execution", output_bytes=23
        )
        by_identity = ScanResult(activities=[detailed_by_id, t3_by_id])
        reconcile_scan(by_identity)
        self.assertEqual([activity.activity_id for activity in by_identity.activities], ["detailed-id"])

        detailed_input_only = ToolActivity(
            provider="codex", source="codex_rollout", activity_id="detailed-input", observed_at="2026-11-28T01:00:00Z", native_session_id="session-3", tool_name="exec", input_bytes=10
        )
        t3_input_only = ToolActivity(
            provider="codex", source="t3_state", activity_id="t3-input", observed_at="2026-11-28T01:00:01Z", native_session_id="session-3", tool_name="command_execution", input_bytes=10
        )
        input_only = ScanResult(activities=[detailed_input_only, t3_input_only])
        reconcile_scan(input_only)
        self.assertEqual([activity.activity_id for activity in input_only.activities], ["detailed-input"])

    def test_duplicate_activity_observations_count_once(self) -> None:
        # One rollout scanned from two files: two copies of one 10-byte tool result.
        copies = [
            ToolActivity(
                provider="codex",
                source="codex_rollout",
                activity_id="rollout-call-1",
                native_call_id="call-1",
                observed_at="2026-11-28T01:00:00Z",
                native_session_id="session-1",
                tool_name="exec",
                output_bytes=10,
                read_path_hashes=("hash-file-a",),
            )
            for _copy in range(2)
        ]
        t3_same_call = ToolActivity(
            provider="codex",
            source="t3_state",
            activity_id="t3-call-1",
            native_call_id="call-1",
            observed_at="2026-11-28T01:00:00Z",
            native_session_id="session-1",
            tool_name="command_execution",
            output_bytes=10,
            read_path_hashes=("hash-file-a",),
        )
        t3_other_call = ToolActivity(
            provider="codex",
            source="t3_state",
            activity_id="t3-call-2",
            observed_at="2026-11-28T01:00:01Z",
            native_session_id="session-1",
            tool_name="command_execution",
            output_bytes=10,
            read_path_hashes=("hash-file-a",),
        )
        scan = ScanResult(activities=[*copies, t3_same_call, t3_other_call])
        reconcile_scan(scan)

        rollout_kept = [activity for activity in scan.activities if activity.source == "codex_rollout"]
        self.assertEqual(len(rollout_kept), 1)
        self.assertNotIn("t3-call-1", {activity.activity_id for activity in scan.activities})
        # The duplicate copy must not absorb the second T3 call as a content overlap.
        self.assertIn("t3-call-2", {activity.activity_id for activity in scan.activities})
        self.assertTrue(any("duplicate_activity_id" in notice.message for notice in scan.notices))

    def test_conflicting_native_call_ids_are_never_merged_by_content(self) -> None:
        # Same session, same file, same size, 1 s apart, but distinct known call IDs.
        detailed = ToolActivity(
            provider="codex",
            source="codex_rollout",
            activity_id="detailed-call-1",
            native_call_id="call-1",
            observed_at="2026-11-28T01:00:00Z",
            native_session_id="session-1",
            tool_name="exec",
            output_bytes=10,
            read_path_hashes=("hash-file-a",),
        )
        t3_other_call = ToolActivity(
            provider="codex",
            source="t3_state",
            activity_id="t3-call-2",
            native_call_id="call-2",
            observed_at="2026-11-28T01:00:01Z",
            native_session_id="session-1",
            tool_name="command_execution",
            output_bytes=10,
            read_path_hashes=("hash-file-a",),
        )
        scan = ScanResult(activities=[detailed, t3_other_call])
        reconcile_scan(scan)

        self.assertEqual({activity.activity_id for activity in scan.activities}, {"detailed-call-1", "t3-call-2"})
        self.assertEqual(sum(activity.output_bytes or 0 for activity in scan.activities), 20)
        self.assertNotEqual(t3_other_call.coverage, "unresolved_overlap")

    def test_uncorroborated_indistinguishable_activity_is_unresolved(self) -> None:
        detailed = ToolActivity(
            provider="codex",
            source="codex_rollout",
            activity_id="detailed-uncorroborated",
            native_session_id="session-1",
            tool_name="exec",
            output_bytes=10,
            read_path_hashes=("hash-file-a",),
        )
        t3 = ToolActivity(
            provider="codex",
            source="t3_state",
            activity_id="t3-uncorroborated",
            native_session_id="session-1",
            tool_name="command_execution",
            output_bytes=10,
            read_path_hashes=("hash-file-a",),
        )
        scan = ScanResult(activities=[detailed, t3])
        reconcile_scan(scan)

        self.assertEqual(len(scan.activities), 2)
        self.assertEqual(t3.coverage, "unresolved_overlap")

    def test_usage_same_timestamp_with_distinct_token_shape_remains_measured(self) -> None:
        detailed = UsageRecord(
            provider="codex",
            source="codex_rollout",
            record_id="detailed-12",
            granularity="request",
            observed_at="2026-11-28T01:00:00Z",
            native_session_id="session-1",
            output=12,
        )
        distinct = UsageRecord(
            provider="codex",
            source="t3_provider_log",
            record_id="provider-23",
            granularity="request",
            observed_at="2026-11-28T01:00:00Z",
            native_session_id="session-1",
            output=23,
        )
        scan = ScanResult(records=[detailed, distinct])
        reconcile_scan(scan)

        self.assertEqual(len(scan.records), 2)
        self.assertEqual(sum(record.measured_tokens() or 0 for record in scan.records), 35)
        self.assertNotEqual(distinct.coverage, "unresolved_overlap")


class ProviderLogAdapterTest(unittest.TestCase):
    def test_claude_result_fixture_and_acp_blind_spot(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            result_payload = {
                "type": "result",
                "uuid": "result-1",
                "session_id": "claude-session-1",
                "model_usage_since_last_result": {
                    "claude-test": {
                        "inputTokens": 10,
                        "cacheReadInputTokens": 20,
                        "cacheCreationInputTokens": 5,
                        "outputTokens": 8,
                        "thinkingTokens": 3,
                        "costUSD": 0.25,
                    }
                },
            }
            outer = {"provider": "claudeAgent", "event": {"payload": result_payload}}
            acp_outer = {"event": {"provider": "acpRegistry", "kind": "request", "payload": {"method": "session/prompt", "status": "started"}}}
            (root / "events.thread-one.log").write_text(
                "[2026-11-28T01:00:00.000Z] NTIVE: " + json.dumps(outer) + "\n",
                encoding="utf-8",
            )
            (root / "events.thread-two.log").write_text(
                "[2026-11-28T01:00:00.000Z] NTIVE: " + json.dumps(acp_outer) + "\n",
                encoding="utf-8",
            )

            scan = read_t3_provider_logs(root, "2026-11-28")

        self.assertEqual(len(scan.records), 1)
        record = scan.records[0]
        self.assertEqual(record.provider, "claude")
        self.assertEqual(record.measured_tokens(), 43)
        self.assertEqual(record.cost, 0.25)
        self.assertEqual(record.currency, "USD")
        self.assertIn("devin", scan.providers)
        self.assertTrue(any("no usage counters" in notice.message for notice in scan.notices))


if __name__ == "__main__":
    unittest.main()
