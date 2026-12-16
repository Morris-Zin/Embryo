import re
import unittest

import lanes


def command_value(command, prefix):
    values = [part for part in command if part.startswith(prefix)]
    if len(values) != 1:
        raise AssertionError(f"expected one {prefix} in {command}")
    return int(values[0].split("=", 1)[1])


def nginx_upstream_keepalive():
    text = (lanes.BASE / "nginx-frappe.conf.template").read_text(encoding="utf-8")
    in_upstream = False
    for line in text.splitlines():
        if line.startswith("upstream backend-server"):
            in_upstream = True
            continue
        if not in_upstream:
            continue
        if line.strip() == "}":
            break
        if timeout := re.search(r"keepalive_timeout\s+(\d+)s\s*;", line):
            return int(timeout.group(1))
    raise AssertionError("missing upstream keepalive_timeout")


class LaneKeepAliveTests(unittest.TestCase):
    def test_lane_gunicorn_keep_alive_outlives_nginx_upstream(self):
        command = lanes.backend_command()

        keep_alive = command_value(command, "--keep-alive=")
        self.assertEqual(keep_alive, 65)
        self.assertGreater(keep_alive, nginx_upstream_keepalive())


if __name__ == "__main__":
    unittest.main()
