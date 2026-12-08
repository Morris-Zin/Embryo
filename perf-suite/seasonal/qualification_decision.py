#!/usr/bin/env python3
"""Fail-closed separation of workload success from 2 GiB qualification."""

import argparse
from datetime import date
import json
import pathlib
import re
import sys

from csv_export_compare import PINNED_EXPORT_CURRENCY_PRECISION
from resource_proof import frozen_envelope_matches
import verify_run
from verify_run import EXPECTED_DOCTYPE

REQUIRED_ORACLE_CHECKS = {
    'numbering', 'voucher_rows', 'stock_ledger', 'gl_entries', 'bins',
    'reports', 'retries', 'csv', 'perf_parity_require_db',
}


def acceptance_fixture_sha256():
    try:
        data = json.loads((pathlib.Path(__file__).resolve().with_name('acceptance-fixture.json')).read_text(encoding='utf-8'))
        return str(data.get('sha256') or '')
    except Exception:
        return ''


PINNED_ACCEPTANCE_FIXTURE_SHA256 = acceptance_fixture_sha256()


def load_json(path):
    try:
        value = json.loads(pathlib.Path(path).read_text(encoding='utf-8'))
        return value if isinstance(value, dict) else {}
    except Exception:
        return {}


def command_succeeded(path):
    try:
        return path.read_text(encoding='utf-8').strip() == '0'
    except (OSError, ValueError):
        return False


def rows_by_service(proof):
    rows = proof.get('services')
    if not isinstance(rows, list):
        return {}
    return {row['service']: row for row in rows if isinstance(row, dict) and isinstance(row.get('service'), str)}


def resource_window_comparison(before, after):
    """Compare service identity/restart/OOM state across the measured window."""
    before_rows = rows_by_service(before or {})
    after_rows = rows_by_service(after or {})
    problems = []
    for service in sorted(set(before_rows) | set(after_rows)):
        old = before_rows.get(service)
        new = after_rows.get(service)
        if old is None or new is None:
            problems.append(f'{service}: missing in one resource proof')
            continue
        if old.get('id') != new.get('id'):
            problems.append(f'{service}: container identity changed {old.get("id")} -> {new.get("id")}')
        old_restart = old.get('restart_count')
        new_restart = new.get('restart_count')
        if old_restart is None or new_restart is None:
            problems.append(f'{service}: restart counter evidence missing in one resource proof')
        else:
            try:
                restart_changed = int(old_restart) != int(new_restart)
            except (TypeError, ValueError):
                restart_changed = True
                problems.append(f'{service}: restart counter evidence is not numeric')
            if restart_changed:
                problems.append(f'{service}: restart count changed {old_restart} -> {new_restart}')
        for key, label in (('started_at', 'start timestamp'), ('pid', 'process id')):
            old_value = old.get(key)
            new_value = new.get(key)
            if old_value in (None, '') or new_value in (None, ''):
                problems.append(f'{service}: {label} evidence missing in one resource proof')
            elif key == 'pid':
                try:
                    changed = int(old_value) != int(new_value)
                except (TypeError, ValueError):
                    changed = True
                    problems.append(f'{service}: process id evidence is not numeric')
                if changed:
                    problems.append(f'{service}: process id changed {old_value} -> {new_value}')
            elif old_value != new_value:
                problems.append(f'{service}: start timestamp changed {old_value} -> {new_value}')
        if bool(old.get('oom_killed')) != bool(new.get('oom_killed')):
            problems.append(f'{service}: OOM state changed {old.get("oom_killed")} -> {new.get("oom_killed")}')
    return {'passed': not problems, 'problems': problems}


def oracle_evidence_ok(evidence, run_id, *, app_commit_sha=None, fixture_sha256=None):
    if evidence.get('schema_version') != 'seasonal-stock-oracle-v1':
        return False, 'missing seasonal-stock-oracle-v1 evidence'
    if evidence.get('run_id') != run_id:
        return False, 'oracle evidence run_id does not match this qualification run'
    if app_commit_sha is not None and (
        not app_commit_sha or evidence.get('app_commit_sha') != app_commit_sha
    ):
        return False, 'oracle evidence does not match the deployed application commit'
    if fixture_sha256 is not None and (
        not fixture_sha256 or evidence.get('fixture_sha256') != fixture_sha256
    ):
        return False, 'oracle evidence does not match the restored fixture'
    if evidence.get('passed') is not True:
        return False, 'oracle evidence did not pass'
    checks = evidence.get('checks') or {}
    missing = sorted(key for key in REQUIRED_ORACLE_CHECKS if checks.get(key) is not True)
    if missing:
        return False, 'oracle checks missing/failing: ' + ','.join(missing)
    return True, ''


