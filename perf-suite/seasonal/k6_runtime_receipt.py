"""Project only the scope of the exact stopped remote k6 container."""

import argparse
from datetime import datetime
from hashlib import sha256
import json
import re
import sys


SCHEMA = 'seasonal-k6-runtime-v1'


def need(ok):
    if not ok:
        raise ValueError('unbound remote k6 container scope')


def hex_id(value):
    return isinstance(value, str) and re.fullmatch('[a-f0-9]{64}', value) is not None


def instant(value):
    need(isinstance(value, str))
    value = datetime.fromisoformat(value.replace('Z', '+00:00'))
    need(value.tzinfo is not None)
    return value


def project(inspect, run_id, container_id, daemon_id, network_id, network_name):
    need(isinstance(inspect, list) and len(inspect) == 1
         and hex_id(container_id) and hex_id(network_id) and network_name and daemon_id and run_id)
    data = inspect[0]
    state, config = data['State'], data['Config']
    image_id, network_mode = data['Image'], data['HostConfig']['NetworkMode']
    need(data['Id'] == container_id and isinstance(image_id, str)
         and image_id.startswith('sha256:') and hex_id(image_id[7:])
         and network_mode in {network_name, network_id}
         and state['Running'] is False and state['Status'] == 'exited'
         and type(state['ExitCode']) is int and state['ExitCode'] == 0
         and instant(state['StartedAt']) < instant(state['FinishedAt']))
    networks = ((data.get('NetworkSettings') or {}).get('Networks') or {})
    endpoint = (networks.get(network_name) or {}).get('NetworkID')
    if endpoint:
        need(endpoint == network_id)
    selected = {}
    for line in config['Env']:
        key, separator, value = line.partition('=')
        if key in {'RUN_ID', 'TARGET_URL', 'HOST_HEADER'}:
            need(separator and key not in selected)
            selected[key] = value
    need(selected['RUN_ID'] == run_id and selected['TARGET_URL'].startswith(('http://', 'https://'))
         and selected['HOST_HEADER'])
    return {
        'schema_version': SCHEMA, 'run_id': run_id, 'container_id': container_id, 'image_id': image_id,
        'daemon_id': daemon_id, 'network_id': network_id, 'network_mode': network_mode,
        'target_sha256': sha256(selected['TARGET_URL'].encode('utf-8')).hexdigest(),
        'host_header_sha256': sha256(selected['HOST_HEADER'].encode('utf-8')).hexdigest(),
        'started_at': state['StartedAt'], 'finished_at': state['FinishedAt'],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('run_id')
    parser.add_argument('container_id')
    parser.add_argument('daemon_id')
    parser.add_argument('network_id')
    parser.add_argument('network_name')
    args = parser.parse_args()
    try:
        result = project(json.load(sys.stdin), args.run_id, args.container_id, args.daemon_id, args.network_id, args.network_name)
    except (OSError, ValueError, KeyError, TypeError, AttributeError):
        # docker inspect also includes credentials in Config.Env. Never print
        # the input, an exception containing values, or a traceback.
        parser.exit(7, 'Remote k6 scope could not be verified\n')
    print(json.dumps(result, sort_keys=True))


if __name__ == '__main__':
    main()
