#!/usr/bin/env python3
"""Verify and record effective Docker CPU/memory limits for the isolated seasonal stack."""
import argparse
import json
from pathlib import Path
import subprocess
import sys

PROJECT = "khitmee-perf"
FROZEN_RUNTIME_PROFILE = "adr-2gb-guest"
GUEST_MEMORY_MIB = 2048
MIB = 1024**2
SERVICES = ("db", "backend", "cashier", "queue", "scheduler", "redis-cache", "redis-queue", "websocket", "frontend", "configurator")
# The ADR 0004 guest profile allocates per-service memory safety ceilings
# totaling 1728 MiB for the nine long-running workload containers, leaving at
# least 256 MiB of the 2 GiB guest for the kernel, runtime, page cache and the
# short-lived configurator. Child CPU quota is intentionally unlimited; the
# parent slice is the authoritative two-CPU boundary and child cpu_shares are
# only relative weights.
WORKLOAD_MEMORY_BUDGET_MIB = 1728
GIB = 1024 ** 3
EXPECTED_MEMORY_MIB = {
    "configurator": 64,
    "db": 544,
    "backend": 224,
    "cashier": 416,
    "queue": 256,
    "scheduler": 96,
    "redis-cache": 64,
    "redis-queue": 32,
    "websocket": 72,
    "frontend": 24,
}
EXPECTED_CPU_SHARES = {
    "configurator": 1024,
    "db": 4050,
    "backend": 1024,
    "cashier": 4050,
    "queue": 416,
    "scheduler": 212,
    "redis-cache": 1703,
    "redis-queue": 1284,
    "websocket": 311,
    "frontend": 1024,
}
EXPECTED_CGROUP_PARENT = "khitmeeperf.slice"
PROFILE_MEMORY_OVERRIDES = {
    FROZEN_RUNTIME_PROFILE: {},
    "adr0009-control": {"sale-posting": 256},
    "adr0009-write-admission": {
        "backend": 208, "cashier": 240, "scheduler": 88, "frontend": 16,
        "sale-posting": 192, "counter-read": 224,
    },
}
PROFILE_WORKLOAD_BUDGET_MIB = {
    FROZEN_RUNTIME_PROFILE: WORKLOAD_MEMORY_BUDGET_MIB,
    "adr0009-control": 1984,
    "adr0009-write-admission": 1936,
}


def docker_json(args):
    result = subprocess.run(["docker", *args], text=True, capture_output=True)
    if result.returncode:
        raise RuntimeError("docker " + args[0] + " failed: " + (result.stderr or result.stdout)[:240])
    return json.loads(result.stdout)


def inspect_containers():
    ids = subprocess.run(
        ["docker", "ps", "-aq", "--filter", "label=com.docker.compose.project=" + PROJECT],
        text=True, capture_output=True,
    )
    if ids.returncode:
        raise RuntimeError("cannot list khitmee-perf containers")
    items = []
    for container_id in filter(None, ids.stdout.splitlines()):
        data = docker_json(["inspect", container_id])
        if isinstance(data, list):
            items.extend(data)
        else:
            items.append(data)
    return items




def cgroup_limits(info):
    """Read the kernel-enforced cgroup v2 memory/CPU limits for a running container."""
    state = info.get("State") or {}
    pid = int(state.get("Pid") or 0)
    if not state.get("Running") or pid <= 0:
        return {"cgroup_memory_max_bytes": None, "cgroup_cpu_limit": None, "cgroup_cpu_max_text": "", "cgroup_path": ""}
    try:
        relative = ""
        with open(f"/proc/{pid}/cgroup", encoding="utf-8") as handle:
            for line in handle:
                parts = line.strip().split(":", 2)
                if len(parts) == 3 and parts[0] == "0":
                    relative = parts[2]
                    break
        if not relative:
            return {"cgroup_memory_max_bytes": None, "cgroup_cpu_limit": None, "cgroup_cpu_max_text": "", "cgroup_path": ""}
        root = Path("/sys/fs/cgroup" + relative)
        memory_text = (root / "memory.max").read_text(encoding="utf-8").strip()
        cpu_text = (root / "cpu.max").read_text(encoding="utf-8").strip().split()
        memory = None if memory_text == "max" else int(memory_text)
        cpu = None
        if len(cpu_text) >= 2 and cpu_text[0] != "max":
            cpu = int(cpu_text[0]) / int(cpu_text[1])
        return {"cgroup_memory_max_bytes": memory, "cgroup_cpu_limit": cpu, "cgroup_cpu_max_text": " ".join(cpu_text), "cgroup_path": str(root)}
    except (OSError, ValueError, IndexError):
        return {"cgroup_memory_max_bytes": None, "cgroup_cpu_limit": None, "cgroup_cpu_max_text": "", "cgroup_path": ""}


