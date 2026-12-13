#!/usr/bin/env python3
import argparse
import json
import pathlib
import subprocess
import time
import urllib.request
from datetime import UTC, datetime

STATUS_VARIABLES = [
    "Com_commit", "Com_rollback", "Connections", "Innodb_buffer_pool_read_requests",
    "Innodb_buffer_pool_reads", "Innodb_buffer_pool_pages_dirty", "Innodb_buffer_pool_pages_free",
    "Innodb_buffer_pool_pages_total", "Innodb_data_fsyncs", "Innodb_data_pending_fsyncs",
    "Innodb_log_waits", "Innodb_log_write_requests", "Innodb_log_writes",
    "Innodb_os_log_fsyncs", "Innodb_os_log_written", "Innodb_row_lock_current_waits",
    "Innodb_row_lock_time", "Innodb_row_lock_time_avg", "Innodb_row_lock_time_max",
    "Innodb_row_lock_waits", "Innodb_rows_inserted", "Innodb_rows_read", "Innodb_rows_updated",
    "Innodb_deadlocks", "Queries", "Questions", "Threads_connected", "Threads_running",
]


def utcnow():
    return datetime.now(UTC).isoformat().replace("+00:00", "Z")


def read_db_password(docker_dir):
    try:
        for line in (pathlib.Path(docker_dir) / ".env").read_text().splitlines():
            if line.startswith("DB_PASSWORD="):
                return line.split("=", 1)[1]
    except Exception:
        pass
    return ""


def mysql_rows(project, password, sql, timeout=4):
    cmd = [
        "docker", "exec", "-e", f"MYSQL_PWD={password}", f"{project}-db-1",
        "mariadb", "-uroot", "-N", "-B", "-e", sql,
    ]
    try:
        result = subprocess.run(cmd, text=True, capture_output=True, timeout=timeout, check=False)
    except Exception as exc:
        return {"ok": False, "error": str(exc), "rows": []}
    if result.returncode != 0:
        return {"ok": False, "error": result.stderr.strip(), "rows": []}
    rows = [line.split("\t") for line in result.stdout.splitlines() if line.strip()]
    return {"ok": True, "rows": rows}


def status_snapshot(project, password):
    quoted = ",".join(f"'{value}'" for value in STATUS_VARIABLES)
    result = mysql_rows(project, password, f"SHOW GLOBAL STATUS WHERE Variable_name IN ({quoted})")
    values = {}
    for row in result["rows"]:
        if len(row) >= 2:
            try:
                values[row[0]] = float(row[1])
            except ValueError:
                values[row[0]] = row[1]
    return {**{k: v for k, v in result.items() if k != "rows"}, "values": values}


def lock_snapshot(project, password):
    sql = (
        "SELECT COALESCE(lock_table,''),COALESCE(lock_index,''),COALESCE(lock_type,''),"
        "COALESCE(lock_mode,''),COALESCE(lock_data,''),COUNT(*) "
        "FROM information_schema.INNODB_LOCKS "
        "GROUP BY lock_table,lock_index,lock_type,lock_mode,lock_data "
        "ORDER BY COUNT(*) DESC LIMIT 12"
    )
    result = mysql_rows(project, password, sql)
    rows = []
    for row in result.get("rows", []):
        if len(row) >= 6:
            rows.append({
                "table": row[0], "index": row[1], "type": row[2], "mode": row[3],
                "data": row[4], "count": int(float(row[5])),
            })
    waits = mysql_rows(project, password, "SELECT COUNT(*) FROM information_schema.INNODB_LOCK_WAITS")
    trx = mysql_rows(project, password, "SELECT COUNT(*),SUM(CASE WHEN trx_state='LOCK WAIT' THEN 1 ELSE 0 END) FROM information_schema.INNODB_TRX")
    trx_counts = {"total": None, "lock_wait": None}
    if trx.get("rows") and len(trx["rows"][0]) >= 2:
        try:
            trx_counts = {"total": int(trx["rows"][0][0]), "lock_wait": int(trx["rows"][0][1] or 0)}
        except (TypeError, ValueError):
            pass
    return {
        "groups_ok": result.get("ok"), "groups_error": result.get("error", ""), "groups": rows,
        "waiting_lock_pairs": int(waits["rows"][0][0]) if waits.get("rows") else None,
        "trx": trx_counts,
    }


