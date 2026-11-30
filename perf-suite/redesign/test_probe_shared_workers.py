"""Exercise the pre-fork state gate with real Linux threads and descriptors."""

from contextlib import ExitStack
import socket
import sys
from threading import Event, Thread
import unittest

from hypothesis import given, strategies as st

from probe_shared_workers import require_clean_parent


@unittest.skipUnless(sys.platform == "linux", "requires Linux process state")
class PreforkGateTests(unittest.TestCase):
    @given(site=st.booleans(), sockets=st.integers(0, 2), threads=st.integers(0, 2))
    def test_only_import_state_can_cross_fork(self, site, sockets, threads):
        stop = Event()
        with ExitStack() as cleanup:
            for _ in range(sockets):
                for endpoint in socket.socketpair():
                    cleanup.enter_context(endpoint)
            for _ in range(threads):
                thread = Thread(target=stop.wait)
                thread.start()
                cleanup.callback(thread.join)
            cleanup.callback(stop.set)
            current_site = "bench-loadtest.localhost" if site else None
            if site or sockets or threads:
                with self.assertRaises(RuntimeError):
                    require_clean_parent(current_site)
            else:
                require_clean_parent(current_site)
