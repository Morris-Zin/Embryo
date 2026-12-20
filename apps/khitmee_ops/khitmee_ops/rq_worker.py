"""Bounded-TTL Frappe RQ worker entrypoint."""

from __future__ import annotations

import argparse
import os
from pathlib import Path

DEFAULT_WORKER_TTL_SECONDS = 60
MIN_WORKER_TTL_SECONDS = 60


def worker_ttl_seconds(raw: str | None = None) -> int:
	value = raw if raw is not None else os.environ.get("KHITMEE_RQ_WORKER_TTL", "")
	if not value:
		return DEFAULT_WORKER_TTL_SECONDS
	try:
		ttl = int(value)
	except (TypeError, ValueError) as exc:
		raise ValueError("KHITMEE_RQ_WORKER_TTL must be an integer") from exc
	if ttl < MIN_WORKER_TTL_SECONDS:
		raise ValueError(f"KHITMEE_RQ_WORKER_TTL must be at least {MIN_WORKER_TTL_SECONDS}")
	return ttl


def bench_sites_path() -> Path | None:
	if configured := os.environ.get("SITES_PATH"):
		return Path(configured)

	cwd = Path.cwd()
	candidates = []
	if cwd.name == "sites":
		candidates.append(cwd)
	candidates.append(cwd / "sites")

	package_path = Path(__file__).resolve()
	if len(package_path.parents) > 3:
		candidates.append(package_path.parents[3] / "sites")

	for candidate in candidates:
		if candidate.is_dir():
			return candidate
	return None


def chdir_to_bench_sites() -> None:
	if sites_path := bench_sites_path():
		os.chdir(sites_path)


def apply_socket_timeout(redis_client, timeout: int) -> None:
	pool = redis_client.connection_pool
	pool.connection_kwargs["socket_timeout"] = timeout
	connections = list(getattr(pool, "_available_connections", ()))
	connections.extend(getattr(pool, "_in_use_connections", ()))
	for connection in connections:
		connection.socket_timeout = timeout
		sock = getattr(connection, "sock", None)
		if sock is not None:
			sock.settimeout(timeout)


def bounded_worker_class(ttl: int):
	from rq.worker import Worker

	class BoundedWorker(Worker):
		def __init__(self, *args, **kwargs):
			kwargs.setdefault("worker_ttl", ttl)
			super().__init__(*args, **kwargs)

		def _set_connection(self, connection):
			connection = super()._set_connection(connection)
			apply_socket_timeout(connection, self.connection_timeout)
			return connection

	return BoundedWorker


def main(argv: list[str] | None = None) -> None:
	parser = argparse.ArgumentParser(prog="khitmee-rq-worker")
	parser.add_argument("--queue", default=None)
	parser.add_argument("--quiet", action="store_true", default=False)
	parser.add_argument("--burst", action="store_true", default=False)
	parser.add_argument("--rq-username", default=None)
	parser.add_argument("--rq-password", default=None)
	parser.add_argument("--strategy", choices=("round_robin", "random"), default=None)
	args = parser.parse_args(argv)

	chdir_to_bench_sites()
	worker_ttl = worker_ttl_seconds()

	from rq.worker import DequeueStrategy

	strategy = DequeueStrategy(args.strategy) if args.strategy else DequeueStrategy.DEFAULT

	import frappe.utils.background_jobs as background_jobs
	from frappe.utils.background_jobs import (
		get_queue_list,
		get_redis_conn,
		set_niceness,
		setup_loghandlers,
	)

	background_jobs._start_sentry()
	redis_connection = get_redis_conn(username=args.rq_username, password=args.rq_password)
	queue = [q.strip() for q in args.queue.split(",")] if args.queue else None
	queues = get_queue_list(queue, build_queue_name=True)
	if os.environ.get("CI"):
		setup_loghandlers("ERROR")
	set_niceness()
	logging_level = "WARNING" if args.quiet else "INFO"
	worker = bounded_worker_class(worker_ttl)(queues, connection=redis_connection)
	worker.work(
		logging_level=logging_level,
		burst=args.burst,
		date_format="%Y-%m-%d %H:%M:%S",
		log_format="%(asctime)s,%(msecs)03d %(message)s",
		dequeue_strategy=strategy,
		with_scheduler=False,
	)


if __name__ == "__main__":
	main()
