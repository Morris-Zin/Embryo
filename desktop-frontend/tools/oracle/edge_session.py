"""Own one isolated Edge instance for the lifetime of a verification worker."""

import json
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

from capture_pair import free_port

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "perf"))
from edge_job import EdgeJob


def main():
	with tempfile.TemporaryDirectory(prefix="khitmee-verify-edge-", ignore_cleanup_errors=True) as profile:
		port = free_port()
		with EdgeJob(profile, port) as edge:
			deadline = time.monotonic() + 12
			while time.monotonic() < deadline:
				try:
					with urllib.request.urlopen(f"http://127.0.0.1:{port}/json/version", timeout=0.5) as response:
						if response.status == 200:
							break
				except (OSError, urllib.error.URLError):
					time.sleep(0.1)
			else:
				raise RuntimeError("dedicated Edge CDP endpoint did not become ready")
			ready = Path(sys.argv[1])
			pending = ready.with_suffix(".pending")
			pending.write_text(json.dumps({"port": port, "job": edge.name}), encoding="utf-8")
			pending.replace(ready)
			# The coordinator closes this pipe on normal exit and the OS closes it
			# on worker death. Neither case affects any other Edge profile.
			sys.stdin.buffer.read()


if __name__ == "__main__":
	main()