def steady_voucher_evidence_ok(verification, config, run_id, rate):
    """Bind the independent MariaDB reconciliation to this exact steady run."""
    if (
        verification.get('passed') is not True or verification.get('defects') != []
        or verification.get('verifier') != 'independent-direct-mariadb-readonly'
    ):
        return False, 'independent steady voucher reconciliation missing or failed'
    if (
        verification.get('run_id') != run_id or config.get('run_id') != run_id
        or not config.get('run_prefix') or verification.get('run_prefix') != config['run_prefix']
    ):
        return False, 'independent voucher reconciliation does not identify this workload run'
    if type(rate) is not int or rate not in (100, 125):
        return False, 'independent voucher reconciliation has no supported steady rate'
    expected = rate * 60
    totals = {'started': expected, 'completed': expected, 'rejected': 0, 'unknown': 0}
    if any(type(verification.get(key)) is not int or verification[key] != count for key, count in totals.items()):
        return False, f'independent voucher reconciliation must show exactly {expected} started and completed with zero rejects or unknowns'
    by_type = verification.get('by_type')
    if not isinstance(by_type, dict) or set(by_type) != set(EXPECTED_DOCTYPE):
        return False, 'independent voucher reconciliation is missing a voucher type or has an unexpected type'
    started_total = 0
    for voucher_type, row in by_type.items():
        if not isinstance(row, dict) or type(row.get('started')) is not int or row['started'] <= 0:
            return False, f'independent {voucher_type} reconciliation has no valid start count'
        counts = {'found': row['started'], 'confirmed': row['started'], 'missing': 0, 'duplicates': 0, 'unknown': 0}
        if any(type(row.get(key)) is not int or row[key] != count for key, count in counts.items()):
            return False, f'independent {voucher_type} reconciliation has missing, duplicate, or unconfirmed vouchers'
        started_total += row['started']
    if started_total != expected:
        return False, 'independent voucher type counts do not reconcile to the scheduled total'
    return True, ''


