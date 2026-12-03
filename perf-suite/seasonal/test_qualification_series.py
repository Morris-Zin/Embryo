"""Exercise the series composition with native-producer-shaped offline evidence."""

from contextlib import redirect_stdout
from datetime import datetime, timedelta, timezone
from hashlib import sha256
import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from qualification_decision import PINNED_ACCEPTANCE_FIXTURE_SHA256, decide, main
import qualification_series as series
import test_qualify

SOURCE = {'commit': 'a' * 40, 'source_sha256': 'b' * 64}
CANDIDATE = 'a' * 40
RATES = [100, 125] * 5
SEED_CONTENT = b'{"offline_native_fixture":true}\n'
SEED_SHA256 = sha256(SEED_CONTENT).hexdigest()
COMPANION_CONTENT = b'{"offline_cold_companion":true}\n'
COMPANION_SHA256 = sha256(COMPANION_CONTENT).hexdigest()


def write(path, value):
    path.write_text(json.dumps(value) + '\n', encoding='utf-8')


def read(path):
    return json.loads(path.read_bytes())


def update(path, **changes):
    write(path, {**read(path), **changes})


def hex_hash(raw):
    return sha256(raw.encode()).hexdigest()


def make_arm(root, slot, rate, *, reused_db=None):
    start_time = datetime(2026, 11, 29, tzinfo=timezone.utc) + timedelta(hours=slot * 2)
    run_id = f"qualify-adr-2gb-guest-cap2-{rate}-{start_time.strftime('%Y%m%dT%H%M%SZ')}"
    artifact = root / run_id
    artifact.mkdir()
    test_qualify.QualifyEntryPointTests().write_decision_artifact(artifact)
    write(artifact / 'app-tree.json', {'app_commit_sha': CANDIDATE, 'app_tree_hash': 'b' * 40})
    reservation, path = series.reserved_slot(artifact, SOURCE, slot)
    path.parent.mkdir(exist_ok=True)
    write(path, reservation)
    base = slot * 2 * series.HOUR_NS
    write(artifact / 'series-inputs.json', {'harness': SOURCE, 'seed_manifest_sha256': SEED_SHA256,
                                          'boot_sha256': 'd' * 64, 'started_ns': base,
                                          'reservation': reservation})
    update(artifact / 'fixture-restore.json', restored_from_immutable_fixture=True,
           fixture_manifest_sha256=COMPANION_SHA256,
           run_epoch={'run_id': run_id, 'nonce': f'{slot:032x}', 'boot_sha256': 'd' * 64,
                      'started_ns': base + 1, 'finished_ns': base + 2})
    update(artifact / 'candidate-deployment.json',
           posting_mode={'background_sale_min_lines': 0, 'khitmee_background_sales': 0})
    update(artifact / 'oracle-evidence.json', run_id=run_id, order_scope='source-ledger-matched',
           app_commit_sha=CANDIDATE, fixture_sha256=PINNED_ACCEPTANCE_FIXTURE_SHA256)
    for phase in ('before', 'after'):
        proof_path = artifact / f'resource-proof-{phase}.json'
        proof = read(proof_path)
        for row in proof['services']:
            service = row['service']
            row['id'] = hex_hash(f'{slot}/{service}') if service != 'db' or reused_db is None else reused_db
            row['image'] = f'test/{service}:frozen'
            row['image_id'] = 'sha256:' + hex_hash(service)
        write(proof_path, proof)
    update(artifact / 'environment-attestation.json',
           guest_assignment={'host_identity': 'approved-guest-host', 'vm_identity': 'approved-vm'})
    update(artifact / 'load-generator-attestation.json', guest_daemon_identity={'daemon_id': 'guest-daemon'})
    for name in series.RELEASE_FILES:
        write(artifact / name, {'released': True})
    for name in ('oracle-before-command.exit', 'csv-export-verification.exit'):
        (artifact / name).write_text('0\n')
    (artifact / 'container-stats.csv').write_text('offline stats fixture\n')

    prefix = f'K6S-{run_id}-'
    config = {'run_id': run_id, 'run_prefix': prefix, 'profile': 'acceptance', 'managers_enabled': True,
              'export_enabled': True, 'steady_target_rate': rate, 'total_duration_seconds': 3600,
              'regular_vouchers_per_minute': {100: 88, 125: 110}[rate], 'background_sale_min_lines': 0,
              'preauthenticated_actors': False, 'manager_target_override': False,
              'phases': [{'name': 'baseline', 'phase': 'baseline', 'start_seconds': 0, 'duration_seconds': 3600,
                          'steady_schedule': {'total': rate * 60}}]}
    counts = {name: count * rate // 100 for name, count in
              zip(('sale', 'transfer', 'purchase_receipt', 'purchase_invoice'), (4800, 600, 300, 300), strict=True)}
    measured = start_time.isoformat()
    measured_end = (start_time + timedelta(hours=1)).isoformat()
    filters = {'company': 'Test Company', 'group_by': 'Invoice', 'from_date': '2025-11-27', 'to_date': '2026-11-26'}
    actor = 'export@example.invalid'
    export = {'export_cycle': f'job-{slot}', 'actor_user': actor, 'company': filters['company'],
              'window_scope': 'full_year', 'window_from_date': filters['from_date'],
              'window_to_date': filters['to_date']}
    csv_bytes = b'Invoice,Value\nSI-0001,1.000\nTotal,1.000\n'
    csv_digest = sha256(csv_bytes).hexdigest()
    for name in ('stock-export.csv', 'measured-export.csv'):
        (artifact / name).write_bytes(csv_bytes)
    write(artifact / 'stock-export-filters.json', {**filters, 'actor_user': actor})
    csv_identity = {'sha256': csv_digest, 'bytes': len(csv_bytes), 'data_rows': 2}
    write(artifact / 'csv-export-verification.json', {
        'schema_version': 'original-export-csv-verification-v1', 'passed': True, 'header_exact': True,
        'row_count_exact': True, 'stock_actor_user': actor, 'expected_csv': csv_identity, 'actual_csv': csv_identity,
        'logical_comparison': {'passed': True, 'currency_precision': 3}, 'filters': filters,
    })
    events = [{'event': 'config', 'config': config},
              {'event': 'scheduled_load_start', 'at': measured},
              {'event': 'measured_window_start', 'at': measured},
              dict(export, event='export_start', at=(start_time + timedelta(seconds=1)).isoformat()),
              dict(export, event='export_complete', at=(start_time + timedelta(minutes=40)).isoformat(),
                   cold_enqueue=True, sha256=csv_digest, body_bytes=len(csv_bytes), row_count=2),
              {'event': 'measured_window_end', 'at': measured_end}]
    for mode, count in counts.items():
        for ordinal in range(count):
            events.extend({'event': kind, 'client_voucher_id': f'{prefix}{mode}-{ordinal}', 'type': mode}
                          for kind in ('voucher_start', 'voucher_complete'))
    with (artifact / 'k6.log').open('w', encoding='utf-8') as log:
        for event in events:
            log.write('KHITMEE_SEASONAL_EVENT ' + json.dumps(event) + '\n')
    k6_digest = series.hash_file(artifact / 'k6.log')
    update(artifact / 'attribution/attribution-summary.json', run_id=run_id, k6_log_sha256=k6_digest,
           request_id_prefix=f'{run_id}-vu', http_429_count=0)
    update(artifact / 'seasonal-verification.json', verifier='independent-direct-mariadb-readonly', defects=[],
           run_id=run_id, run_prefix=prefix, k6_log_sha256=k6_digest, started=rate * 60, completed=rate * 60,
           by_type={kind: {'started': count, 'found': count, 'confirmed': count, 'missing': 0, 'duplicates': 0,
                           'unknown': 0} for kind, count in counts.items()})
    with (artifact / 'guest-resources.jsonl').open('w', encoding='utf-8') as handle:
        for seconds in range(0, 3601, 5):
            write_row = {'at': start_time.timestamp() + seconds, 'cpu_usec': seconds * 500_000,
                         'memory_bytes': 1024**3, 'swap_bytes': 0, 'oom': 0, 'oom_kill': 0}
            handle.write(json.dumps(write_row) + '\n')
    result = decide(artifact, 0, run_id, 'acceptance', steady_rate=rate)
    if not result['qualified_passed']:
        raise AssertionError(result['qualification_evidence_problems'])
    write(artifact / 'final-result.json', result)
    return seal(artifact, slot, base + series.HOUR_NS + 3)


