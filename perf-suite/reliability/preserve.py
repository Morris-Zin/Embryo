import argparse
import gzip
import hashlib
import json
import os
import shutil
import subprocess

from bench import KEY, LANE, PROJECTS, check


def save(arm, folder):
    project, _ = PROJECTS[arm]
    database = check(arm)
    target = folder / f"{arm}.sql.gz"
    args = [
        "docker",
        "exec",
        f"{project}-db-1",
        "sh",
        "-c",
        'MYSQL_PWD="$MYSQL_ROOT_PASSWORD" exec mariadb-dump --single-transaction --quick --skip-lock-tables -uroot "$1"',
        "dump",
        database,
    ]
    with (
        gzip.open(target, "xb", compresslevel=2) as out,
        subprocess.Popen(args, stdout=subprocess.PIPE) as process,
    ):
        shutil.copyfileobj(process.stdout, out)
        if process.wait():
            raise RuntimeError(f"Incomplete snapshot of {project}")
    with target.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(
        description="Archive idle test databases locally with private permissions"
    )
    parser.add_argument("label")
    args = parser.parse_args()
    if not args.label.isalnum():
        parser.error("alphanumeric label required")
    os.umask(0o077)
    folder = KEY.parent / "snapshots" / f"{args.label}-{LANE}"
    folder.mkdir(parents=True, exist_ok=False)
    manifest = {arm: save(arm, folder) for arm in PROJECTS}
    (folder / "sha256.json").write_text(json.dumps(manifest, indent=2))
