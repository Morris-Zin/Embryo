"""Retain token-free acquisition and renewal observations for series replay."""

import argparse
from hashlib import sha256
import json
from math import isfinite
import os
from pathlib import Path
import re
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / 'tools'))
from autoloop.leases import json_file_bytes, lease_generation, resource_key_hash, resource_lease_key


RESOURCES = ('khitmee-perf', 'host-timing')
TIMES = ('acquired_at', 'renewed_at', 'expires_at')
IDENTITY = ('resource_key', 'owner', 'generation', 'holder_evidence', 'acquired_at')
OBSERVATION_FIELDS = {*IDENTITY, *TIMES, 'lease_sha256'}
RELEASE_FIELDS = {*OBSERVATION_FIELDS, 'schema_version', 'released', 'validated_at', 'released_at'}


def history_name(resource):
    return f'lease-{resource}-history.jsonl'


def release_name(resource):
    return f'lease-{resource}-release.json'


def require(ok):
    if not ok:
        raise ValueError('owner lease release or renewal history is invalid')


def finite_clock(value):
    return type(value) is float and isfinite(value)


def read_history(path, resource):
    def unique(pairs):
        row = dict(pairs)
        require(len(row) == len(pairs))
        return row

    rows = [json.loads(line, object_pairs_hook=unique) for line in path.read_bytes().splitlines()]
    require(bool(rows))
    for row in rows:
        require(isinstance(row, dict) and row.keys() == OBSERVATION_FIELDS
                and row['resource_key'] == resource_lease_key(resource)
                and isinstance(row['owner'], str) and row['owner']
                and all(isinstance(row[field], str) and re.fullmatch(r'[a-f0-9]{64}', row[field])
                        for field in ('generation', 'lease_sha256'))
                and row['holder_evidence'] == 'token-only'
                and all(finite_clock(row[field]) for field in TIMES)
                and 0 < row['acquired_at'] <= row['renewed_at'] < row['expires_at'])
    first = rows[0]
    require(first['acquired_at'] == first['renewed_at'])
    for previous, current in zip(rows, rows[1:]):
        require(all(current[field] == first[field] for field in IDENTITY)
                and previous['renewed_at'] < current['renewed_at'] < previous['expires_at']
                and current['expires_at'] > previous['expires_at'])
    return rows


def verify_release(receipt, history, measured_window):
    first, last = history[0], history[-1]
    require(receipt.keys() == RELEASE_FIELDS
            and receipt['schema_version'] == 'autoloop-lease-release-v1'
            and receipt['released'] is True
            and all(finite_clock(receipt[field]) for field in (*TIMES, 'validated_at', 'released_at'))
            and all(receipt[field] == last[field] for field in OBSERVATION_FIELDS)
            and last['renewed_at'] <= receipt['validated_at'] <= receipt['released_at'] < last['expires_at']
            and first['acquired_at'] <= measured_window[0] <= measured_window[1] <= receipt['validated_at'])


def append_observation(path, resource, lease, *, acquisition):
    key = resource_lease_key(resource)
    require(lease['resource'] == resource and lease['resource_hash'] == resource_key_hash(key)
            and lease['pid'] is None and lease['process_start_ns'] is None)
    generation = lease_generation(lease)
    observation = {'resource_key': key, 'owner': lease['owner'], 'generation': generation,
                   'holder_evidence': 'token-only', 'lease_sha256': sha256(json_file_bytes(lease)).hexdigest(),
                   **{field: lease[field] for field in TIMES}}
    with path.open('xb' if acquisition else 'ab') as handle:
        handle.write(json.dumps(observation, allow_nan=False, sort_keys=True).encode('utf-8') + b'\n')
        handle.flush()
        os.fsync(handle.fileno())
    return generation


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('phase', choices=('acquire', 'renew'))
    parser.add_argument('resource', choices=RESOURCES)
    parser.add_argument('artifact', type=Path)
    args = parser.parse_args()
    try:
        lease = json.load(sys.stdin)
        acquisition = args.phase == 'acquire'
        generation = append_observation(args.artifact / history_name(args.resource), args.resource, lease,
                                        acquisition=acquisition)
        if acquisition:
            print(generation)
    except (OSError, ValueError, KeyError, TypeError, AttributeError):
        parser.exit(7, 'could not retain the owner lease observation\n')


if __name__ == '__main__':
    main()
