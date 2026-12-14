"""Close and replay the existing protected seasonal judge across ten restored hours."""

import argparse
from collections import Counter
import csv
from hashlib import sha256
import json
import os
from pathlib import Path
import re
import sqlite3
import subprocess
import sys
import time
from types import ModuleType, SimpleNamespace

from csv_export_compare import PINNED_EXPORT_CURRENCY_PRECISION, compare_csv_files
from guest_resources import event_time
from k6_runtime_receipt import SCHEMA as K6_RUNTIME_SCHEMA, instant
from resource_proof import SERVICES
import series_lease
import verify_run

ROOT = Path(__file__).resolve().parents[2]
SERIES_SCOPE = 'ten-restored-steady-hours'
SERIES_SCHEMA = 'seasonal-steady-series-v1'
PLAN_SCHEMA = 'seasonal-steady-series-plan-v2'
PLAN_FILE = 'steady-series-plan.json'
RUN_SCHEMA = 'seasonal-steady-run-closure-v1'
RUN_ID = re.compile(r'qualify-adr-2gb-guest-cap([23])-(100|125)-[0-9]{8}T[0-9]{6}Z')
WATCHED = ('perf-suite/seasonal', 'perf-suite/k6', 'perf-suite/docker', 'perf-suite/scripts', 'tools/autoloop')
EVALUATOR = 'perf-suite/k6/evaluate_seasonal.py'
LEASE_FILES = tuple(name for resource in series_lease.RESOURCES
                    for name in (series_lease.history_name(resource), series_lease.release_name(resource)))
RAW_FILES = (
    'series-inputs.json', 'app-tree.json', 'final-result.json', 'fixture-restore.json',
    *LEASE_FILES,
    'seasonal-verification.json', 'resource-proof-before.json', 'resource-proof-after.json',
    'foreign-load-start.json', 'foreign-load-end.json',
    'candidate-deployment.json', 'candidate-migration.json', 'candidate-apps.json',
    'guest-attestation-before.json', 'guest-attestation-after.json',
    'oracle-evidence.json', 'load-generator-attestation.json',
    'attribution/attribution-summary.json', 'environment-attestation.json',
    'k6.log', 'k6-summary.json', 'k6-runtime.json', 'container-stats.csv', 'guest-resources.jsonl',
    'resource-proof-after.exit', 'oracle-command.exit', 'oracle-before-command.exit',
    'csv-export-verification.exit', 'csv-export-verification.json',
    'measured-export.csv', 'stock-export.csv', 'stock-export-filters.json',
)
HOUR_NS = 3_600_000_000_000


def require(ok, explanation):
    if not ok:
        raise ValueError(explanation)


def hex_id(value, length=64):
    return isinstance(value, str) and re.fullmatch(f'[a-f0-9]{{{length}}}', value) is not None


def file_path(root, name):
    path = root / name
    require(path.resolve(strict=True) == path and path.is_file(), f'expected regular evidence file {name}')
    return path


def hash_file(path):
    with path.open('rb') as handle:
        before = os.fstat(handle.fileno())
        digest = sha256_stream(handle)
        after = os.fstat(handle.fileno())
    require((before.st_size, before.st_mtime_ns, before.st_ctime_ns)
            == (after.st_size, after.st_mtime_ns, after.st_ctime_ns), 'input changed during hashing')
    return digest


def sha256_stream(handle):
    digest = sha256()
    for block in iter(lambda: handle.read(1 << 20), b''):
        digest.update(block)
    return digest.hexdigest()


def canonical(value):
    return json.dumps(value, allow_nan=False, sort_keys=True, separators=(',', ':')).encode('utf-8')


def unique_fields(pairs):
    record = {}
    for key, value in pairs:
        require(key not in record, 'duplicate JSON field in qualification evidence')
        record[key] = value
    return record


def read_object(path):
    record = json.loads(path.read_bytes(), object_pairs_hook=unique_fields)
    require(isinstance(record, dict), f'expected object in {path.name}')
    canonical(record)
    return record


def sync_directory(path):
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def write_object(path, value):
    data = canonical(value) + b'\n'
    with path.open('xb') as handle:
        handle.write(data)
        handle.flush()
        os.fsync(handle.fileno())
    sync_directory(path.parent)


