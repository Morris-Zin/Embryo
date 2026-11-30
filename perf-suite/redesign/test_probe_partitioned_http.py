"""Check that worker replacement preserves capacity and listener ownership."""

import unittest
from types import SimpleNamespace
from unittest.mock import Mock

from hypothesis import given
from hypothesis import strategies as st
from probe_partitioned_http import CASHIER, GENERAL, next_lane, post_fork


class TestPartitionedHttp(unittest.TestCase):
    @given(st.lists(st.sampled_from([GENERAL, CASHIER]), max_size=40))
    def test_worker_replacement_restores_the_missing_lane(self, exits):
        active = {next_lane([])}
        active.add(next_lane(active))
        self.assertEqual(active, {GENERAL, CASHIER})
        for lane in exits:
            active.remove(lane)
            self.assertEqual(next_lane(active), lane)
            active.add(lane)
        with self.assertRaisesRegex(RuntimeError, "configured workers"):
            next_lane(active)

    @given(st.sampled_from([GENERAL, CASHIER]), st.booleans())
    def test_the_worker_only_keeps_its_listener(self, lane, reverse):
        general, cashier = Mock(), Mock()
        general.getsockname.return_value = ("0.0.0.0", GENERAL)
        cashier.getsockname.return_value = ("0.0.0.0", CASHIER)
        listeners = [general, cashier]
        worker = SimpleNamespace(
            sockets=listeners[::-1] if reverse else listeners,
            lane_port=lane,
            log=Mock(),
            pid=42,
            cfg=Mock(),
            worker_connections=1000,
        )
        owned, unowned = (general, cashier) if lane == GENERAL else (cashier, general)
        post_fork(None, worker)
        self.assertEqual(worker.sockets, [owned])
        owned.close.assert_not_called()
        unowned.close.assert_called_once()
        if lane == GENERAL:
            worker.cfg.set.assert_called_once_with("threads", 1)
        else:
            worker.cfg.set.assert_not_called()
