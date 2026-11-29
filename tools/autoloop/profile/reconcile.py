from __future__ import annotations

from collections import Counter
from typing import Optional

from .model import ScanNotice, ScanResult, ToolActivity, UsageRecord
from .util import parse_time

TOKEN_FIELDS = ("cached_input", "cache_write", "uncached_input", "output", "reasoning")


def session_key(record: UsageRecord) -> tuple[str, str] | None:
    if not record.native_session_id:
        return None
    return (record.provider, record.native_session_id)


DETAILED_SOURCES = {"claude_transcript", "codex_rollout"}


def token_shape(record: UsageRecord) -> tuple[int | None, ...]:
    return tuple(getattr(record, field_name) for field_name in TOKEN_FIELDS)


def same_timestamp(left: object, right: object) -> bool:
    left_time = parse_time(left)
    right_time = parse_time(right)
    return left_time is not None and right_time is not None and left_time == right_time


def classify_provider_overlap(record: UsageRecord, detailed_records: list[UsageRecord]) -> str:
    if not detailed_records or not record.has_usage():
        return "no_detailed_usage"

    detailed_request_ids = {detail.native_request_id for detail in detailed_records if detail.native_request_id}
    covered_ids = {value for value in record.covered_request_ids if value}
    if covered_ids:
        matched = [detail for detail in detailed_records if detail.native_request_id in covered_ids]
        if matched and covered_ids.issubset(detailed_request_ids):
            return "overlap"
        if not matched and all(detail.native_request_id for detail in detailed_records):
            return "unmatched"
        return "unresolved"

    if record.native_request_id:
        if any(detail.native_request_id == record.native_request_id for detail in detailed_records):
            return "overlap"
        if all(detail.native_request_id for detail in detailed_records):
            return "unmatched"
        return "unresolved"

    shape = token_shape(record)
    if record.native_turn_id:
        same_turn = [detail for detail in detailed_records if detail.native_turn_id == record.native_turn_id]
        if any(token_shape(detail) == shape for detail in same_turn):
            return "overlap"
        if same_turn:
            return "unresolved"
        if all(detail.native_turn_id for detail in detailed_records):
            return "unmatched"
        return "unresolved"

    same_time = [detail for detail in detailed_records if same_timestamp(record.observed_at, detail.observed_at)]
    if any(token_shape(detail) == shape for detail in same_time):
        return "overlap"
    if same_time:
        return "unmatched"
    return "unresolved"


def chronological_key(record: UsageRecord, sequence: int) -> tuple[bool, float, int]:
    parsed = parse_time(record.observed_at)
    return (parsed is None, parsed.timestamp() if parsed is not None else 0.0, sequence)


def select_detailed_match(record: UsageRecord, candidates: list[UsageRecord], sequences: dict[int, int]) -> UsageRecord | None:
    ordered = sorted(candidates, key=lambda detail: chronological_key(detail, sequences.get(id(detail), 0)))
    if record.native_request_id:
        for detail in ordered:
            if detail.native_request_id == record.native_request_id:
                return detail
        return None
    shape = token_shape(record)
    if record.native_turn_id:
        for detail in ordered:
            if detail.native_turn_id == record.native_turn_id and token_shape(detail) == shape:
                return detail
        return None
    for detail in ordered:
        if token_shape(detail) == shape and same_timestamp(record.observed_at, detail.observed_at):
            return detail
    return None


def activity_chronological_key(activity: ToolActivity, sequence: int) -> tuple[bool, float, int]:
    parsed = parse_time(activity.observed_at)
    return (parsed is None, parsed.timestamp() if parsed is not None else 0.0, sequence)


def activity_time_delta(left: ToolActivity, right: ToolActivity) -> float | None:
    left_time = parse_time(left.observed_at)
    right_time = parse_time(right.observed_at)
    if left_time is None or right_time is None:
        return None
    return abs((left_time - right_time).total_seconds())


