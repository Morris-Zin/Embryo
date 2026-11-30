"""Preserve all three listener assignments when workers restart."""

import unittest
from collections import Counter
from types import SimpleNamespace
from unittest.mock import Mock

from hypothesis import given
from hypothesis import strategies as st
from probe_partitioned_http import next_lane
from probe_shared_cashier_http import CAPACITY, post_fork, pre_fork


class TestSharedCashierHttp(unittest.TestCase):
    @given(st.lists(st.integers(0, 3), max_size=60))
    def test_replacements_restore_the_missing_lane(self, exits):
        active = []
        for _ in range(sum(CAPACITY.values())):
            active.append(next_lane(active, CAPACITY))
        self.assertEqual(Counter(active), CAPACITY)
        for index in exits:
            missing = active.pop(index)
            self.assertEqual(next_lane(active, CAPACITY), missing)
            active.append(missing)

    @given(st.permutations(tuple(CAPACITY)), st.sampled_from(tuple(CAPACITY)))
    def test_only_the_assigned_listener_stays_open(self, order, missing):
        listeners = {}
        for lane in order:
            listeners[lane] = Mock()
            listeners[lane].getsockname.return_value = ("0.0.0.0", lane)
        active = list(Counter(CAPACITY).elements())
        active.remove(missing)
        server = SimpleNamespace(WORKERS={index: SimpleNamespace(lane_port=lane) for index, lane in enumerate(active)})
        worker = SimpleNamespace(sockets=list(listeners.values()), pid=42, log=Mock())

        pre_fork(server, worker)
        post_fork(server, worker)

        self.assertEqual(worker.lane_port, missing)
        self.assertEqual(worker.sockets, [listeners[missing]])
        for lane, listener in listeners.items():
            self.assertEqual(listener.close.call_count, int(lane != missing))
