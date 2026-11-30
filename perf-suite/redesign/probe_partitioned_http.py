"""Gunicorn hooks for comparing one parent with dedicated HTTP worker lanes."""

from collections import Counter
from pathlib import Path

GENERAL = 8000
CASHIER = 8001
CAPACITY = {GENERAL: 1, CASHIER: 1}


def next_lane(active, capacity=CAPACITY):
    count = Counter(active)
    for port, workers in capacity.items():
        if count[port] < workers:
            return port
    raise RuntimeError("HTTP lanes already have their configured workers")


def listener_for(listeners, port, capacity=CAPACITY):
    by_port = {listener.getsockname()[1]: listener for listener in listeners}
    if len(listeners) != len(capacity) or by_port.keys() != capacity.keys():
        raise RuntimeError("Expected exactly one TCP listener per HTTP lane")
    return by_port[port]


def on_starting(server):
    import frappe

    if (
        getattr(frappe.local, "site", None)
        or len(list(Path("/proc/self/task").iterdir())) != 1
    ):
        raise RuntimeError("Only preload imports in the Gunicorn parent")
    if server.cfg.workers != sum(CAPACITY.values()) or server.cfg.reuse_port:
        raise RuntimeError("Use two workers and parent-owned listener sockets")


def pre_fork(server, worker):
    worker.lane_port = next_lane(child.lane_port for child in server.WORKERS.values())
    listener_for(worker.sockets, worker.lane_port)


def restrict_to_lane(worker, capacity=CAPACITY):
    listener = listener_for(worker.sockets, worker.lane_port, capacity)
    for inherited in worker.sockets:
        if inherited is not listener:
            inherited.close()
    worker.sockets = [listener]
    worker.log.info("Assigned worker %s to HTTP lane %s", worker.pid, worker.lane_port)


def post_fork(server, worker):
    restrict_to_lane(worker)
    if worker.lane_port == GENERAL:
        worker.cfg.set("threads", 1)
        worker.max_keepalived = worker.worker_connections - 1
        worker.routing_enabled = False
