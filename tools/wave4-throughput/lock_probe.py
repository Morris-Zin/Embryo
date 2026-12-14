import json
import pathlib
import subprocess
import sys
import time

out = pathlib.Path(sys.argv[1])
project = sys.argv[2] if len(sys.argv) > 2 else 'khitmee-w4-throughput'
docker_dir = pathlib.Path(sys.argv[3]) if len(sys.argv) > 3 else pathlib.Path('/srv/khitmee-w4-throughput/docker')
password = ''
for line in (docker_dir / '.env').read_text().splitlines():
    if line.startswith('DB_PASSWORD='):
        password = line.split('=', 1)[1]
sql = """
SELECT COALESCE(w.requesting_trx_id,''),COALESCE(w.blocking_trx_id,''),
COALESCE(req.trx_query,''),COALESCE(block.trx_query,''),
COALESCE(reqlock.lock_table,''),COALESCE(reqlock.lock_index,''),COALESCE(reqlock.lock_mode,''),COALESCE(reqlock.lock_data,''),
COALESCE(reqp.host,''),COALESCE(blockp.host,'')
FROM information_schema.INNODB_LOCK_WAITS w
LEFT JOIN information_schema.INNODB_LOCKS reqlock ON reqlock.lock_id=w.requested_lock_id
LEFT JOIN information_schema.INNODB_TRX req ON req.trx_id=w.requesting_trx_id
LEFT JOIN information_schema.INNODB_TRX block ON block.trx_id=w.blocking_trx_id
LEFT JOIN information_schema.PROCESSLIST reqp ON reqp.id=req.trx_mysql_thread_id
LEFT JOIN information_schema.PROCESSLIST blockp ON blockp.id=block.trx_mysql_thread_id
"""
cmd = [
    'docker','exec','-e',f'MYSQL_PWD={password}',f'{project}-db-1',
    'mariadb','-uroot','-N','-B','-e',sql,
]
out.parent.mkdir(parents=True, exist_ok=True)
with out.open('w') as handle:
    while True:
        now = time.time()
        rec = {'ts': now, 'rows': []}
        try:
            result = subprocess.run(cmd, check=False, text=True, capture_output=True, timeout=1.5)
            rec['rc'] = result.returncode
            if result.stderr.strip():
                rec['error'] = result.stderr.strip()[:300]
            for line in result.stdout.splitlines():
                parts = line.split('\t')
                if len(parts) >= 10:
                    rec['rows'].append({
                        'requesting_trx': parts[0], 'blocking_trx': parts[1],
                        'requesting_query': ' '.join(parts[2].split())[:500],
                        'blocking_query': ' '.join(parts[3].split())[:500],
                        'lock_table': parts[4], 'lock_index': parts[5], 'lock_mode': parts[6], 'lock_data': parts[7],
                        'requesting_host': parts[8], 'blocking_host': parts[9],
                    })
        except Exception as exc:
            rec['error'] = str(exc)
        handle.write(json.dumps(rec, separators=(',', ':')) + '\n')
        handle.flush()
        elapsed = time.time() - now
        time.sleep(max(0.02, 0.2 - elapsed))