def git(*args):
    try:
        return subprocess.check_output(['git', '--no-replace-objects', '--no-optional-locks', '-c', 'core.fsmonitor=false', '-C', str(ROOT), *args],
                                       timeout=10, stderr=subprocess.DEVNULL)
    except subprocess.SubprocessError as exc:
        raise ValueError('protected harness Git identity could not be verified') from exc


def harness_identity():
    commit = git('rev-parse', 'HEAD').decode('ascii').strip()
    require(hex_id(commit, 40), 'invalid protected harness commit')
    git('diff', '--quiet', 'HEAD', '--', *WATCHED)
    tracked = git('ls-files', '-z', '--', *WATCHED).decode('utf-8').split('\0')[:-1]
    require(tracked and len(tracked) == len(set(tracked)), 'unexpected protected harness tracked inputs')
    require(not git('ls-files', '--others', '--exclude-standard', '-z', '--',
                    'perf-suite/seasonal', 'perf-suite/k6'), 'untracked files in protected judge and workload paths')
    entries = {name: hash_file(file_path(ROOT, name)) for name in tracked}
    require(entries.get(EVALUATOR) == sha256(git('cat-file', 'blob', f'{commit}:{EVALUATOR}')).hexdigest(),
            'workload evaluator bytes differ from the pinned Git tree')
    return {'commit': commit, 'source_sha256': sha256(canonical(entries)).hexdigest()}


def boot_digest():
    return hash_file(Path('/proc/sys/kernel/random/boot_id'))


def raw_hashes(artifact):
    interruption = artifact / 'lease-renew.failed'
    require(not interruption.exists() and not interruption.is_symlink(), 'lease renewal was not intact')
    return {name: hash_file(file_path(artifact, name)) for name in RAW_FILES}


def read_plan(root, source):
    path = file_path(root, PLAN_FILE)
    plan = read_object(path)
    require(set(plan) == {'schema_version', 'harness_commit', 'candidate_commit_sha', 'rates',
                          'seed_manifest_sha256', 'fixture_manifest_sha256', 'workload_seed'}
            and plan['schema_version'] == PLAN_SCHEMA and plan['harness_commit'] == source['commit']
            and hex_id(plan['candidate_commit_sha'], 40)
            and all(hex_id(plan[key]) for key in ('seed_manifest_sha256', 'fixture_manifest_sha256'))
            and isinstance(plan['workload_seed'], str) and bool(plan['workload_seed']),
            'invalid protected series plan')
    rates = plan['rates']
    require(isinstance(rates, list) and len(rates) == 10 and all(type(rate) is int for rate in rates)
            and Counter(rates) == {100: 5, 125: 5}, 'plan must assign five slots at each frozen rate')
    return plan, hash_file(path)


def reserved_slot(artifact, source, slot):
    plan, plan_sha256 = read_plan(artifact.parent, source)
    match = RUN_ID.fullmatch(artifact.name)
    require(match is not None and type(slot) is int and 1 <= slot <= len(plan['rates'])
            and plan['rates'][slot - 1] == int(match[2]), 'protected run does not match its reserved rate and slot')
    app = read_object(file_path(artifact, 'app-tree.json'))
    require(app.get('app_commit_sha') == plan['candidate_commit_sha'], 'app does not match the planned candidate')
    reservation = {'slot': slot, 'run_id': artifact.name, 'plan_sha256': plan_sha256,
                   **{key: plan[key] for key in ('seed_manifest_sha256', 'fixture_manifest_sha256', 'workload_seed')}}
    directory = artifact.parent / 'steady-series-reservations'
    path = directory / f'{slot:02d}.json'
    return reservation, path


def lease_histories(artifact):
    return {resource: series_lease.read_history(file_path(artifact, series_lease.history_name(resource)), resource)
            for resource in series_lease.RESOURCES}


def lease_acquisitions(histories):
    starts = {resource: history[0] for resource, history in histories.items()}
    require(len({row['owner'] for row in starts.values()}) == 1, 'series leases have different owners')
    return starts