def frozen_envelope_matches(artifact):
    """Verify ADR 0004 from the measured profile, roster and limits."""
    if not isinstance(artifact, dict):
        return False
    rows = artifact.get("services")
    limits = {service: limit * MIB for service, limit in EXPECTED_MEMORY_MIB.items()}
    if not isinstance(rows, list) or len(rows) != len(limits):
        return False
    if not all(
        isinstance(row, dict)
        and isinstance(row.get("service"), str)
        and type(row.get("memory_limit_bytes")) is int
        and row.get("running") is (row["service"] != "configurator")
        and row.get("cgroup_parent") == EXPECTED_CGROUP_PARENT
        and row.get("cpu_shares") == EXPECTED_CPU_SHARES.get(row["service"])
        and row.get("cpu_limit") == 0
        and (
            not row["running"]
            or (
                row.get("cgroup_memory_max_bytes") == row["memory_limit_bytes"]
                and str(row.get("cgroup_cpu_max_text") or "").split()[:1] == ["max"]
            )
        )
        for row in rows
    ):
        return False
    return (
        artifact.get("runtime_profile") == FROZEN_RUNTIME_PROFILE
        and artifact.get("workload_memory_budget_mib") == WORKLOAD_MEMORY_BUDGET_MIB
        and artifact.get("workload_memory_limit_total_bytes") == WORKLOAD_MEMORY_BUDGET_MIB * MIB
        and artifact.get("memory_limit_total_bytes") == sum(limits.values())
        and artifact.get("os_headroom_mib") == GUEST_MEMORY_MIB - WORKLOAD_MEMORY_BUDGET_MIB
        and {row["service"]: row["memory_limit_bytes"] for row in rows} == limits
    )