def canonical_activity_tool_name(tool_name: str | None) -> str | None:
    if tool_name is None:
        return None
    normalized = tool_name.strip().lower()
    aliases = {
        "bash": "exec",
        "shell": "exec",
        "command_execution": "exec",
    }
    return aliases.get(normalized, normalized)


def activity_identity_matches(t3_activity: ToolActivity, detailed: ToolActivity) -> bool:
    if t3_activity.native_call_id and detailed.native_call_id and t3_activity.native_call_id == detailed.native_call_id:
        return True
    return bool(t3_activity.activity_id and t3_activity.activity_id == detailed.activity_id)


def activity_size_evidence_matches(t3_activity: ToolActivity, detailed: ToolActivity) -> bool:
    if t3_activity.output_bytes is not None or detailed.output_bytes is not None:
        return (
            t3_activity.output_bytes is not None
            and detailed.output_bytes is not None
            and t3_activity.output_bytes == detailed.output_bytes
        )
    return (
        t3_activity.input_bytes is not None
        and detailed.input_bytes is not None
        and t3_activity.input_bytes == detailed.input_bytes
    )


def activity_content_differs(t3_activity: ToolActivity, detailed: ToolActivity) -> bool:
    t3_tool = canonical_activity_tool_name(t3_activity.tool_name)
    detailed_tool = canonical_activity_tool_name(detailed.tool_name)
    if t3_tool and detailed_tool and t3_tool != detailed_tool:
        return True
    t3_reads = set(t3_activity.read_path_hashes)
    detailed_reads = set(detailed.read_path_hashes)
    if t3_reads and detailed_reads and t3_reads != detailed_reads:
        return True
    if t3_activity.output_bytes is not None and detailed.output_bytes is not None:
        return t3_activity.output_bytes != detailed.output_bytes
    if t3_activity.output_bytes is None and detailed.output_bytes is None:
        return (
            t3_activity.input_bytes is not None
            and detailed.input_bytes is not None
            and t3_activity.input_bytes != detailed.input_bytes
        )
    return False


def activity_content_corroborates(t3_activity: ToolActivity, detailed: ToolActivity) -> bool:
    t3_tool = canonical_activity_tool_name(t3_activity.tool_name)
    detailed_tool = canonical_activity_tool_name(detailed.tool_name)
    return bool(
        t3_tool
        and detailed_tool
        and t3_tool == detailed_tool
        and set(t3_activity.read_path_hashes) == set(detailed.read_path_hashes)
        and activity_size_evidence_matches(t3_activity, detailed)
    )


def classify_activity_pair(t3_activity: ToolActivity, detailed: ToolActivity) -> str:
    if activity_identity_matches(t3_activity, detailed):
        return "overlap"
    # Two known, different native call IDs are two distinct calls. Never let
    # timestamp/content fallback merge them, however similar they look.
    if t3_activity.native_call_id and detailed.native_call_id:
        return "unmatched"

    delta = activity_time_delta(t3_activity, detailed)
    if activity_content_differs(t3_activity, detailed):
        return "unmatched"
    if activity_content_corroborates(t3_activity, detailed):
        if delta is not None and delta <= 5.0:
            return "overlap"
        if delta is None:
            return "unresolved"
        return "unmatched"
    if delta is None or delta <= 5.0:
        return "unresolved"
    return "unmatched"