def started_inputs(seed_manifest, boot_sha256, harness, started_ns, reservation, acquisitions):
    seed_sha256 = hash_file(seed_manifest)
    require(seed_sha256 == reservation['seed_manifest_sha256'], 'seed manifest does not match the original series plan')
    return {'harness': harness, 'seed_manifest_sha256': seed_sha256,
            'boot_sha256': boot_sha256, 'started_ns': started_ns, 'reservation': reservation,
            'lease_acquisitions': acquisitions}


def record_inputs(artifact, seed_manifest, fixture_manifest, slot):
    source = harness_identity()
    reservation, path = reserved_slot(artifact, source, slot)
    require(hash_file(fixture_manifest) == reservation['fixture_manifest_sha256'],
            'cold-volume companion does not match the original series plan')
    path.parent.mkdir(mode=0o700, exist_ok=True)
    require(path.parent.resolve(strict=True) == path.parent, 'series reservation directory is redirected')
    inputs = started_inputs(seed_manifest, boot_digest(), source, time.monotonic_ns(), reservation,
                            lease_acquisitions(lease_histories(artifact)))
    # The reserved slot stays consumed even if the workload fails or is interrupted.
    write_object(path, reservation)
    # Persist the directory entries for both the reservation store and the
    # run evidence directory before acknowledging admission to the launcher.
    sync_directory(artifact.parent)
    write_object(artifact / 'series-inputs.json', inputs)


def verify_lease_releases(artifact, histories, measured_window):
    for resource, history in histories.items():
        receipt = read_object(file_path(artifact, series_lease.release_name(resource)))
        series_lease.verify_release(receipt, history, measured_window)


def seal_run(artifact, seed_manifest, slot):
    closed_ns = time.monotonic_ns()
    initial = read_object(file_path(artifact, 'series-inputs.json'))
    source = harness_identity()
    reservation, path = reserved_slot(artifact, source, slot)
    require(read_object(file_path(artifact.parent, path.relative_to(artifact.parent))) == reservation,
            'original protected slot reservation changed')
    histories = lease_histories(artifact)
    current = started_inputs(seed_manifest, boot_digest(), source, initial['started_ns'], reservation,
                             lease_acquisitions(histories))
    require(canonical(initial) == canonical(current), 'protected harness, seed or boot changed during the run')
    result = read_object(file_path(artifact, 'final-result.json'))
    require(result.get('qualified_passed') is True and result.get('exit_code') == 0,
            'single-run verdict did not pass')
    events = verify_run.parse_events(artifact / 'k6.log')
    verify_lease_releases(artifact, histories, measured_hour(events['events']))
    hashes = raw_hashes(artifact)
    write_object(artifact / 'steady-run-closure.json',
                 {'schema_version': RUN_SCHEMA, 'run_id': artifact.name,
                  'closed_ns': closed_ns, 'files': hashes})


def replay_workload(artifact, run_id, source):
    # Compile the verified source bytes directly. An ambient module or bytecode
    # cache must not substitute for the evaluator selected by the series plan.
    path = file_path(ROOT, EVALUATOR)
    data = path.read_bytes()
    require(data == git('cat-file', 'blob', f"{source['commit']}:{EVALUATOR}"),
            'workload evaluator bytes differ from the pinned Git tree')
    judge = ModuleType('_seasonal_series_evaluator')
    judge.__file__ = str(path)
    original_path = sys.path[:]
    sys.path.insert(0, str(path.parent))
    sys.modules[judge.__name__] = judge
    try:
        exec(compile(data, str(path), 'exec'), judge.__dict__)
        verdict, _ = judge.evaluate(SimpleNamespace(
            k6_log=artifact / 'k6.log', k6_summary=artifact / 'k6-summary.json',
            verification=artifact / 'seasonal-verification.json',
            attribution=artifact / 'attribution/attribution-summary.json',
            stats_csv=artifact / 'container-stats.csv', run_label=run_id, cashier_only=False,
        ), shared_hour=True)
    finally:
        sys.path[:] = original_path
        del sys.modules[judge.__name__]
    return verdict == 'GO'