def proof(runtime_profile=FROZEN_RUNTIME_PROFILE):
    containers = inspect_containers()
    expected_memory_mib = EXPECTED_MEMORY_MIB | PROFILE_MEMORY_OVERRIDES[runtime_profile]
    expected_cpu_shares = EXPECTED_CPU_SHARES | {"sale-posting": 1024, "counter-read": 1024}
    running_services = set(expected_memory_mib) - {"configurator"}
    rows = []
    problems = []
    by_service = {}
    for info in containers:
        service = ((info.get("Config") or {}).get("Labels") or {}).get("com.docker.compose.service")
        by_service.setdefault(service, []).append(info)
        if (info.get("State") or {}).get("Running") and service not in running_services:
            name = (info.get("Name") or info.get("Id") or "unknown").lstrip("/")
            problems.append(f"unexpected running project service {service or '<unlabeled>'}: {name}")
    memory_total = 0
    workload_memory_total = 0
    cpu_total = 0.0
    for service in expected_memory_mib:
        matches = by_service.get(service, ())
        if not matches:
            problems.append("missing container for service " + service)
            continue
        active = [item for item in matches if (item.get("State") or {}).get("Running")]
        if len(active) > 1:
            names = sorted((item.get("Name") or item.get("Id") or "unknown").lstrip("/") for item in active)
            problems.append(f"multiple running containers for service {service}: {', '.join(names)}")
        # Compose retains stopped containers. The newest copy must still be the
        # one measured, so a failed replacement cannot disappear from the proof.
        info = sorted(matches, key=lambda item: item.get("Created") or "")[-1]
        host = info.get("HostConfig") or {}
        state = info.get("State") or {}
        memory = int(host.get("Memory") or 0)
        nano = int(host.get("NanoCpus") or 0)
        cpus = nano / 1e9
        restart_count = None
        restart_evidence_ok = "RestartCount" in info
        if restart_evidence_ok:
            try:
                restart_count = int(info.get("RestartCount"))
            except (TypeError, ValueError):
                restart_evidence_ok = False
        row = {
            "service": service,
            "container": info.get("Name", "").lstrip("/"),
            "id": info.get("Id") or "",
            "running": bool(state.get("Running")),
            "started_at": state.get("StartedAt") or "",
            "pid": int(state.get("Pid") or 0),
            "memory_limit_bytes": memory,
            "cpu_limit": cpus,
            "cpu_shares": int(host.get("CpuShares") or 0),
            "cgroup_parent": host.get("CgroupParent") or "",
            "restart_count": restart_count,
            "restart_evidence_ok": restart_evidence_ok,
            "oom_killed": bool(state.get("OOMKilled")),
            "image": (info.get("Config") or {}).get("Image"),
            "image_id": info.get("Image") or "",
        }
        row.update(cgroup_limits(info))
        rows.append(row)
        if service in running_services and not row["running"]:
            problems.append(service + " is not running")
        if not restart_evidence_ok:
            problems.append(service + " is missing top-level Docker RestartCount evidence")
        if memory <= 0:
            problems.append(service + " has no memory limit")
        expected_memory = expected_memory_mib[service] * MIB
        if memory != expected_memory:
            problems.append(service + f" memory limit is {memory}, expected ADR guest safety ceiling {expected_memory}")
        if nano != 0:
            problems.append(service + " has a child CPU quota; ADR guest children must rely on the parent quota")
        if row["cgroup_parent"] != EXPECTED_CGROUP_PARENT:
            problems.append(service + " is not a child of " + EXPECTED_CGROUP_PARENT)
        if row["cpu_shares"] != expected_cpu_shares[service]:
            problems.append(service + f" cpu shares are {row['cpu_shares']}, expected {expected_cpu_shares[service]}")
        if service in running_services and row["running"]:
            if row.get("cgroup_memory_max_bytes") != memory:
                problems.append(service + " cgroup memory.max does not match the configured memory limit")
            if not str(row.get("cgroup_cpu_max_text") or "").split()[:1] == ["max"]:
                problems.append(service + " child cgroup cpu.max is not unlimited inside the parent slice")
        memory_total += memory
        if service in running_services:
            workload_memory_total += memory
        cpu_total += cpus
    measurement_problems = list(problems)
    budget_problems = []
    budget_mib = PROFILE_WORKLOAD_BUDGET_MIB[runtime_profile]
    workload_budget_bytes = budget_mib * MIB
    if workload_memory_total > workload_budget_bytes:
        budget_problems.append(
            f"long-running container memory limits total {workload_memory_total} bytes, "
            f"above the {budget_mib} MiB workload budget for {runtime_profile}"
        )
    return {
        "passed": not measurement_problems and not budget_problems,
        "measurement_passed": not measurement_problems,
        "within_budget": not budget_problems,
        "project": PROJECT,
        "runtime_profile": runtime_profile,
        "memory_limit_total_bytes": memory_total,
        "memory_limit_total_mib": memory_total / MIB,
        "workload_memory_limit_total_bytes": workload_memory_total,
        "workload_memory_limit_total_mib": workload_memory_total / MIB,
        "workload_memory_budget_mib": budget_mib,
        "os_headroom_mib": GUEST_MEMORY_MIB - budget_mib,
        "cpu_limit_total": cpu_total,
        "services": rows,
        "measurement_problems": measurement_problems,
        "budget_problems": budget_problems,
        "problems": measurement_problems + budget_problems,
    }


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", required=True)
    parser.add_argument("--runtime-profile", choices=PROFILE_MEMORY_OVERRIDES, default=FROZEN_RUNTIME_PROFILE)
    args = parser.parse_args(argv)
    try:
        result = proof(args.runtime_profile)
    except Exception as exc:
        result = {"passed": False, "problems": [str(exc)], "project": PROJECT}
    Path(args.output).write_text(json.dumps(result, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    print(json.dumps(result, indent=2, sort_keys=True))
    return 0 if result.get("passed") else 1


if __name__ == "__main__":
    sys.exit(main())
