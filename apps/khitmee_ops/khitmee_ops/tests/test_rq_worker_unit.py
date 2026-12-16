import os
import tempfile
import types
import unittest
from pathlib import Path
from unittest import mock

from khitmee_ops import rq_worker


class TestRQWorkerConfig(unittest.TestCase):
	def test_default_worker_ttl_is_below_idle_connection_lifetime(self):
		self.assertEqual(rq_worker.worker_ttl_seconds(""), 60)
		self.assertLessEqual(rq_worker.worker_ttl_seconds("") - 15, 45)

	def test_worker_ttl_rejects_invalid_or_short_values(self):
		for raw in ("not-an-int", "0", "59"):
			with self.subTest(raw=raw), self.assertRaises(ValueError):
				rq_worker.worker_ttl_seconds(raw)

	@mock.patch.dict(os.environ, {}, clear=True)
	def test_chdir_to_bench_sites_uses_bench_layout(self):
		with tempfile.TemporaryDirectory() as tmp:
			bench = Path(tmp) / "bench"
			sites = bench / "sites"
			sites.mkdir(parents=True)
			old_cwd = Path.cwd()
			try:
				os.chdir(bench)
				rq_worker.chdir_to_bench_sites()
				self.assertEqual(Path.cwd(), sites)
			finally:
				os.chdir(old_cwd)

	def test_chdir_to_bench_sites_prefers_environment(self):
		with tempfile.TemporaryDirectory() as tmp:
			old_cwd = Path.cwd()
			try:
				with mock.patch.dict(os.environ, {"SITES_PATH": tmp}, clear=True):
					rq_worker.chdir_to_bench_sites()
				self.assertEqual(Path.cwd(), Path(tmp))
			finally:
				os.chdir(old_cwd)

	def test_apply_socket_timeout_updates_pool_kwargs_and_live_connections(self):
		class Sock:
			def __init__(self):
				self.timeout = None

			def settimeout(self, timeout):
				self.timeout = timeout

		sock = Sock()
		connection = types.SimpleNamespace(socket_timeout=None, sock=sock)
		pool = types.SimpleNamespace(
			connection_kwargs={},
			_available_connections=[connection],
			_in_use_connections=[],
		)
		client = types.SimpleNamespace(connection_pool=pool)
		rq_worker.apply_socket_timeout(client, 55)
		self.assertEqual(pool.connection_kwargs["socket_timeout"], 55)
		self.assertEqual(connection.socket_timeout, 55)
		self.assertEqual(sock.timeout, 55)


if __name__ == "__main__":
	unittest.main()