def restore_window(artifact, closure, source):
    inputs = read_object(file_path(artifact, 'series-inputs.json'))
    require(inputs.get('harness') == source and hex_id(inputs.get('seed_manifest_sha256'))
            and hex_id(inputs.get('boot_sha256')), 'run source, seed or guest boot is unbound')
    restore = read_object(file_path(artifact, 'fixture-restore.json'))
    epoch = restore.get('run_epoch') or {}
    require(restore.get('restored_from_immutable_fixture') is True
            and epoch.get('run_id') == artifact.name and hex_id(epoch.get('nonce'), 32)
            and epoch.get('boot_sha256') == inputs['boot_sha256'], 'independent fresh restore epoch is unbound')
    times = (inputs.get('started_ns'), epoch.get('started_ns'), epoch.get('finished_ns'), closure.get('closed_ns'))
    require(all(type(stamp) is int and stamp > 0 for stamp in times) and tuple(sorted(set(times))) == times
            and times[3] - times[2] >= HOUR_NS, 'restore and closed hour are out of order or incomplete')
    return inputs, restore, epoch, times


def service_cohort(proof):
    fields = ('image', 'image_id', 'cgroup_parent', 'memory_limit_bytes', 'cpu_limit', 'cpu_shares',
              'cgroup_memory_max_bytes', 'cgroup_cpu_limit', 'cgroup_cpu_max_text', 'running')
    roster = proof['services']
    require(isinstance(roster, list) and len(roster) == len(SERVICES), 'unexpected service roster for the steady series')
    rows = {row['service']: row for row in roster}
    require(rows.keys() == set(SERVICES) and all(isinstance(row['image'], str) and row['image']
            and row['image_id'].startswith('sha256:') and hex_id(row['image_id'][7:]) for row in rows.values()),
            'protected service image label or immutable image identity missing')
    return rows, canonical({service: {field: row[field] for field in fields} for service, row in rows.items()})


def measured_hour(events):
    measured_start = event_time(events, 'measured_window_start')
    scheduled_start = event_time(events, 'scheduled_load_start')
    measured_end = event_time(events, 'measured_window_end')
    marker = next(row for row in events if row.get('event') == 'scheduled_load_start')
    require(type(marker.get('total_duration_seconds')) is int and marker['total_duration_seconds'] == 3600
            and measured_start <= scheduled_start and measured_end >= scheduled_start + 3600,
            'actual k6 window does not cover the full scheduled hour')
    return measured_start, measured_end


def runtime_cohort(artifact, measured_window, generator_id, rtt):
    runtime = read_object(file_path(artifact, 'k6-runtime.json'))
    fields = ('image_id', 'network_id', 'network_mode', 'target_sha256', 'host_header_sha256')
    require(set(runtime) == {'schema_version', 'run_id', 'container_id', 'daemon_id', 'started_at', 'finished_at', *fields}
            and runtime['schema_version'] == K6_RUNTIME_SCHEMA and runtime['run_id'] == artifact.name
            and runtime['daemon_id'] == generator_id and hex_id(runtime['container_id'])
            and isinstance(runtime['image_id'], str) and runtime['image_id'].startswith('sha256:')
            and hex_id(runtime['image_id'][7:]) and hex_id(runtime['network_id'])
            and isinstance(runtime['network_mode'], str) and runtime['network_mode']
            and hex_id(runtime['target_sha256']) and hex_id(runtime['host_header_sha256']),
            'remote k6 runtime scope is missing or unbound')
    require(instant(runtime['started_at']).timestamp() <= measured_window[0]
            and measured_window[1] <= instant(runtime['finished_at']).timestamp(),
            'actual measured hour is outside the observed remote k6 container lifetime')
    require(type(rtt) in (int, float) and 0 <= rtt < float('inf'), 'effective k6 simulated RTT is missing or invalid')
    return runtime['container_id'], tuple(runtime[name] for name in fields) + (rtt,)


