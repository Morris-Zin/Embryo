"""Save the exact CSV downloaded during the steady qualification workload."""

import argparse
import hashlib
from pathlib import Path
import re
import subprocess
import sys
from tempfile import NamedTemporaryFile
from uuid import UUID

from verify_run import DockerComposeDb, parse_events, sql_string


def capture_export(db, k6_log, output):
    completions = [
        event for event in parse_events(k6_log)["events"]
        if event.get("event") == "export_complete"
    ]
    if len(completions) != 1 or completions[0].get("cold_enqueue") is not True:
        raise ValueError("expected one completed cold export")
    complete = completions[0]
    name = complete["export_log_name"]
    expected_sha = complete["sha256"]
    expected_size = complete["body_bytes"]
    if not re.fullmatch(r"[0-9a-f]{64}", expected_sha) or type(expected_size) is not int or expected_size <= 0:
        raise ValueError("measured export digest or size is invalid")

    rows = db.query(
        "SELECT export_uuid FROM `tabKhitmee Profit Export Log` "
        f"WHERE name = {sql_string(name)} AND status = 'Completed' AND artifact_published = 1"
    )
    if len(rows) != 1:
        raise ValueError("measured export does not identify one published artifact")
    export_uuid = UUID(rows[0][0])
    remote = f"/home/frappe/frappe-bench/sites/{db.site_name}/private/khitmee_profit_exports/{export_uuid}.csv"
    pending = None
    try:
        with NamedTemporaryFile(dir=output.parent, delete=False) as target:
            pending = Path(target.name)
            command = db.compose_base() + ["exec", "-T", "backend", "cat", remote]
            subprocess.run(command, stdout=target, check=True, timeout=180)
        digest = hashlib.sha256()
        with pending.open("rb") as handle:
            for chunk in iter(lambda: handle.read(1024 * 1024), b""):
                digest.update(chunk)
        if pending.stat().st_size != expected_size or digest.hexdigest() != expected_sha:
            raise ValueError("published CSV differs from the measured download")
        pending.replace(output)
    finally:
        if pending is not None:
            pending.unlink(missing_ok=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--docker-dir", type=Path, required=True)
    parser.add_argument("--site", required=True)
    parser.add_argument("--k6-log", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]*", args.site):
        parser.error("invalid site name")
    try:
        capture_export(DockerComposeDb(args.docker_dir, site_name=args.site), args.k6_log, args.output)
    except (OSError, subprocess.SubprocessError, RuntimeError, ValueError, TypeError, KeyError) as exc:
        print(f"Unable to capture measured CSV: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