def seal(artifact, slot, closed_ns):
    path = artifact / 'steady-run-closure.json'
    write(path, {'schema_version': series.RUN_SCHEMA, 'run_id': artifact.name,
                 'closed_ns': closed_ns, 'files': series.raw_hashes(artifact)})
    return {'run_id': artifact.name, 'seal_sha256': series.hash_file(path), 'slot': slot}


class SeriesReceiptTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        storage = tempfile.TemporaryDirectory()
        cls.addClassCleanup(storage.cleanup)
        cls.root = Path(storage.name)
        cls.planfile = cls.root / series.PLAN_FILE
        cls.seed = cls.root / 'seed_manifest.json'
        cls.seed.write_bytes(SEED_CONTENT)
        cls.companion = cls.root / 'fixture.manifest.json'
        cls.companion.write_bytes(COMPANION_CONTENT)
        write(cls.planfile, {'schema_version': series.PLAN_SCHEMA, 'harness_commit': SOURCE['commit'],
                             'candidate_commit_sha': CANDIDATE, 'rates': RATES,
                             'seed_manifest_sha256': SEED_SHA256, 'fixture_manifest_sha256': COMPANION_SHA256})
        cls.entries = [make_arm(cls.root, slot, rate) for slot, rate in enumerate(RATES, 1)]
        cls.manifest = cls.root / 'manifest.json'

    def setUp(self):
        self.write_manifest(self.entries)

    def write_manifest(self, entries):
        write(self.manifest, {'schema_version': series.SERIES_SCHEMA, 'harness_commit': SOURCE['commit'],
                              'plan_sha256': series.hash_file(self.planfile), 'runs': entries})

    def replay(self, *, judge=lambda *_: True):
        with patch.object(series, 'harness_identity', return_value=SOURCE):
            return series.replay_series(self.manifest, decide, workload_judge=judge)

    def test_ten_raw_receipts_replay_original_database_and_guest_judge(self):
        result = self.replay()
        self.assertTrue(result['steady_series_passed'])
        self.assertFalse(result['full_campaign_qualified'])
        self.assertEqual(result['counts_by_rate'], {100: 5, 125: 5})

    def test_rejects_missing_relabelled_and_duplicate_slots_before_any_workload_replay(self):
        cases = ((self.entries[:-1], 'exactly ten'), (self.entries[:-1] + self.entries[:1], 'repeats a run'),
                 (self.entries[:-1] + [{**self.entries[-1], 'slot': 1}], 'each original slot'),
                 (self.entries[:-1] + [{**self.entries[-1], 'run_id': '../other'}], 'unambiguous'))
        for entries, reason in cases:
            with self.subTest(reason=reason):
                self.write_manifest(entries)
                with self.assertRaisesRegex(ValueError, reason):
                    self.replay(judge=lambda *_: self.fail('should refuse before replaying workload'))

    def test_predeclared_slot_is_single_use_even_when_the_original_did_not_pass(self):
        artifact = self.root / self.entries[0]['run_id']
        receipt = self.root / 'steady-series-reservations/01.json'
        before = receipt.read_bytes()
        with patch.object(series, 'harness_identity', return_value=SOURCE):
            with self.assertRaises(FileExistsError):
                series.record_inputs(artifact, self.seed, self.companion, 1)
        self.assertEqual(before, receipt.read_bytes())

    def test_unsealed_corruption_and_rehashed_false_release_are_refused(self):
        entry = self.entries[0]
        root = self.root / entry['run_id']
        lease = root / series.RELEASE_FILES[0]
        close = root / 'steady-run-closure.json'
        original_lease, original_close = lease.read_bytes(), close.read_bytes()
        try:
            write(lease, {'released': 1})
            with self.assertRaisesRegex(ValueError, 'raw evidence differs'):
                self.replay()
            changed = seal(root, entry['slot'], read(close)['closed_ns'])
            self.write_manifest([changed, *self.entries[1:]])
            with self.assertRaisesRegex(ValueError, 'lease release was not affirmed'):
                self.replay()
        finally:
            lease.write_bytes(original_lease)
            close.write_bytes(original_close)

    def test_rejects_workload_gate_failure_independent_of_saved_success(self):
        with self.assertRaisesRegex(ValueError, 'original workload evaluator'):
            self.replay(judge=series.replay_workload)

    def test_rejects_image_change_even_with_self_consistent_new_raw_digests(self):
        entry = self.entries[0]
        root = self.root / entry['run_id']
        paths = [root / name for name in ('resource-proof-before.json', 'resource-proof-after.json', 'steady-run-closure.json')]
        original = [path.read_bytes() for path in paths]
        try:
            for path in paths[:2]:
                proof = read(path)
                proof['services'][0]['image_id'] = 'sha256:' + '1' * 64
                write(path, proof)
            changed = seal(root, entry['slot'], read(paths[-1])['closed_ns'])
            self.write_manifest([changed, *self.entries[1:]])
            with self.assertRaisesRegex(ValueError, 'runs mix'):
                self.replay()
        finally:
            for path, data in zip(paths, original, strict=True):
                path.write_bytes(data)

    def test_refuses_an_hour_claim_from_a_15_minute_or_mixed_phase_log(self):
        entry = self.entries[1]
        root = self.root / entry['run_id']
        log = root / 'k6.log'
        close = root / 'steady-run-closure.json'
        original_log, original_close = log.read_bytes(), close.read_bytes()
        first, _, other_lines = original_log.partition(b'\n')
        prefix, _, data = first.partition(b'{')
        try:
            for extra_phase in (False, True):
                config = json.loads(b'{' + data)
                if extra_phase:
                    config['config']['phases'].append({'phase': 'margin', 'duration_seconds': 900})
                else:
                    config['config']['phases'][0]['duration_seconds'] = 900
                log.write_bytes(prefix + json.dumps(config).encode() + b'\n' + other_lines)
                changed = seal(root, entry['slot'], read(close)['closed_ns'])
                self.write_manifest([self.entries[0], changed, *self.entries[2:]])
                with self.assertRaisesRegex(ValueError, 'not the exact single-rate hour'):
                    self.replay()
        finally:
            log.write_bytes(original_log)
            close.write_bytes(original_close)

    def test_single_run_cli_keeps_legacy_go_and_exit_without_series_credit(self):
        entry = self.entries[0]
        artifact = self.root / entry['run_id']
        path = artifact / 'final-result.json'
        saved = path.read_bytes()
        output = io.StringIO()
        try:
            with redirect_stdout(output):
                status = main(['--artifact-dir', str(artifact), '--run-id', artifact.name,
                               '--workload-exit', '0', '--seasonal-profile', 'acceptance', '--steady-rate', '100'])
            self.assertEqual(status, 0)
            self.assertIn('FINAL GO workload=GO qualified=GO', output.getvalue())
            self.assertIn('scope=single-run steady-series=NOT-EVALUATED', output.getvalue())
            self.assertFalse(read(path)['steady_series_passed'])
        finally:
            path.write_bytes(saved)

    def test_malformed_sealed_artifact_refuses_through_public_cli(self):
        entry = self.entries[0]
        root = self.root / entry['run_id']
        csv = root / 'csv-export-verification.json'
        close = root / 'steady-run-closure.json'
        original_csv, original_close = csv.read_bytes(), close.read_bytes()
        try:
            update(csv, actual_csv=[])
            changed = seal(root, entry['slot'], read(close)['closed_ns'])
            self.write_manifest([changed, *self.entries[1:]])
            output = io.StringIO()
            with patch.object(series, 'harness_identity', return_value=SOURCE), redirect_stdout(output):
                status = main(['--series-manifest', str(self.manifest)])
            result = json.loads(output.getvalue())
            self.assertEqual(status, 7)
            self.assertFalse(result['steady_series_passed'])
            self.assertFalse(result['full_campaign_qualified'])
        finally:
            csv.write_bytes(original_csv)
            close.write_bytes(original_close)

    def test_refuses_nonindependent_restore_even_if_run_and_log_names_differ(self):
        runs = [{'cohort': ('same',), 'ids': (f'run-{n}', f'nonce-{n}', f'log-{n}', f'backend-{n}', 'same-db'),
                 'window': (n * 20, n * 20 + 15), 'boot_sha256': 'same-boot',
                 'measured_window': (n * 20, n * 20 + 15)} for n in range(10)]
        with self.assertRaisesRegex(ValueError, 'reuse'):
            series.verify_independence(runs)


if __name__ == '__main__':
    unittest.main()