def cold_export_parity_ok(receipt, events):
    from guest_resources import event_time

    starts = [event for event in events if event.get('event') == 'export_start']
    completions = [event for event in events if event.get('event') == 'export_complete']
    if len(starts) != 1 or len(completions) != 1:
        return False, 'steady workload must start and finish exactly one full-year export'
    start, complete = starts[0], completions[0]
    if not start.get('export_cycle') or start['export_cycle'] != complete.get('export_cycle'):
        return False, 'cold export completion does not match the export started in the workload'
    if complete.get('cold_enqueue') is not True:
        return False, 'the measured export did not enqueue a new job'
    try:
        measured_start = event_time(events, 'measured_window_start')
        scheduled = event_time(events, 'scheduled_load_start')
        started = event_time(events, 'export_start')
        completed = event_time(events, 'export_complete')
        measured_end = event_time(events, 'measured_window_end')
    except (ValueError, KeyError, TypeError, AttributeError) as exc:
        return False, f'cannot place the cold export in the measured hour: {exc}'
    scheduled_end = scheduled + 3600
    if measured_start > scheduled or measured_end < scheduled_end:
        return False, 'the measured window does not cover the scheduled hour'
    if not scheduled <= started <= completed <= scheduled_end:
        return False, 'the cold export started or completed outside the scheduled hour'
    comparison = receipt.get('logical_comparison') or {}
    if receipt.get('schema_version') != 'original-export-csv-verification-v1' or not all(
        receipt.get(key) is True for key in ('passed', 'header_exact', 'row_count_exact')
    ) or comparison.get('passed') is not True:
        return False, 'missing or failing issue-28 stock CSV comparison receipt'
    if comparison.get('currency_precision') != PINNED_EXPORT_CURRENCY_PRECISION:
        return False, 'stock CSV comparison did not use the pinned currency precision'
    actor = complete.get('actor_user')
    if (
        not isinstance(actor, str) or not actor.strip()
        or actor != start.get('actor_user') or actor != receipt.get('stock_actor_user')
    ):
        return False, 'stock CSV actor differs from the measured export or is missing'
    filters = receipt.get('filters') or {}
    if not complete.get('company') or filters.get('company') != complete['company']:
        return False, 'stock CSV comparison company differs from the measured export'
    if filters.get('group_by') != 'Invoice' or complete.get('window_scope') != 'full_year' or any(
        not complete.get(f'window_{key}') or filters.get(key) != complete[f'window_{key}']
        for key in ('from_date', 'to_date')
    ):
        return False, 'stock CSV comparison window differs from the measured full-year export'
    if set(filters) != {'company', 'group_by', 'from_date', 'to_date'}:
        return False, 'stock CSV comparison contains filters absent from the measured export'
    try:
        from_date = date.fromisoformat(filters['from_date'])
        to_date = date.fromisoformat(filters['to_date'])
    except (TypeError, ValueError):
        return False, 'measured export report window has invalid dates'
    if (to_date - from_date).days < 364:
        return False, 'measured export report window spans fewer than 365 inclusive dates'
    digest = str(complete.get('sha256') or '')
    actual_csv = receipt.get('actual_csv') or {}
    if not re.fullmatch(r'[0-9a-f]{64}', digest) or actual_csv.get('sha256') != digest:
        return False, 'stock CSV comparison was run against a different candidate export'
    if (
        not complete.get('body_bytes') or not complete.get('row_count')
        or actual_csv.get('bytes') != complete['body_bytes']
        or actual_csv.get('data_rows') != complete['row_count']
    ):
        return False, 'stock CSV comparison byte or row counts differ from the measured download'
    expected_csv = receipt.get('expected_csv') or {}
    if (
        not re.fullmatch(r'[0-9a-f]{64}', str(expected_csv.get('sha256') or ''))
        or type(expected_csv.get('bytes')) is not int or expected_csv['bytes'] <= 0
        or expected_csv.get('data_rows') != actual_csv['data_rows']
    ):
        return False, 'missing or inconsistent stock CSV identity'
    return True, ''


def acceptance_config_ok(k6_config):
    phases = k6_config.get('phases') or []
    baseline = next((row for row in phases if row.get('phase') == 'baseline' or row.get('name') == 'baseline'), {})
    problems = []
    if k6_config.get('profile') != 'acceptance':
        problems.append('k6 config profile is not acceptance')
    if int(baseline.get('duration_seconds') or 0) < 3600:
        problems.append('acceptance baseline duration is below one full hour')
    if k6_config.get('managers_enabled') is not True:
        problems.append('manager traffic is not enabled in k6 config')
    target = k6_config.get('steady_target_rate')
    if target:
        if len(phases) != 1 or baseline.get('duration_seconds') != 3600:
            problems.append('steady acceptance must consist of one 3600-second rate')
        schedule = baseline.get('steady_schedule') or {}
        if target not in (100, 125) or schedule.get('total') != target * 60:
            problems.append('steady acceptance schedule must contain exactly 6000 or 7500 vouchers')
        if k6_config.get('export_enabled') is not True:
            problems.append('steady acceptance requires a cold full-year export')
        cutoff = k6_config.get('background_sale_min_lines')
        if type(cutoff) is not int or cutoff != 0:
            problems.append('steady acceptance requires synchronous voucher posting')
        if k6_config.get('preauthenticated_actors') is not False:
            problems.append('steady acceptance requires evidence of independent client sessions')
        if k6_config.get('manager_target_override') is not False:
            problems.append('steady acceptance requires evidence that managers used the cashier target')
    return not problems, problems


