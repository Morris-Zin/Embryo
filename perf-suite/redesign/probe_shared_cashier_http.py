"""Share imports across isolated synchronous cashier, general, and counter-read workers."""

from probe_partitioned_http import (
    CASHIER,
    GENERAL,
    listener_for,
    next_lane,
    restrict_to_lane,
)
from probe_shared_workers import MODULES, load, require_clean_parent

COUNTER_READ = 8002
CAPACITY = {GENERAL: 1, CASHIER: 2, COUNTER_READ: 1}


def on_starting(server):
    import frappe
    from gunicorn.workers.sync import SyncWorker

    if (
        server.cfg.workers != sum(CAPACITY.values())
        or server.cfg.worker_class is not SyncWorker
        or not server.cfg.preload_app
        or server.cfg.reuse_port
    ):
        raise RuntimeError("Expected four preloaded synchronous workers and parent-owned sockets")
    load(dict.fromkeys((*MODULES["cashier"], *MODULES["general"])))
    require_clean_parent(getattr(frappe.local, "site", None))


def pre_fork(server, worker):
    worker.lane_port = next_lane((child.lane_port for child in server.WORKERS.values()), CAPACITY)
    listener_for(worker.sockets, worker.lane_port, CAPACITY)


def post_fork(server, worker):
    restrict_to_lane(worker, CAPACITY)
