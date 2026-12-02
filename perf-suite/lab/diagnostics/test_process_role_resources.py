import unittest

from process_role_resources import (
    SCHEMA,
    Process,
    compare,
    parse_stat,
    role_members,
    role_summary,
)


def process(pid, parent, user=0, system=0, waited_user=0, waited_system=0, start=10):
    return Process(pid, parent, start, user, system, waited_user, waited_system)


def boundary(time, roles, active):
    return {
        "schema": SCHEMA,
        "boot_id": "boot",
        "pid_namespace": "pid:[123]",
        "ticks_per_second": 100,
        "started_monotonic_ns": time,
        "finished_monotonic_ns": time + 1,
        "active_identities": [proc.identity for proc in active],
        "roles": roles,
    }


class ProcessRoleTests(unittest.TestCase):
    def test_parse_stat_preserves_index_after_nested_comm(self):
        row = (
            "15 (tmp ) (secret)) R 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 0 0"
        )
        self.assertEqual(parse_stat(15, row), process(15, 1, 11, 12, 13, 14, 19))
        with self.assertRaisesRegex(ValueError, "stat identity"):
            parse_stat(16, row)

    def test_reaped_and_new_workers_are_charged_once(self):
        parent = process(1, 0, user=10, system=2)
        child = process(2, 1, user=25, system=10)
        before = boundary(
            10, {"queue": role_summary(parent, [parent, child], {})}, [parent, child]
        )
        parent = process(1, 0, user=13, system=4, waited_user=36, waited_system=15)
        new_child = process(2, 1, user=4, system=1, start=11)
        after = boundary(
            20,
            {"queue": role_summary(parent, [parent, new_child], {})},
            [parent, new_child],
        )
        queue = compare(before, after)["roles"]["queue"]
        self.assertEqual(queue["user_cpu_seconds"], 0.18)
        self.assertEqual(queue["system_cpu_seconds"], 0.08)
        self.assertEqual(queue["total_cpu_seconds"], 0.26)

    def test_live_reparenting_outside_measurement_is_rejected(self):
        parent = process(1, 0, user=10)
        child = process(2, 1, user=25)
        before = boundary(
            10, {"queue": role_summary(parent, [parent, child], {})}, [parent, child]
        )
        parent = process(1, 0, user=40)
        moved = process(2, 3, user=27)
        after = boundary(
            20, {"queue": role_summary(parent, [parent], {})}, [parent, moved]
        )
        with self.assertRaisesRegex(ValueError, "processes moved"):
            compare(before, after)

    def test_pid_reuse_for_role_root_is_rejected(self):
        parent = process(1, 0, user=10)
        before = boundary(10, {"queue": role_summary(parent, [parent], {})}, [parent])
        replacement = process(1, 0, user=100, start=20)
        after = boundary(
            20, {"queue": role_summary(replacement, [replacement], {})}, [replacement]
        )
        with self.assertRaisesRegex(ValueError, "role root restarted"):
            compare(before, after)

    def test_nested_roles_are_rejected(self):
        parent, child = process(1, 0), process(2, 1)
        with self.assertRaisesRegex(ValueError, "overlapping role roots"):
            role_members({1: parent, 2: child}, {"general": 1, "cashier": 2})

    def test_partial_pss_is_missing_and_visible(self):
        parent, child = process(1, 0), process(2, 1)
        sample = role_summary(
            parent, [parent, child], {1: {"Pss": 8, "Pss_Anon": 2}, 2: {"Pss": 5}}
        )
        self.assertEqual(sample["memory"]["Pss"], {"kib": 13, "covered": 2})
        self.assertEqual(sample["memory"]["Pss_Anon"], {"kib": None, "covered": 1})


if __name__ == "__main__":
    unittest.main()