def reconcile_scan(scan: ScanResult) -> ScanResult:
    metadata: dict[tuple[str, str], dict[str, object]] = {}
    for record in scan.records:
        if record.source != "t3_state":
            continue
        key = session_key(record)
        if key is None:
            continue
        entry = metadata.setdefault(key, {"project_hit": False, "_retry_values": set(), "_run_values": set()})
        entry["project_hit"] = bool(entry.get("project_hit")) or record.project_hit
        if record.retry is not None:
            entry["_retry_values"].add(record.retry)
        if record.run is not None:
            entry["_run_values"].add(record.run)
        for field_name in ("role", "shard", "task", "thread_id", "model"):
            if not entry.get(field_name) and getattr(record, field_name):
                entry[field_name] = getattr(record, field_name)

    # Project membership is a session fact. When the T3 database is unavailable or
    # lacks a session, a rollout or transcript can still place it in the project;
    # propagate that to same-provider/session records and activities so the project
    # filter does not silently delete their otherwise unmatched usage.
    detailed_project_keys: set[tuple[str, str]] = set()
    for record in scan.records:
        key = session_key(record)
        if key is not None and record.source in DETAILED_SOURCES and record.project_hit:
            detailed_project_keys.add(key)
    for activity in scan.activities:
        if activity.native_session_id and activity.source in DETAILED_SOURCES and activity.project_hit:
            detailed_project_keys.add((activity.provider, activity.native_session_id))
    for key in detailed_project_keys:
        entry = metadata.setdefault(key, {"project_hit": False, "_retry_values": set(), "_run_values": set()})
        entry["project_hit"] = True

    for record in scan.records:
        if record.source == "t3_state":
            continue
        key = session_key(record)
        if key is None or key not in metadata:
            continue
        entry = metadata[key]
        if entry.get("role") and (record.role in (None, "worker", "sidechain")):
            record.role = str(entry["role"])
        for field_name in ("shard", "task", "thread_id", "model"):
            if getattr(record, field_name) is None and entry.get(field_name):
                setattr(record, field_name, entry[field_name])
                record.unknowns.pop(field_name, None)
        retry_values = entry.get("_retry_values") or set()
        if record.retry is None and len(retry_values) == 1:
            record.retry = next(iter(retry_values))
            record.unknowns.pop("retry", None)
        run_values = entry.get("_run_values") or set()
        if record.run is None and len(run_values) == 1:
            record.run = next(iter(run_values))
            record.unknowns.pop("run", None)
        record.project_hit = record.project_hit or bool(entry.get("project_hit"))

    for activity in scan.activities:
        key = (activity.provider, activity.native_session_id) if activity.native_session_id else None
        if key is None or key not in metadata:
            continue
        entry = metadata[key]
        if activity.role in (None, "worker") and entry.get("role"):
            activity.role = str(entry["role"])
        if activity.thread_id is None and entry.get("thread_id"):
            activity.thread_id = str(entry["thread_id"])
        retry_values = entry.get("_retry_values") or set()
        if activity.retry is None and len(retry_values) == 1:
            activity.retry = next(iter(retry_values))
        run_values = entry.get("_run_values") or set()
        if activity.run is None and len(run_values) == 1:
            activity.run = next(iter(run_values))
        activity.project_hit = activity.project_hit or bool(entry.get("project_hit"))

    # Deduplicate activities before building overlap pools: a rollout scanned from
    # several files, or a repeated transcript row, is one call, and its copies must
    # neither inflate bytes nor consume extra one-to-one matches. Activities without
    # an id have no identity to deduplicate on and are kept as observed.
    unique_activities: list[ToolActivity] = []
    first_by_identity: dict[tuple[str, str], ToolActivity] = {}
    duplicate_activities = 0
    for activity in scan.activities:
        if activity.activity_id:
            identity = (activity.source, activity.activity_id)
            first = first_by_identity.get(identity)
            if first is not None:
                first.project_hit = first.project_hit or activity.project_hit
                duplicate_activities += 1
                continue
            first_by_identity[identity] = activity
        unique_activities.append(activity)
    scan.activities = unique_activities

    detailed_activities_by_session: dict[tuple[str, str], list[ToolActivity]] = {}
    for detailed_activity in scan.activities:
        if detailed_activity.native_session_id and detailed_activity.source in DETAILED_SOURCES:
            key = (detailed_activity.provider, detailed_activity.native_session_id)
            detailed_activities_by_session.setdefault(key, []).append(detailed_activity)

    activity_sequences = {id(activity): index for index, activity in enumerate(scan.activities)}
    activity_decisions: dict[int, str] = {}
    assigned_detailed_activity_ids: set[int] = set()
    t3_activity_items = [(index, activity) for index, activity in enumerate(scan.activities) if activity.source == "t3_state"]
    for _index, t3_activity in sorted(t3_activity_items, key=lambda item: activity_chronological_key(item[1], item[0])):
        if not t3_activity.native_session_id:
            continue
        key = (t3_activity.provider, t3_activity.native_session_id)
        detailed_candidates = detailed_activities_by_session.get(key, [])
        remaining = [activity for activity in detailed_candidates if id(activity) not in assigned_detailed_activity_ids]
        if not remaining:
            activity_decisions[id(t3_activity)] = "unmatched"
            continue
        pair_statuses = [(activity, classify_activity_pair(t3_activity, activity)) for activity in remaining]
        overlaps = [activity for activity, status in pair_statuses if status == "overlap"]
        if overlaps:
            match = sorted(overlaps, key=lambda activity: activity_chronological_key(activity, activity_sequences.get(id(activity), 0)))[0]
            assigned_detailed_activity_ids.add(id(match))
            activity_decisions[id(t3_activity)] = "overlap"
        elif any(status == "unresolved" for _activity, status in pair_statuses):
            activity_decisions[id(t3_activity)] = "unresolved"
        else:
            activity_decisions[id(t3_activity)] = "unmatched"

    kept_activities: list[ToolActivity] = []
    shadowed_activities = 0
    unresolved_activities = 0
    for activity in scan.activities:
        decision = activity_decisions.get(id(activity))
        if activity.source == "t3_state" and decision == "overlap":
            shadowed_activities += 1
            continue
        if activity.source == "t3_state" and decision == "unresolved":
            activity.coverage = "unresolved_overlap"
            unresolved_activities += 1
        kept_activities.append(activity)
    scan.activities = kept_activities

    # Deduplicate before building any matching pool: a duplicate observation of one
    # request must not consume a one-to-one overlap match meant for another request.
    dropped = Counter()
    unique_records: list[UsageRecord] = []
    seen: set[tuple[str, str]] = set()
    for record in scan.records:
        dedupe_key = (record.source, record.record_id)
        if dedupe_key in seen:
            dropped["duplicate_record_id"] += 1
            continue
        seen.add(dedupe_key)
        unique_records.append(record)
    scan.records = unique_records

    detailed_by_session: dict[tuple[str, str], list[UsageRecord]] = {}
    for detailed in scan.records:
        key = session_key(detailed)
        if key is not None and detailed.source in DETAILED_SOURCES and detailed.has_usage():
            detailed_by_session.setdefault(key, []).append(detailed)
    sequences = {id(record): index for index, record in enumerate(scan.records)}
    overlap_decisions: dict[int, str] = {}
    assigned_detail_ids: set[int] = set()
    provider_items = [(index, record) for index, record in enumerate(scan.records) if record.source == "t3_provider_log"]
    for _index, provider_record in sorted(provider_items, key=lambda item: chronological_key(item[1], item[0])):
        key = session_key(provider_record)
        if key is None or key not in detailed_by_session:
            continue
        detailed_records = detailed_by_session[key]
        if provider_record.provider == "codex":
            remaining = [detail for detail in detailed_records if id(detail) not in assigned_detail_ids]
            if not remaining:
                overlap_decisions[id(provider_record)] = "unmatched"
                continue
            decision = classify_provider_overlap(provider_record, remaining)
            if decision == "overlap":
                match = select_detailed_match(provider_record, remaining, sequences)
                if match is not None:
                    assigned_detail_ids.add(id(match))
                else:
                    decision = "unresolved"
            overlap_decisions[id(provider_record)] = decision
        else:
            overlap_decisions[id(provider_record)] = classify_provider_overlap(provider_record, detailed_records)

    finer_by_session: dict[tuple[str, str], list[UsageRecord]] = {}
    for finer in scan.records:
        key = session_key(finer)
        if key is not None and finer.source in DETAILED_SOURCES | {"t3_provider_log"} and finer.has_usage():
            finer_by_session.setdefault(key, []).append(finer)

    t3_overlap_decisions: dict[int, str] = {}
    assigned_finer_ids: set[int] = set()
    t3_items = [(index, record) for index, record in enumerate(scan.records) if record.source == "t3_state" and record.has_usage()]
    for _index, t3_record in sorted(t3_items, key=lambda item: chronological_key(item[1], item[0])):
        key = session_key(t3_record)
        if key is None or key not in finer_by_session:
            continue
        remaining = [finer for finer in finer_by_session[key] if id(finer) not in assigned_finer_ids]
        if not remaining:
            t3_overlap_decisions[id(t3_record)] = "unmatched"
            continue
        decision = classify_provider_overlap(t3_record, remaining)
        if decision == "overlap":
            match = select_detailed_match(t3_record, remaining, sequences)
            if match is not None:
                assigned_finer_ids.add(id(match))
            else:
                decision = "unresolved"
        t3_overlap_decisions[id(t3_record)] = decision

    kept: list[UsageRecord] = []
    cost_only = 0
    unresolved_overlap = 0
    unresolved_tokens = 0
    for record in scan.records:
        key = session_key(record)
        if record.source == "t3_state" and key is not None:
            t3_overlap = t3_overlap_decisions.get(id(record))
            if t3_overlap == "overlap":
                dropped["t3_state_shadowed_by_finer_usage"] += 1
                continue
            if t3_overlap == "unresolved":
                unresolved_overlap += 1
                unresolved_tokens += record.raw_measured_tokens() or 0
                record.coverage = "unresolved_overlap"
                record.unknowns["overlap"] = "overlap_with_finer_usage_could_not_be_decided"
        if record.source == "t3_provider_log" and key is not None and key in detailed_by_session:
            overlap = overlap_decisions.get(id(record), "unmatched")
            if overlap == "overlap":
                if record.provider == "claude" and record.cost is not None:
                    for field_name in TOKEN_FIELDS:
                        setattr(record, field_name, None)
                        record.unknowns[field_name] = "tokens_counted_once_in_detailed_claude_transcript"
                    record.coverage = "cost_only"
                    record.granularity = "turn_cost"
                    cost_only += 1
                else:
                    dropped["provider_log_shadowed_by_detailed_usage"] += 1
                    continue
            elif overlap == "unresolved":
                unresolved_overlap += 1
                unresolved_tokens += record.raw_measured_tokens() or 0
                record.coverage = "unresolved_overlap"
                record.unknowns["overlap"] = "overlap_with_detailed_usage_could_not_be_decided"
        kept.append(record)

    scan.records = kept
    if duplicate_activities:
        scan.notices.append(ScanNotice("all", "reconcile", f"{duplicate_activities} tool activities suppressed: duplicate_activity_id"))
    if shadowed_activities:
        scan.notices.append(ScanNotice("all", "reconcile", f"{shadowed_activities} T3 tool activities suppressed: detailed_transcript_or_rollout_activity_preferred"))
    if unresolved_activities:
        scan.notices.append(
            ScanNotice("all", "reconcile", f"{unresolved_activities} T3 tool activities have unresolved coverage against detailed activity", "warning")
        )
    for reason, count in sorted(dropped.items()):
        scan.notices.append(ScanNotice("all", "reconcile", f"{count} records suppressed: {reason}"))
    if cost_only:
        scan.notices.append(ScanNotice("claude", "reconcile", f"{cost_only} turn records retained as cost-only to avoid double-counting detailed tokens"))
    if unresolved_overlap:
        scan.notices.append(
            ScanNotice(
                "all",
                "reconcile",
                f"{unresolved_overlap} usage records have unresolved coverage against finer usage; {unresolved_tokens} tokens excluded from measured totals",
                "warning",
            )
        )
    return scan


def filter_project(scan: ScanResult, project_filter: str | None) -> ScanResult:
    if not project_filter:
        return scan
    scan.records = [record for record in scan.records if record.project_hit]
    scan.activities = [activity for activity in scan.activities if activity.project_hit]
    return scan