def decide(
    artifact_dir, workload_exit, run_id, seasonal_profile, preflight=False, *,
    steady_rate=None, adr0006_large_sale_amendment=False,
):
    artifact = pathlib.Path(artifact_dir)
    verification = load_json(artifact / 'seasonal-verification.json')
    before = load_json(artifact / 'resource-proof-before.json')
    after = load_json(artifact / 'resource-proof-after.json')
    foreign_start = load_json(artifact / 'foreign-load-start.json')
    foreign_end = load_json(artifact / 'foreign-load-end.json')
    candidate = load_json(artifact / 'candidate-deployment.json')
    migration = load_json(artifact / 'candidate-migration.json')
    candidate_apps = load_json(artifact / 'candidate-apps.json')
    guest_before = load_json(artifact / 'guest-attestation-before.json')
    guest_after = load_json(artifact / 'guest-attestation-after.json')
    oracle = load_json(artifact / 'oracle-evidence.json')
    fixture_restore = load_json(artifact / 'fixture-restore.json')
    load_generator = load_json(artifact / 'load-generator-attestation.json')
    attribution = load_json(artifact / 'attribution' / 'attribution-summary.json')
    environment = load_json(artifact / 'environment-attestation.json')
    k6_log = artifact / 'k6.log'

    # Bind the copied receipts to the public config and outcomes in the measured log.
    k6_config = {}
    k6_events = None
    try:
        k6_events = verify_run.parse_events(k6_log)
        k6_config = k6_events.get('config') or {}
    except Exception:
        k6_events = None
    k6_summary_sha256 = None
    if k6_events is not None:
        try:
            _, k6_summary_sha256 = verify_run.read_hashed_input(artifact / 'k6-summary.json')
        except OSError:
            pass

    workload_passed = workload_exit == 0
    foreign_counts = [foreign_start.get('foreign_count', -1), foreign_end.get('foreign_count', -1)]
    foreign_invalid = any(count != 0 for count in foreign_counts)
    lease_renewal_failed = (artifact / 'lease-renew.failed').exists()
    timing_valid = not (foreign_invalid or lease_renewal_failed)

    resource_after_exit_ok = command_succeeded(artifact / 'resource-proof-after.exit')
    resource_measurement_ok = before.get('measurement_passed') is True and after.get('measurement_passed') is True and resource_after_exit_ok
    resource_budget_ok = before.get('within_budget') is True and after.get('within_budget') is True
    resource_envelope_ok = frozen_envelope_matches(before) and frozen_envelope_matches(after)
    window = resource_window_comparison(before, after)
    resource_window_ok = resource_measurement_ok and resource_budget_ok and resource_envelope_ok and window['passed']

    guest_ok = guest_before.get('passed') is True and guest_after.get('passed') is True
    guest_stable = all(
        guest_before.get(key) == guest_after.get(key)
        for key in ('cpuset_cpus_effective', 'cpu_max', 'memory_max_bytes', 'memory_swap_max', 'online_cpu_count', 'nproc_count', 'guest_mem_total_bytes', 'guest_swap_total_bytes')
    ) if guest_before and guest_after else False
    guest_attestation_ok = guest_ok and guest_stable

    steady = steady_rate is not None or bool(k6_config.get('steady_target_rate'))
    oracle_identity = {
        'app_commit_sha': candidate.get('app_commit_sha') or '',
        'fixture_sha256': fixture_restore.get('fixture_sha256') or '',
    } if steady else {}
    oracle_ok, oracle_problem = oracle_evidence_ok(oracle, run_id, **oracle_identity)
    if not command_succeeded(artifact / 'oracle-command.exit'):
        oracle_ok = False
        oracle_problem = 'paired oracle command missing or exited nonzero'
    elif steady and not command_succeeded(artifact / 'oracle-before-command.exit'):
        oracle_ok = False
        oracle_problem = 'opening stock-oracle capture command missing or exited nonzero'
    elif steady and oracle_ok and oracle.get('order_scope') != 'source-ledger-matched':
        oracle_ok = False
        oracle_problem = 'oracle evidence must use source-ledger-matched native posting order'
    csv_parity_ok = None
    guest_resources = None
    guest_resource_problem = ''
    if k6_config.get('steady_target_rate'):
        if command_succeeded(artifact / 'csv-export-verification.exit'):
            csv_parity_ok, csv_problem = cold_export_parity_ok(
                load_json(artifact / 'csv-export-verification.json'), k6_events['events'],
            )
        else:
            csv_parity_ok = False
            csv_problem = 'stock CSV comparator command missing or exited nonzero'
        from guest_resources import summarize as summarize_guest_resources
        try:
            guest_resources = summarize_guest_resources(artifact / 'guest-resources.jsonl', k6_events['events'])
            if any(guest_resources[key] for key in ('peak_swap_bytes', 'oom_events', 'oom_kills')):
                guest_resource_problem = 'parent cgroup recorded swap or OOM during the steady run'
        except (OSError, ValueError, TypeError, KeyError) as exc:
            guest_resource_problem = f'parent cgroup resource samples invalid: {exc}'
    acceptance_ok, acceptance_problems = acceptance_config_ok(k6_config)
    acceptance_profile_ok = seasonal_profile == 'acceptance' and not preflight and acceptance_ok
    managers_enabled = k6_config.get('managers_enabled') is True

    evidence_problems = []
    if not timing_valid:
        evidence_problems.append('foreign load or lease renewal failure invalidates timing')
    if not window['passed']:
        evidence_problems.extend(window['problems'])
    if not resource_measurement_ok:
        evidence_problems.append('pre/post resource measurement or post-run proof command did not pass')
    if not resource_budget_ok:
        evidence_problems.append('pre/post resource budget did not pass')
    if not resource_envelope_ok:
        profiles = [proof.get('runtime_profile', 'unknown') for proof in (before, after)]
        evidence_problems.append(f'qualification requires the frozen ADR 0004 resource profile and headroom; alternate profiles are diagnostic only (observed: {profiles})')
    if not acceptance_profile_ok:
        evidence_problems.append('run is not the unmodified full-hour acceptance profile with managers enabled')
        evidence_problems.extend(acceptance_problems)
    if steady_rate is not None and k6_config.get('steady_target_rate') != steady_rate:
        evidence_problems.append(f'k6 steady rate does not match the requested {steady_rate} vouchers/min')
    if k6_config.get('adr0006_large_sale_amendment', False) is not adr0006_large_sale_amendment or (
        adr0006_large_sale_amendment and (steady_rate not in (100, 125) or preflight)
    ):
        evidence_problems.append('k6 ADR 0006 large-sale amendment does not match the requested steady run')
    if adr0006_large_sale_amendment or k6_config.get('adr0006_large_sale_amendment') is True:
        evidence_problems.append('ADR 0006 large-sale amendment is diagnostic only; frozen qualification requires every cashier class below 1500 ms')
    if not managers_enabled:
        evidence_problems.append('cashier-only/manager-disabled evidence cannot qualify')
    if not guest_attestation_ok:
        evidence_problems.append('ADR guest envelope attestation missing, failed, or changed')
    if not oracle_ok:
        evidence_problems.append(oracle_problem)
    if not run_id or k6_config.get('run_id') != run_id:
        evidence_problems.append('k6 log run_id does not match this qualification run')
    database_ok = (
        k6_events is not None
        and verification.get('passed') is True
        and verify_run.verification_matches_workload(verification, k6_events)
    )
    if not database_ok:
        evidence_problems.append('independent database verification missing, failed, or disagrees with the k6 run')
    steady_voucher_ok = None
    steady_posting_mode_ok = None
    if steady:
        steady_voucher_ok, voucher_problem = steady_voucher_evidence_ok(
            verification, k6_config, run_id, steady_rate if steady_rate is not None else k6_config.get('steady_target_rate'),
        )
        if not steady_voucher_ok:
            evidence_problems.append(voucher_problem)
        posting_mode = candidate.get('posting_mode')
        steady_posting_mode_ok = isinstance(posting_mode, dict) and all(
            type(posting_mode.get(key)) is int and posting_mode[key] == 0
            for key in ('background_sale_min_lines', 'khitmee_background_sales')
        )
        if not steady_posting_mode_ok:
            evidence_problems.append('steady qualification requires verified synchronous posting on the deployed site')
    if csv_parity_ok is False:
        evidence_problems.append(csv_problem)
    if guest_resource_problem:
        evidence_problems.append(guest_resource_problem)
    load_generator_ok = load_generator.get('schema_version') == 'seasonal-load-generator-attestation-v1' and load_generator.get('passed') is True and load_generator.get('off_guest') is True
    if not load_generator_ok:
        evidence_problems.append('off-guest k6 load-generator attestation missing, failed, or diagnostic only')
    attribution_ok = (
        attribution.get('schema_version') == 'seasonal-request-attribution-v2'
        and attribution.get('collection_passed') is True
        and attribution.get('run_id') == run_id
        and attribution.get('request_id_prefix') == f'{run_id}-vu'
        and k6_events is not None
        and attribution.get('k6_log_sha256') == k6_events['k6_log_sha256']
        and k6_summary_sha256 is not None
        and attribution.get('k6_summary_sha256') == k6_summary_sha256
    )
    rejected_requests = attribution.get('http_429_count')
    if steady and (type(rejected_requests) is not int or rejected_requests != 0):
        attribution_ok = False
        evidence_problems.append('nonzero or missing HTTP 429 count during the steady run')
    if not attribution_ok:
        evidence_problems.append('request attribution collection evidence missing, failed, or disagrees with the k6 run')
    environment_generator = environment.get('load_generator') or {}
    environment_generator_ok = (
        environment_generator.get('checked') is True
        and environment_generator.get('distinct_from_guest') is True
        and bool(environment_generator.get('declared_host_identity'))
    )
    environment_ok = environment.get('passed') is True and environment.get('attestation') == 'qualifying' and environment_generator_ok
    if not environment_ok:
        evidence_problems.append('owner host-environment attestation missing, inconsistent, unchecked, or diagnostic only')
    actual_fixture_sha = str(fixture_restore.get('fixture_sha256') or '')
    fixture_pin_ok = bool(PINNED_ACCEPTANCE_FIXTURE_SHA256) and actual_fixture_sha == PINNED_ACCEPTANCE_FIXTURE_SHA256
    fixture_restore_ok = (
        fixture_restore.get('passed') is True
        and len(actual_fixture_sha) == 64
        and fixture_pin_ok
        and fixture_restore.get('archive_format') == 'cold-named-volume-tar/v1'
        and len(str(fixture_restore.get('fixture_manifest_sha256') or '')) == 64
    )
    if not fixture_restore_ok:
        if len(actual_fixture_sha) == 64 and not fixture_pin_ok:
            evidence_problems.append('restored fixture digest is not the pinned acceptance fixture; evidence is diagnostic only')
        else:
            evidence_problems.append('verified cold-volume fixture restore/manifest evidence missing or failed')
    if not candidate.get('app_commit_sha') or not candidate.get('app_tree_hash'):
        evidence_problems.append('candidate commit/tree evidence missing')
    migration_tree_hash_ok = (
        migration.get('exit_code') == 0
        and migration.get('tree_hash_verified') is True
        and migration.get('hash_algorithm') == 'git-tree-object-sha1'
        and migration.get('app_tree_hash_expected') == candidate.get('app_tree_hash')
        and migration.get('pre_migration_app_tree_hash') == candidate.get('app_tree_hash')
        and migration.get('post_migration_app_tree_hash') == candidate.get('app_tree_hash')
        and migration.get('migrated_app_tree_hash') == candidate.get('app_tree_hash')
    )
    candidate_apps_ok = (
        candidate_apps.get('passed') is True
        and 'khitmee_ops' in (candidate_apps.get('apps_txt') or [])
        and not (candidate_apps.get('missing_from_apps_txt') or [])
        and not (candidate_apps.get('extra_in_apps_txt') or [])
    )
    if not candidate_apps_ok:
        evidence_problems.append('candidate apps.txt evidence missing or inconsistent with restored installed apps')
    if migration.get('exit_code') != 0:
        evidence_problems.append('candidate migration evidence missing or failed')
    elif not migration_tree_hash_ok:
        evidence_problems.append('migrated app tree digest missing or does not match the selected candidate tree')

    qualification_evidence = not evidence_problems
    qualified_bool = qualification_evidence and workload_passed
    qualified = 'GO' if qualified_bool else 'NO-GO'
    verdict = 'INVALID' if not timing_valid else qualified
    exit_code = workload_exit
    if not timing_valid:
        exit_code = workload_exit or 6
    elif seasonal_profile == 'acceptance' and not preflight and not qualified_bool:
        exit_code = workload_exit or 7

    verified_types = verification.get('by_type')
    duplicates = sum(
        row['duplicates'] for row in verified_types.values()
        if isinstance(row, dict) and type(row.get('duplicates')) is int
    ) if isinstance(verified_types, dict) else 0
    postrun_services = rows_by_service(after).values()
    oom = [row.get('service') for row in postrun_services if row.get('oom_killed')]
    restarts = [
        {'service': row.get('service'), 'restart_count': row.get('restart_count')}
        for row in postrun_services if row.get('restart_count')
    ]
    return {
        'verdict': verdict,
        'qualification_scope': 'single-run',
        'steady_series_passed': False,
        'full_campaign_qualified': False,
        'workload_passed': workload_passed,
        'workload_verdict': 'GO' if workload_passed else 'NO-GO',
        'qualification_evidence': qualification_evidence,
        'qualified': qualified,
        'qualified_passed': qualified_bool,
        'qualification_evidence_problems': evidence_problems,
        'requested_steady_rate': steady_rate,
        'requested_adr0006_large_sale_amendment': adr0006_large_sale_amendment,
        'valid_for_timing': timing_valid,
        'lease_renewal_failed': lease_renewal_failed,
        'seasonal_profile': seasonal_profile,
        'preflight': bool(preflight),
        'acceptance_profile_ok': acceptance_profile_ok,
        'managers_enabled': managers_enabled,
        'guest_attestation_ok': guest_attestation_ok,
        'oracle_evidence_ok': oracle_ok,
        'independent_database_correctness_ok': database_ok,
        'steady_voucher_reconciliation_ok': steady_voucher_ok,
        'steady_deployed_posting_mode_ok': steady_posting_mode_ok,
        'cold_export_parity_ok': csv_parity_ok,
        'guest_resources': guest_resources,
        'load_generator_ok': load_generator_ok,
        'load_generator_attestation': load_generator.get('attestation'),
        'load_generator_endpoint': load_generator.get('generator_endpoint'),
        'load_generator_daemon_identity': load_generator.get('generator_daemon_identity'),
        'attribution_collection_ok': attribution_ok,
        'attribution_collection_problems': attribution.get('collection_problems', []),
        'attribution_join_ratio': attribution.get('join_ratio'),
        'environment_attestation_ok': environment_ok,
        'environment_attestation': environment.get('attestation'),
        'environment_attestation_problems': environment.get('problems', []),
        'resource_window_ok': resource_window_ok,
        'resource_window_problems': window['problems'],
        'qualification_resource_measurement_ok': resource_measurement_ok,
        'qualification_resource_budget_ok': resource_budget_ok,
        'qualification_frozen_resource_envelope_ok': resource_envelope_ok,
        'workload_memory_limit_mib_before': before.get('workload_memory_limit_total_mib'),
        'workload_memory_limit_mib_after': after.get('workload_memory_limit_total_mib'),
        'resource_budget_problems_before': before.get('budget_problems', []),
        'resource_budget_problems_after': after.get('budget_problems', []),
        'workload_exit': workload_exit,
        'fixture_sha256': fixture_restore.get('fixture_sha256'),
        'pinned_acceptance_fixture_sha256': PINNED_ACCEPTANCE_FIXTURE_SHA256,
        'fixture_is_acceptance_pin': fixture_pin_ok,
        'fixture_archive': fixture_restore.get('archive'),
        'fixture_archive_format': fixture_restore.get('archive_format'),
        'fixture_manifest_path': fixture_restore.get('fixture_manifest_path'),
        'fixture_manifest_sha256': fixture_restore.get('fixture_manifest_sha256'),
        'fixture_restore_passed': fixture_restore.get('passed') is True,
        'fixture_evidence_ok': fixture_restore_ok,
        'fixture_restore_artifact': str(artifact / 'fixture-restore.json'),
        'app_checkout': candidate.get('app_checkout'),
        'app_ref': candidate.get('app_ref'),
        'app_commit_sha': candidate.get('app_commit_sha'),
        'app_tree_hash': candidate.get('app_tree_hash'),
        'app_tree_path': candidate.get('app_tree_path'),
        'candidate_migration_required': migration.get('required') is True,
        'candidate_migration_exit_code': migration.get('exit_code'),
        'candidate_migration_tree_hash_verified': migration.get('tree_hash_verified') is True,
        'candidate_migrated_app_tree_hash': migration.get('migrated_app_tree_hash'),
        'migration_tree_hash_ok': migration_tree_hash_ok,
        'candidate_apps_ok': candidate_apps_ok,
        'candidate_apps_missing': candidate_apps.get('missing_from_apps_txt', []),
        'candidate_apps_extra': candidate_apps.get('extra_in_apps_txt', []),
        'candidate_migration_log': migration.get('log'),
        'candidate_role_grants': candidate.get('role_grants_artifact'),
        'request_attribution_summary': str(artifact / 'attribution' / 'attribution-summary.json'),
        'duplicates': duplicates,
        'docker_oom_killed_after_run': oom,
        'restart_counts_after_run': restarts,
        'foreign_load_start_count': foreign_start.get('foreign_count'),
        'foreign_load_end_count': foreign_end.get('foreign_count'),
        'foreign_load_start': foreign_start.get('foreign_containers', []),
        'foreign_load_end': foreign_end.get('foreign_containers', []),
        'baseline_containers_start': foreign_start.get('baseline_containers', []),
        'baseline_containers_end': foreign_end.get('baseline_containers', []),
        'scorecard': str(artifact / 'scorecard.md'),
        'resource_proof_before': str(artifact / 'resource-proof-before.json'),
        'resource_proof_after': str(artifact / 'resource-proof-after.json'),
        'guest_attestation_before': str(artifact / 'guest-attestation-before.json'),
        'guest_attestation_after': str(artifact / 'guest-attestation-after.json'),
        'oracle_evidence': str(artifact / 'oracle-evidence.json'),
        'foreign_load_start_artifact': str(artifact / 'foreign-load-start.json'),
        'foreign_load_end_artifact': str(artifact / 'foreign-load-end.json'),
        'exit_code': exit_code,
    }


