import argparse
import json
import os
import subprocess
from concurrent.futures import ThreadPoolExecutor

from bench import HERE, LANES, docker

BASE = HERE.parent / "docker"
VOLUMES = ("perf-db-data", "perf-sites")


def copy_volume(source, target):
    docker("volume", "inspect", source)
    if target in docker("volume", "ls", "-q").splitlines():
        raise RuntimeError(f"Refusing to overwrite {target}")
    for container in docker("ps", "-q", "--filter", f"volume={source}").splitlines():
        mounts = json.loads(docker("inspect", "-f", "{{json .Mounts}}", container))
        if any(m.get("Name") == source and m["RW"] for m in mounts):
            raise RuntimeError(f"{source} is writable in {container}")
    docker("volume", "create", target)
    docker(
        "run",
        "--rm",
        "-v",
        f"{source}:/source:ro",
        "-v",
        f"{target}:/target",
        "python:3.12-slim",
        "cp",
        "-a",
        "/source/.",
        "/target/",
    )


def compose(project, profile):
    return [
        "docker",
        "compose",
        "-p",
        project,
        "--env-file",
        str(BASE / ".env"),
        "-f",
        str(BASE / "compose.base.yaml"),
        "-f",
        str(BASE / f"profile-{profile}.yaml"),
    ]


def freeze():
    apps = docker(
        "exec",
        "khitmee-perf-backend-1",
        "bench",
        "--site",
        "bench-loadtest.localhost",
        "list-apps",
    )
    if "khitmee_ops" not in apps:
        raise RuntimeError("Install khitmee_ops before cloning")
    subprocess.run([*compose("khitmee-perf", "4gb"), "stop", "-t", "15"], check=True)
    for volume in VOLUMES:
        copy_volume(volume, "reliability-edge-template-" + volume)


def backend_command():
    return [
        "env/bin/gunicorn",
        "--chdir=sites",
        "--bind=0.0.0.0:8000",
        "--workers=6",
        "--threads=2",
        "--timeout=180",
        "--keep-alive=65",
        "frappe.app:application",
    ]


def start(pair, extra_services=None):
    lane, arm = pair
    name = f"reliability-{arm}-{lane}"
    port = 18100 + lane * 3
    stock = arm == "stock"
    env = dict(
        os.environ,
        PERF_HTTP_PORT=str(port + stock),
        PERF_EDGE_PORT=str(port + 2),
        KHITMEE_DB_POOL_MAX="10",
    )
    services = {}
    if not stock:
        for svc in (
            "backend",
            "db",
            "frontend",
            "configurator",
            "redis-queue",
            "redis-cache",
            "queue",
            "khitmee-scheduler",
            "khitmee-edge",
        ):
            services[svc] = {"cgroup_parent": "system.slice", "mem_limit": "0"}
        services["db"]["command"] = [
            "--socket=/run/mysqld/mysqld.sock",
            "--character-set-server=utf8mb4",
            "--collation-server=utf8mb4_unicode_ci",
            "--skip-character-set-client-handshake",
            "--innodb-snapshot-isolation=OFF",
            "--max-connections=100",
            "--innodb-buffer-pool-size=1G",
        ]
    services.setdefault("backend", {}).update(
        mem_limit="0", command=backend_command()
    )
    volumes = {"perf-redis-queue-data": {"name": name + "-queue"}}
    for volume in VOLUMES:
        target = name + "-" + volume
        copy_volume(f"reliability-{arm}-template-{volume}", target)
        volumes[volume] = {"name": target, "external": True}
    if extra_services:
        for service, values in extra_services.items():
            services.setdefault(service, {}).update(values)
    overlay = json.dumps({"services": services, "volumes": volumes})
    subprocess.run(
        [*compose(name, "4gb" if stock else "2gb-radical"), "-f", "-", "up", "-d"],
        input=overlay,
        env=env,
        text=True,
        check=True,
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--freeze", action="store_true")
    parser.add_argument("lanes", type=int, nargs="*")
    args = parser.parse_args()
    if not args.lanes and not args.freeze:
        parser.error("choose --freeze or supply lane numbers")
    if len(set(args.lanes)) != len(args.lanes) or any(
        lane not in LANES for lane in args.lanes
    ):
        parser.error("supply unique lanes from 1 to 15")
    if args.freeze:
        freeze()
    with ThreadPoolExecutor(4) as pool:
        list(
            pool.map(
                start, [(lane, arm) for lane in args.lanes for arm in ("edge", "stock")]
            )
        )