def trx_snapshot(project, password):
    sql = (
        "SELECT COALESCE(t.trx_id,''),COALESCE(t.trx_state,''),COALESCE(t.trx_wait_started,''),"
        "COALESCE(t.trx_rows_locked,0),COALESCE(t.trx_rows_modified,0),COALESCE(t.trx_query,''),"
        "COALESCE(t.trx_started,''),COALESCE(t.trx_mysql_thread_id,0),"
        "COALESCE(p.host,''),COALESCE(p.db,''),COALESCE(p.command,''),"
        "TIMESTAMPDIFF(MICROSECOND,t.trx_started,NOW(6))/1000000 "
        "FROM information_schema.INNODB_TRX t "
        "LEFT JOIN information_schema.PROCESSLIST p ON p.id=t.trx_mysql_thread_id "
        "ORDER BY t.trx_started LIMIT 32"
    )
    result = mysql_rows(project, password, sql)
    rows = []
    for row in result.get("rows", []):
        if len(row) >= 12:
            query = " ".join((row[5] or "").split())[:1200]
            rows.append({
                "trx_id": row[0], "state": row[1], "wait_started": row[2],
                "rows_locked": int(float(row[3] or 0)), "rows_modified": int(float(row[4] or 0)),
                "query": query, "trx_started": row[6], "thread_id": row[7],
                "host": row[8], "db": row[9], "command": row[10],
                "trx_age_seconds": float(row[11] or 0),
            })
    waits_sql = (
        "SELECT COALESCE(w.requesting_trx_id,''),COALESCE(w.blocking_trx_id,''),"
        "COALESCE(req.trx_query,''),COALESCE(block.trx_query,''),"
        "COALESCE(reqlock.lock_table,''),COALESCE(reqlock.lock_index,''),"
        "COALESCE(reqlock.lock_mode,''),COALESCE(reqlock.lock_data,''),"
        "COALESCE(reqp.host,''),COALESCE(blockp.host,'') "
        "FROM information_schema.INNODB_LOCK_WAITS w "
        "LEFT JOIN information_schema.INNODB_LOCKS reqlock ON reqlock.lock_id=w.requested_lock_id "
        "LEFT JOIN information_schema.INNODB_TRX req ON req.trx_id=w.requesting_trx_id "
        "LEFT JOIN information_schema.INNODB_TRX block ON block.trx_id=w.blocking_trx_id "
        "LEFT JOIN information_schema.PROCESSLIST reqp ON reqp.id=req.trx_mysql_thread_id "
        "LEFT JOIN information_schema.PROCESSLIST blockp ON blockp.id=block.trx_mysql_thread_id "
        "LIMIT 12"
    )
    waits = mysql_rows(project, password, waits_sql)
    wait_rows = []
    for row in waits.get("rows", []):
        if len(row) >= 4:
            wait_rows.append({
                "requesting_trx": row[0], "blocking_trx": row[1],
                "requesting_query": " ".join((row[2] or "").split())[:1200],
                "blocking_query": " ".join((row[3] or "").split())[:1200],
                "lock_table": row[4] if len(row) > 4 else "",
                "lock_index": row[5] if len(row) > 5 else "",
                "lock_mode": row[6] if len(row) > 6 else "",
                "lock_data": row[7] if len(row) > 7 else "",
                "requesting_host": row[8] if len(row) > 8 else "",
                "blocking_host": row[9] if len(row) > 9 else "",
            })
    return {
        "ok": result.get("ok") and waits.get("ok"),
        "error": ";".join(x for x in (result.get("error", ""), waits.get("error", "")) if x),
        "transactions": rows,
        "waits": wait_rows,
    }


def wait_event_snapshot(project, password):
    sql = (
        "SELECT EVENT_NAME,COUNT_STAR,SUM_TIMER_WAIT,AVG_TIMER_WAIT,MAX_TIMER_WAIT "
        "FROM performance_schema.events_waits_summary_global_by_event_name "
        "WHERE EVENT_NAME LIKE 'wait/io/file/innodb/%' "
        "OR EVENT_NAME LIKE 'wait/io/file/sql/binlog%' "
        "OR EVENT_NAME LIKE 'wait/synch/%innodb%' "
        "ORDER BY EVENT_NAME"
    )
    result = mysql_rows(project, password, sql)
    rows = []
    for row in result.get("rows", []):
        if len(row) >= 5:
            try:
                rows.append({
                    "event": row[0], "count": int(row[1]), "sum_wait_ps": int(float(row[2])),
                    "avg_wait_ps": int(float(row[3])), "max_wait_ps": int(float(row[4])),
                })
            except (TypeError, ValueError):
                pass
    return {**{k: v for k, v in result.items() if k != "rows"}, "events": rows}


def edge_metrics(url):
    try:
        with urllib.request.urlopen(url, timeout=2) as response:
            return {"ok": True, "values": json.loads(response.read().decode("utf-8"))}
    except Exception as exc:
        return {"ok": False, "error": str(exc), "values": {}}


def proc_stat():
    rows = {}
    try:
        for line in pathlib.Path("/proc/stat").read_text().splitlines():
            if not line.startswith("cpu"):
                continue
            parts = line.split()
            values = [int(v) for v in parts[1:11]]
            while len(values) < 10:
                values.append(0)
            rows[parts[0]] = {
                "user": values[0], "nice": values[1], "system": values[2], "idle": values[3],
                "iowait": values[4], "irq": values[5], "softirq": values[6], "steal": values[7],
                "guest": values[8], "guest_nice": values[9],
            }
    except Exception:
        pass
    return rows


def pressure(path):
    try:
        return pathlib.Path(path).read_text().strip().splitlines()
    except Exception:
        return []


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--output", required=True)
    parser.add_argument("--docker-dir", required=True)
    parser.add_argument("--compose-project", required=True)
    parser.add_argument("--edge-url", required=True)
    parser.add_argument("--interval", type=float, default=2.0)
    args = parser.parse_args()
    password = read_db_password(args.docker_dir)
    output = pathlib.Path(args.output)
    output.parent.mkdir(parents=True, exist_ok=True)
    next_at = time.monotonic()
    with output.open("w", encoding="utf-8") as handle:
        while True:
            row = {
                "at": utcnow(),
                "edge": edge_metrics(args.edge_url),
                "db_status": status_snapshot(args.compose_project, password),
                "db_locks": lock_snapshot(args.compose_project, password),
                "db_trx": trx_snapshot(args.compose_project, password),
                "db_wait_events": wait_event_snapshot(args.compose_project, password),
                "proc_stat": proc_stat(),
                "cpu_pressure": pressure("/proc/pressure/cpu"),
                "io_pressure": pressure("/proc/pressure/io"),
            }
            handle.write(json.dumps(row, sort_keys=True, separators=(",", ":")) + "\n")
            handle.flush()
            next_at += args.interval
            delay = next_at - time.monotonic()
            if delay < -args.interval:
                next_at = time.monotonic() + args.interval
                delay = args.interval
            time.sleep(max(0.05, delay))


if __name__ == "__main__":
    main()