def main(argv=None):
    parser = argparse.ArgumentParser()
    parser.add_argument('--artifact-dir')
    parser.add_argument('--workload-exit', type=int)
    parser.add_argument('--run-id')
    parser.add_argument('--seasonal-profile')
    parser.add_argument('--series-manifest', type=pathlib.Path)
    parser.add_argument('--preflight', action='store_true')
    # The runner also emits high-rate diagnostic results. acceptance_config_ok
    # still rejects those rates for frozen qualification.
    parser.add_argument('--steady-rate', type=int, choices=(100, 125, 150, 200, 250, 300))
    parser.add_argument('--adr0006-large-sale-amendment', action='store_true')
    args = parser.parse_args(argv)
    if args.series_manifest is not None:
        if any(value is not None for value in (args.artifact_dir, args.workload_exit, args.run_id,
                                                args.seasonal_profile, args.steady_rate)
               ) or args.preflight or args.adr0006_large_sale_amendment:
            parser.error('--series-manifest cannot be combined with single-run flags')
        from qualification_series import SERIES_SCOPE, replay_series
        try:
            result = replay_series(args.series_manifest, decide)
        except (OSError, ValueError, KeyError, TypeError, AttributeError) as exc:
            result = {'qualification_scope': SERIES_SCOPE, 'steady_series_passed': False,
                      'full_campaign_qualified': False, 'problem': str(exc)}
        print(json.dumps(result, indent=2, sort_keys=True))
        return 0 if result['steady_series_passed'] else 7
    if any(value is None for value in (args.artifact_dir, args.workload_exit, args.run_id, args.seasonal_profile)):
        parser.error('a single run requires --artifact-dir, --workload-exit, --run-id and --seasonal-profile')
    result = decide(
        args.artifact_dir, args.workload_exit, args.run_id, args.seasonal_profile, args.preflight,
        steady_rate=args.steady_rate,
        adr0006_large_sale_amendment=args.adr0006_large_sale_amendment,
    )
    out = pathlib.Path(args.artifact_dir) / 'final-result.json'
    out.write_text(json.dumps(result, indent=2, sort_keys=True) + chr(10), encoding='utf-8')
    print('FINAL ' + result['verdict'] + ' workload=' + result['workload_verdict'] + ' qualified=' + result['qualified']
          + ' duplicates=' + str(result['duplicates']) + ' scope=single-run steady-series=NOT-EVALUATED')
    print('final result: ' + str(out))
    return result['exit_code']


if __name__ == '__main__':
    sys.exit(main())
