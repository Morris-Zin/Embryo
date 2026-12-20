import argparse
import http.client
import json
import subprocess
import time
from concurrent.futures import ThreadPoolExecutor

import lanes
from bench import LANES, docker
from employees import SITE

VOLUMES = ("perf-db-data", "perf-sites")
READY_TIMEOUT = 120


def volume_exists(name):
    return name in docker("volume", "ls", "-q").splitlines()


def remove_volume(name, missing_ok=True):
    if not volume_exists(name):
        if missing_ok:
            return
        raise RuntimeError(f"missing volume {name}")
    docker("volume", "rm", name)


def containers(project):
    return docker("ps", "-aq", "--filter", f"label=com.docker.compose.project={project}").splitlines()


def lane_volume_overlay(project):
    volumes = {"perf-redis-queue-data": {"name": project + "-queue"}}
    for suffix in VOLUMES:
        volumes[suffix] = {"name": f"{project}-{suffix}", "external": True}
    return json.dumps({"volumes": volumes})


def down(project, profile):
    if project not in {f"reliability-{arm}-{lane}" for lane in LANES for arm in ("edge", "stock")}:
        raise ValueError(f"not a disposable reliability project: {project}")
    subprocess.run(
        [*lanes.compose(project, profile), "-f", "-", "down", "-v", "--remove-orphans", "-t", "15"],
        input=lane_volume_overlay(project),
        text=True,
        check=True,
        stdout=subprocess.DEVNULL,
    )
    if containers(project):
        raise RuntimeError(f"containers remain for {project}")


def wait_http_ready(port, timeout=READY_TIMEOUT):
    deadline = time.monotonic() + timeout
    last_error = "timeout"
    while time.monotonic() < deadline:
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
        try:
            conn.request("GET", "/api/method/ping", headers={"Host": SITE})
            response = conn.getresponse()
            response.read()
            if response.status == 200:
                return
            last_error = f"HTTP {response.status}"
        except OSError as exc:
            last_error = str(exc)
        finally:
            conn.close()
        time.sleep(0.5)
    raise RuntimeError(f"frontend on port {port} not ready within {timeout}s ({last_error})")


def wait_pair_ready(lane, timeout=READY_TIMEOUT):
    base = 18100 + lane * 3
    with ThreadPoolExecutor(2) as pool:
        list(pool.map(lambda port: wait_http_ready(port, timeout=timeout), (base, base + 1)))


def clear_pair(lane):
    if lane not in LANES:
        raise ValueError("supply a lane from 1 to 15")
    projects = {arm: f"reliability-{arm}-{lane}" for arm in ("edge", "stock")}
    for arm, project in projects.items():
        down(project, "2gb-radical" if arm == "edge" else "4gb")
    for arm, project in projects.items():
        for suffix in VOLUMES:
            remove_volume(f"{project}-{suffix}")
        remove_volume(f"{project}-queue")
        remove_volume(f"{project}_perf-db-sock")
        remove_volume(f"{project}_perf-edge-sock")
    return projects


def reset_pair(lane):
    clear_pair(lane)
    started = time.time()
    with ThreadPoolExecutor(2) as pool:
        list(pool.map(lanes.start, [(lane, "edge"), (lane, "stock")]))
    wait_pair_ready(lane)
    return time.time() - started


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("lane", type=int)
    args = parser.parse_args()
    elapsed = reset_pair(args.lane)
    print(f"lane {args.lane} reset in {elapsed:.1f}s")