def replay_export(artifact, hashes):
    csv_proof = read_object(file_path(artifact, 'csv-export-verification.json'))
    stock_filters = read_object(file_path(artifact, 'stock-export-filters.json'))
    require(stock_filters.pop('actor_user', None) == csv_proof.get('stock_actor_user')
            and stock_filters == csv_proof.get('filters'), 'stock CSV filters differ from the original comparison')
    stock_path = file_path(artifact, 'stock-export.csv')
    candidate_path = file_path(artifact, 'measured-export.csv')
    try:
        replayed = compare_csv_files(stock_path, candidate_path, stock_filters, PINNED_EXPORT_CURRENCY_PRECISION)
    except (OSError, ValueError, ArithmeticError, csv.Error, sqlite3.Error) as exc:
        raise ValueError('original stock CSV comparator could not replay the retained files') from exc
    require(replayed['passed'] is True and all(replayed[name] == csv_proof.get(name) for name in replayed)
            and replayed['actual_csv']['sha256'] == hashes['measured-export.csv']
            and replayed['expected_csv']['sha256'] == hashes['stock-export.csv'],
            'original stock CSV comparator did not match the raw export on replay')


def checked_run(artifact, entry, source, decide, workload_judge):
    run_id = artifact.name
    rate = int(RUN_ID.fullmatch(run_id)[2])
    seal_path = file_path(artifact, 'steady-run-closure.json')
    require(hex_id(entry['seal_sha256']) and hash_file(seal_path) == entry['seal_sha256'], 'run closure digest changed')
    closure = read_object(seal_path)
    require(set(closure) == {'schema_version', 'run_id', 'closed_ns', 'files'}
            and closure['schema_version'] == RUN_SCHEMA and closure['run_id'] == run_id, 'run closure identity changed')
    require(raw_hashes(artifact) == closure['files'], 'run raw evidence differs from its closure')
    inputs, restore, epoch, times = restore_window(artifact, closure, source)
    reservation, reservation_path = reserved_slot(artifact, source, entry['slot'])
    require(inputs.get('reservation') == reservation
            and read_object(file_path(artifact.parent, reservation_path.relative_to(artifact.parent))) == reservation,
            'run does not bind the original protected slot reservation')
    require(inputs['seed_manifest_sha256'] == reservation['seed_manifest_sha256']
            and restore.get('fixture_manifest_sha256') == reservation['fixture_manifest_sha256'],
            'run did not use the original planned seed and cold-volume companion manifests')
    saved = read_object(file_path(artifact, 'final-result.json'))
    require(saved.get('qualification_scope') == 'single-run' and saved.get('steady_series_passed') is False
            and saved.get('qualified_passed') is True and type(saved.get('workload_exit')) is int
            and saved['workload_exit'] == 0 and saved.get('requested_steady_rate') == rate
            and saved.get('preflight') is False, 'receipt is not a passing full steady run')
    events = verify_run.parse_events(artifact / 'k6.log')
    config = events['config']
    phases = config.get('phases')
    require(sum(item.get('event') == 'config' for item in events['events']) == 1
            and config.get('run_id') == run_id and config.get('steady_target_rate') == rate
            and config.get('regular_vouchers_per_minute') == {100: 88, 125: 110}[rate]
            and config.get('total_duration_seconds') == 3600 and isinstance(phases, list) and len(phases) == 1
            and isinstance(phases[0], dict) and phases[0].get('name') == phases[0].get('phase') == 'baseline'
            and phases[0].get('start_seconds') == 0 and phases[0].get('duration_seconds') == 3600,
            'raw workload is not the exact single-rate hour')
    require(config.get('workload_seed') == reservation['workload_seed'],
            'run did not use the planned workload seed')
    measured_window = measured_hour(events['events'])
    histories = lease_histories(artifact)
    acquisitions = lease_acquisitions(histories)
    require(inputs.get('lease_acquisitions') == acquisitions, 'original lease acquisition changed')
    verify_lease_releases(artifact, histories, measured_window)
    prefix = config.get('run_prefix')
    require(isinstance(prefix, str) and prefix and all(voucher.startswith(prefix) for voucher in events['started'])
            and events['started'].keys() == events['completed'].keys(),
            'voucher identities are not scoped to this workload')
    for event, indexed in (('voucher_start', 'started'), ('voucher_complete', 'completed')):
        require(len(events[indexed]) == rate * 60
                and sum(item.get('event') == event for item in events['events']) == rate * 60,
                'missing or duplicate workload events')

    replay_export(artifact, closure['files'])
    require(workload_judge(artifact, run_id, source), 'original workload evaluator did not pass on replay')
    replayed = decide(artifact, saved['workload_exit'], run_id, 'acceptance', steady_rate=rate)
    require(replayed['qualified_passed'] is True and replayed['exit_code'] == 0, 'original protected judge did not pass on replay')
    app = read_object(file_path(artifact, 'app-tree.json'))
    require(all(app.get(key) == replayed.get(key) for key in ('app_commit_sha', 'app_tree_hash')),
            'actual deployed application differs from the predeclared app tree')
    for key in ('app_commit_sha', 'app_tree_hash', 'fixture_sha256', 'fixture_manifest_sha256'):
        require(saved.get(key) == replayed.get(key) and hex_id(replayed[key], 40 if key.startswith('app_') else 64),
                'saved verdict differs from the replayed protected identity')

    rows, geometry = service_cohort(read_object(file_path(artifact, 'resource-proof-before.json')))
    _, after_geometry = service_cohort(read_object(file_path(artifact, 'resource-proof-after.json')))
    require(after_geometry == geometry, 'service image or resource geometry changed within a run')
    service_ids = tuple(rows[key].get('id') for key in SERVICES)
    require(all(hex_id(value) for value in service_ids) and len(set(service_ids)) == len(SERVICES),
            'fresh protected service generations are missing')
    environment = read_object(file_path(artifact, 'environment-attestation.json'))
    generator = read_object(file_path(artifact, 'load-generator-attestation.json'))
    guest = environment.get('guest_assignment') or {}
    guest_daemon = generator.get('guest_daemon_identity') or {}
    remote_daemon = generator.get('generator_daemon_identity') or {}
    daemon_ids = [guest_daemon.get('daemon_id'), remote_daemon.get('daemon_id')]
    runtime_keys = ('name', 'server_version', 'operating_system', 'kernel_version')
    require(all(isinstance(value, str) and value for value in
                [guest.get('host_identity'), guest.get('vm_identity'), *daemon_ids,
                 *(remote_daemon.get(key) for key in runtime_keys)])
            and daemon_ids[0] != daemon_ids[1], 'guest and generator cohort identity is incomplete')
    generator_id, generator_scope = runtime_cohort(artifact, measured_window, daemon_ids[1],
                                                   config.get('simulated_rtt_ms'))
    daemon_scope = tuple(remote_daemon[key] for key in runtime_keys)
    require(raw_hashes(artifact) == closure['files'] and hash_file(seal_path) == entry['seal_sha256'],
            'sealed raw evidence changed during replay')
    cohort = (RUN_ID.fullmatch(run_id)[1], replayed['app_commit_sha'], replayed['app_tree_hash'],
              replayed['fixture_sha256'], restore.get('fixture_manifest_sha256'), inputs['seed_manifest_sha256'],
              config['workload_seed'], guest['host_identity'], guest['vm_identity'], *daemon_ids, daemon_scope,
              canonical(config.get('actors')), canonical(config.get('report_windows')), geometry, generator_scope)
    return {
        'run_id': run_id, 'rate': rate, 'slot': entry['slot'], 'seal_sha256': entry['seal_sha256'], 'cohort': cohort,
        'ids': (prefix, epoch['nonce'], events['k6_log_sha256'], *service_ids, generator_id),
        'lease_generations': tuple(row['generation'] for row in acquisitions.values()),
        'boot_sha256': inputs['boot_sha256'], 'window': (times[0], times[-1]),
        'measured_window': measured_window, 'samples': replayed['guest_resources'],
    }


