import argparse
import json
import subprocess
import time

from bench import LANE, Log, check, docker, percentiles, rows
from lanes import compose
from load import run, verify_guest

SAMPLE = """
SELECT thread_id, event_id, timer_start, timer_end,
       IF(event_name='statement/sql/commit','commit','lock')
FROM performance_schema.events_statements_history_long
WHERE (sql_text LIKE 'SELECT `current` FROM `tabSeries` WHERE `name` = ''ACC-SINV-%FOR UPDATE%'
    OR event_name='statement/sql/commit')
ORDER BY thread_id,event_id
"""


def toggle(enabled):
    command = compose("khitmee-perf", "2gb-radical")
    overlay = {}
    if enabled:
        args = json.loads(
            docker("inspect", "-f", "{{json .Config.Cmd}}", "khitmee-perf-db-1")
        )
        args.remove("--performance-schema=OFF")
        args.extend(
            [
                "--performance-schema=ON",
                "--performance-schema-consumer-events-statements-current=ON",
                "--performance-schema-consumer-events-statements-history-long=ON",
                "--performance-schema-events-statements-history-long-size=24000",
                "--performance-schema-max-sql-text-length=192",
            ]
        )
        overlay = {"services": {"db": {"command": args}}}
    subprocess.run(
        [*command, "-f", "-", "up", "-d", "--no-deps", "--wait", "db"],
        input=json.dumps(overlay),
        text=True,
        check=True,
    )
    for _ in range(60):
        if rows("edge", "SELECT @@performance_schema") == [[str(int(enabled))]]:
            return
        time.sleep(1)
    raise TimeoutError("database instrumentation")


def measure(log, events, expected):
    pending = {}
    intervals = []
    for (thread, event), (start, end, kind) in sorted(events.items()):
        if kind == "lock":
            if thread in pending:
                raise ValueError("lock without a transaction boundary")
            pending[thread] = (event, int(start), int(end))
        elif thread in pending:
            lock, begin, acquired = pending.pop(thread)
            intervals.append(
                {
                    "thread": thread,
                    "lock_event": lock,
                    "commit_event": event,
                    "locking_read_ms": (acquired - begin) / 1e9,
                    "read_end_to_commit_end_ms": (int(end) - acquired) / 1e9,
                    "read_start_to_commit_end_ms": (int(end) - begin) / 1e9,
                }
            )
    log.save("intervals", intervals)
    if len(intervals) != expected or pending:
        raise ValueError(
            f"captured {len(intervals)} of {expected} locks with {len(pending)} pending"
        )
    summary = {
        key: percentiles([r[key] for r in intervals])
        for key in intervals[0]
        if key.endswith("_ms")
    }
    log.save("summary", summary)
    return int(summary["read_start_to_commit_end_ms"]["p95"] > 750)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(
        description="Restarts only the disposable guest database for diagnostic timing"
    )
    parser.add_argument("output")
    parser.add_argument("seed", type=int)
    parser.set_defaults(
        users=20, count=100, rates=[100, 100, 100], single=False, reports=False
    )
    args = parser.parse_args()
    if LANE:
        parser.error("guest only")
    check("edge")
    verify_guest()
    log = Log(args.output)
    args.output = log.root / "load"
    try:
        toggle(True)
        events = {}

        def capture():
            for thread, event, start, end, kind in rows("edge", SAMPLE):
                events[int(thread), int(event)] = (start, end, kind)

        status = run(args, after_wave=capture)
        raise SystemExit(
            max(status, measure(log, events, args.count * len(args.rates)))
        )
    finally:
        toggle(False)
        verify_guest()
