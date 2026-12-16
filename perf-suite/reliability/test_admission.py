import unittest
from datetime import datetime, timezone

import admission


class AdmissionDelayTests(unittest.TestCase):
    def test_parse_retry_after_seconds_and_http_date(self):
        now = datetime(2026, 12, 16, 9, 0, tzinfo=timezone.utc)
        self.assertEqual(admission.parse_retry_after("2", now), 2.0)
        self.assertEqual(admission.parse_retry_after("0.5", now), 0.5)
        self.assertEqual(
            admission.parse_retry_after("Wed, 16 Dec 2026 09:00:03 GMT", now), 3.0
        )
        self.assertEqual(
            admission.parse_retry_after("Wed, 16 Dec 2026 08:59:59 GMT", now), 0.0
        )
        self.assertIsNone(admission.parse_retry_after("not a date", now))
        self.assertIsNone(admission.parse_retry_after(None, now))

    def test_backoff_is_jittered_and_bounded(self):
        self.assertAlmostEqual(admission.retry_delay_seconds(0, random_value=0.5), 0.1)
        self.assertAlmostEqual(admission.retry_delay_seconds(1, random_value=0.5), 0.2)
        self.assertAlmostEqual(admission.retry_delay_seconds(10, random_value=0.5), 1.0)
        self.assertAlmostEqual(admission.retry_delay_seconds(0, random_value=0.0), 0.075)
        self.assertAlmostEqual(admission.retry_delay_seconds(0, random_value=1.0), 0.125)

    def test_retry_after_is_a_minimum_with_positive_jitter(self):
        self.assertAlmostEqual(
            admission.retry_delay_seconds(0, retry_after=2.0, random_value=0.5), 2.0125
        )
        self.assertAlmostEqual(
            admission.retry_delay_seconds(1, retry_after=0.0, random_value=0.5), 0.025
        )


if __name__ == "__main__":
    unittest.main()
