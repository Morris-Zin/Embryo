"""Attribute process-tree resources at two existing workload barriers."""

import argparse
import json
import os
import re
import time
from collections import defaultdict
from dataclasses import dataclass
from pathlib import Path

SCHEMA = "khitmee.process-role-resources/v1"
MEMORY_FIELDS = ("Pss", "Pss_Anon", "Private_Dirty")


@dataclass(frozen=True)
class Process:
    pid: int
    parent: int
    start_ticks: int
    self_user: int
    self_system: int
    waited_user: int
    waited_system: int

    @property
    def identity(self):
        return f"{self.pid}:{self.start_ticks}"


def parse_stat(pid, text):
    begin = text.index("(")
    end = text.rindex(")")
    fields = text[end + 2 :].split()
    if end <= begin or int(text[:begin]) != pid or len(fields) <= 19:
        raise ValueError("invalid process stat identity")
    # Field numbers in proc_pid_stat(5) include the two fields before `state`.
    parent, user, system, waited_user, waited_system, start = (
        int(fields[index]) for index in (1, 11, 12, 13, 14, 19)
    )
    if min(parent, user, system, waited_user, waited_system, start) < 0:
        raise ValueError("negative process accounting counter")
    return Process(pid, parent, start, user, system, waited_user, waited_system)


def read_processes(proc):
    processes = {}
    for entry in proc.iterdir():
        if not entry.name.isascii() or not entry.name.isdigit():
            continue
        pid = int(entry.name)
        try:
            processes[pid] = parse_stat(
                pid, (entry / "stat").read_text(errors="replace")
            )
        except (FileNotFoundError, ProcessLookupError):
            continue
    return processes


def role_members(processes, roots):
    by_parent = defaultdict(list)
    for proc in processes.values():
        by_parent[proc.parent].append(proc.pid)
    visited = set()
    members = {}
    for role, root in roots.items():
        if root not in processes:
            raise ValueError(f"missing {role} root PID in this process namespace")
        pending = [root]
        role_membership = []
        while pending:
            pid = pending.pop()
            if pid in visited:
                raise ValueError("overlapping role roots or cyclic process tree")
            visited.add(pid)
            role_membership.append(processes[pid])
            pending.extend(by_parent[pid])
        members[role] = role_membership
    return members


def read_memory(path):
    try:
        rows = path.read_text().splitlines()
    except OSError:
        return {}
    fields = {}
    for row in rows:
        key, _, data = row.partition(":")
        parts = data.split()
        if (
            key in MEMORY_FIELDS
            and len(parts) == 2
            and parts[1] == "kB"
            and parts[0].isdigit()
        ):
            fields[key] = int(parts[0])
    return fields


def membership_ids(members):
    return {
        role: sorted(p.identity for p in processes)
        for role, processes in members.items()
    }


def role_summary(root, processes, memories):
    memory = {}
    for field in MEMORY_FIELDS:
        readings = [memories.get(p.pid, {}).get(field) for p in processes]
        known = [v for v in readings if v is not None]
        memory[field] = {
            "kib": sum(known) if len(known) == len(readings) else None,
            "covered": len(known),
        }
    return {
        "root": root.identity,
        "members": sorted(p.identity for p in processes),
        "user_ticks": sum(p.self_user + p.waited_user for p in processes),
        "system_ticks": sum(p.self_system + p.waited_system for p in processes),
        "memory": memory,
    }


def capture(roots, *, read_pss=False, proc=Path("/proc")):
    started_ns = time.monotonic_ns()
    first = role_members(read_processes(proc), roots)
    memory = {}
    if read_pss:
        for members in first.values():
            for process in members:
                memory[process.pid] = read_memory(
                    proc / str(process.pid) / "smaps_rollup"
                )
    processes = read_processes(proc)
    second = role_members(processes, roots)
    if membership_ids(first) != membership_ids(second):
        raise ValueError(
            "role membership changed during capture; sample at a stable barrier"
        )

    return {
        "schema": SCHEMA,
        "boot_id": (proc / "sys/kernel/random/boot_id").read_text().strip(),
        "pid_namespace": os.readlink(proc / "self/ns/pid"),
        "ticks_per_second": os.sysconf("SC_CLK_TCK"),
        "started_monotonic_ns": started_ns,
        "finished_monotonic_ns": time.monotonic_ns(),
        "active_identities": sorted(process.identity for process in processes.values()),
        "roles": {
            role: role_summary(processes[roots[role]], members, memory)
            for role, members in second.items()
        },
    }


def compare(before, after):
    fields = ("schema", "boot_id", "pid_namespace", "ticks_per_second")
    if before["schema"] != SCHEMA or any(
        before[field] != after[field] for field in fields
    ):
        raise ValueError("capture scope changed across the boundary")
    if (
        before["finished_monotonic_ns"] > after["started_monotonic_ns"]
        or before["roles"].keys() != after["roles"].keys()
    ):
        raise ValueError("capture order or roles changed across the boundary")

    hz = before["ticks_per_second"]
    if type(hz) is not int or hz <= 0:
        raise ValueError("invalid process counter clock")
    before_active = set(before["active_identities"])
    after_active = set(after["active_identities"])
    roles = {}
    for role, start in before["roles"].items():
        finish = after["roles"][role]
        if start["root"] != finish["root"]:
            raise ValueError(f"{role} role root restarted")
        before_members = set(start["members"])
        after_members = set(finish["members"])
        if (before_members - after_members) & after_active or (
            after_members - before_members
        ) & before_active:
            raise ValueError(f"processes moved across the {role} role boundary")
        user = finish["user_ticks"] - start["user_ticks"]
        system = finish["system_ticks"] - start["system_ticks"]
        if user < 0 or system < 0:
            raise ValueError(f"{role} CPU counter moved backward")
        roles[role] = {
            "user_cpu_seconds": user / hz,
            "system_cpu_seconds": system / hz,
            "total_cpu_seconds": (user + system) / hz,
            "member_count_before": len(before_members),
            "member_count_after": len(after_members),
            "memory_before": start["memory"],
            "memory_after": finish["memory"],
        }
    return {"schema": SCHEMA, "scope": "selected process trees", "roles": roles}


def parse_roots(values):
    roots = {}
    for value in values:
        name, _, pid = value.partition("=")
        if (
            not re.fullmatch(r"[a-z][a-z0-9_-]*", name)
            or not re.fullmatch(r"[1-9][0-9]*", pid)
            or name in roots
        ):
            raise ValueError("each root must be a unique role=PID")
        roots[name] = int(pid)
    return roots


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    grab = commands.add_parser("capture")
    grab.add_argument("--root", action="append", required=True)
    grab.add_argument("--pss", action="store_true")
    diff = commands.add_parser("compare")
    diff.add_argument("before", type=Path)
    diff.add_argument("after", type=Path)
    args = parser.parse_args()
    try:
        if args.action == "capture":
            result = capture(parse_roots(args.root), read_pss=args.pss)
        else:
            result = compare(
                json.loads(args.before.read_bytes()),
                json.loads(args.after.read_bytes()),
            )
    except (OSError, KeyError, TypeError, ValueError) as error:
        parser.exit(2, f"Process attribution unavailable: {error}\n")
    print(json.dumps(result, sort_keys=True, allow_nan=False))


if __name__ == "__main__":
    main()
