import threading
import unittest
from concurrent.futures import ThreadPoolExecutor
from unittest.mock import Mock, patch

import load


class FakeFuture:
    def __init__(self):
        self.complete = threading.Event()
        self.collecting = False

    def done(self):
        return self.complete.is_set()

    def finish(self):
        self.complete.set()

    def result(self):
        self.collecting = True
        if not self.complete.wait(1):
            raise RuntimeError("future was not completed")
        return "INV-DRAIN"


class FakePool:
    def __init__(self):
        self.future = FakeFuture()
        self.submitted = False

    def submit(self, fn, *args):
        self.submitted = True
        return self.future


class FakeLog:
    def __init__(self):
        self.events = []
        self.saved = {}

    def save(self, name, data):
        self.saved[name] = data


class LoadResourceSamplingTests(unittest.TestCase):
    def test_samples_continue_while_enqueued_work_drains(self):
        log = FakeLog()
        pool = FakePool()
        products = {"Shop 1 - KMD": [("KM-00001", 100, "barcode")]}
        drain_samples = 0
        enough_drain_samples = threading.Event()

        def fake_sample():
            nonlocal drain_samples
            if (
                pool.submitted
                and pool.future.collecting
                and not pool.future.done()
            ):
                drain_samples += 1
                if drain_samples >= 2:
                    enough_drain_samples.set()
            return {"sampled": True}

        with (
            patch.object(load, "sample", side_effect=fake_sample),
            patch("builtins.print"),
            ThreadPoolExecutor(1) as executor,
        ):
            worker = executor.submit(
                load.wave,
                log,
                [pool],
                [Mock()],
                products,
                1492,
                0,
                1,
                0,
                True,
                sample_interval=0.005,
            )
            self.assertTrue(enough_drain_samples.wait(1), "no samples during drain")
            pool.future.finish()
            result = worker.result(timeout=1)

        self.assertEqual(result, ["INV-DRAIN"])
        self.assertGreaterEqual(drain_samples, 2)
        resources = log.saved["wave-0"]["resources"]
        self.assertGreaterEqual(len([row for row in resources if row["pending"]]), 2)
        self.assertTrue(all(row["pending"] == 1 for row in resources if row["pending"]))
        self.assertEqual(resources[-1]["pending"], 0)


class LoadReportOutcomeTests(unittest.TestCase):
    def test_report_outcome_requires_both_report_kinds(self):
        self.assertEqual(
            load.report_outcome([{"step": "Stock Balance", "status": 200}]),
            {"complete": False, "failed": False, "gross_profit_native": False},
        )
        self.assertEqual(
            load.report_outcome([
                {"step": "Stock Balance", "status": 200},
                {"step": "Gross Profit", "status": 200},
            ]),
            {"complete": True, "failed": False, "gross_profit_native": False},
        )

    def test_report_outcome_records_failures(self):
        self.assertEqual(
            load.report_outcome([{"step": "Gross Profit", "failure": "timeout"}]),
            {"complete": False, "failed": True, "gross_profit_native": False},
        )

    def test_report_outcome_marks_native_gross_profit(self):
        self.assertEqual(
            load.report_outcome([
                {"step": "Stock Balance", "status": 200, "handler": "rust", "fallback": ""},
                {"step": "Gross Profit", "status": 200, "handler": "rust", "fallback": ""},
            ]),
            {"complete": True, "failed": False, "gross_profit_native": True},
        )
        self.assertEqual(
            load.report_outcome([
                {"step": "Gross Profit", "status": 200, "handler": "python", "fallback": "fallback"}
            ])["gross_profit_native"],
            False,
        )


if __name__ == "__main__":
    unittest.main()