def verify_independence(runs):
    require(len({run['cohort'] for run in runs}) == 1, 'runs mix candidate, fixture, seed, profile, guest or generator')
    require(all(len(set(values)) == 10 for values in zip(*(run['ids'] for run in runs), strict=True)),
            'runs reuse a workload, restore epoch or service generation')
    generations = [generation for run in runs for generation in run['ids'][3:]]
    require(len(set(generations)) == len(generations), 'a prior service or generator generation was reused')
    leases = [generation for run in runs for generation in run['lease_generations']]
    require(len(set(leases)) == len(leases), 'an owner lease acquisition was reused')
    measured = sorted(run['measured_window'] for run in runs)
    require(all(right[0] >= left[1] for left, right in zip(measured, measured[1:])), 'measured run windows overlap')
    for boot in {run['boot_sha256'] for run in runs}:
        windows = sorted(run['window'] for run in runs if run['boot_sha256'] == boot)
        require(all(right[0] >= left[1] for left, right in zip(windows, windows[1:])), 'restored run windows overlap')


def replay_series(manifest_path, decide, *, workload_judge=replay_workload):
    manifest_path = manifest_path.absolute()
    require(manifest_path.resolve(strict=True) == manifest_path and manifest_path.is_file(), 'invalid series manifest path')
    manifest = read_object(manifest_path)
    require(set(manifest) == {'schema_version', 'harness_commit', 'plan_sha256', 'runs'} and manifest['schema_version'] == SERIES_SCHEMA,
            'invalid series manifest schema')
    proposed = manifest['runs']
    require(isinstance(proposed, list) and len(proposed) == 10, 'exactly ten restored hours are required')
    require(all(isinstance(row, dict) and set(row) == {'run_id', 'seal_sha256', 'slot'}
                and type(row['slot']) is int
                and isinstance(row['run_id'], str) and RUN_ID.fullmatch(row['run_id'])
                and hex_id(row['seal_sha256']) for row in proposed),
            'manifest must refer to unambiguous named runs beside itself')
    require(len({row['run_id'] for row in proposed}) == len({row['seal_sha256'] for row in proposed}) == 10,
            'manifest repeats a run or closure')
    require(Counter(int(RUN_ID.fullmatch(row['run_id'])[2]) for row in proposed) == {100: 5, 125: 5},
            'exactly five hours at each of 100 and 125 vouchers/min are required')
    require({row['slot'] for row in proposed} == set(range(1, 11)), 'manifest must cover each original slot exactly once')
    source = harness_identity()
    _, plan_sha256 = read_plan(manifest_path.parent, source)
    require(manifest['plan_sha256'] == plan_sha256, 'predeclared plan digest changed')
    require(source['commit'] == manifest['harness_commit'], 'manifest does not select this protected harness commit')
    runs = []
    for entry in proposed:
        artifact = manifest_path.parent / entry['run_id']
        require(artifact.resolve(strict=True) == artifact and artifact.is_dir(), 'run evidence directory is missing or redirected')
        runs.append(checked_run(artifact, entry, source, decide, workload_judge))
    verify_independence(runs)
    require(harness_identity() == source and read_plan(manifest_path.parent, source)[1] == plan_sha256,
            'protected harness or plan changed during series replay')
    return {
        'qualification_scope': SERIES_SCOPE, 'steady_series_passed': True, 'full_campaign_qualified': False,
        'counts_by_rate': {100: 5, 125: 5},
        'harness': source, 'plan_sha256': plan_sha256, 'app_commit_sha': runs[0]['cohort'][1], 'app_tree_hash': runs[0]['cohort'][2],
        'fixture_sha256': runs[0]['cohort'][3],
        'runs': [{key: run[key] for key in ('run_id', 'rate', 'slot', 'seal_sha256', 'samples')} for run in runs],
        'other_qualification_gates': ['separate overload and recovery', 'resource reduction against the immutable baseline'],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('phase', choices=('record-inputs', 'seal-run'))
    parser.add_argument('artifact', type=Path)
    parser.add_argument('seed_manifest', type=Path)
    parser.add_argument('fixture_manifest', type=Path)
    parser.add_argument('slot', type=int)
    args = parser.parse_args()
    try:
        artifact = args.artifact.absolute()
        require(artifact.resolve(strict=True) == artifact and artifact.is_dir(), 'invalid run evidence directory')
        if args.phase == 'record-inputs':
            record_inputs(artifact, args.seed_manifest, args.fixture_manifest, args.slot)
        else:
            seal_run(artifact, args.seed_manifest, args.slot)
    except (OSError, ValueError, KeyError, TypeError, AttributeError) as exc:
        parser.exit(7, str(exc) + '\n')


if __name__ == '__main__':
    main()
