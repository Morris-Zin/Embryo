"""Launch an owned native process and run one authenticated Edge comparison."""

import argparse
import json
import os
import re
import subprocess
import sys
import threading
import time
from contextlib import nullcontext
from pathlib import Path

from capture_pair import ROOT, executable, free_port, native_environment
from idle_gateway import observe_erp_requests


def main() -> int:
	parser = argparse.ArgumentParser()
	parser.add_argument("mode", choices=("navigation", "perf", "idle"))
	parser.add_argument("--out", required=True, type=Path)
	parser.add_argument("--base-url", required=True)
	parser.add_argument("--seconds", type=int, default=60)
	parser.add_argument("--action-file", type=Path)
	args = parser.parse_args()
	if args.mode in {"idle", "perf"}:
		observer = observe_erp_requests(args.base_url, time_documents=args.mode == "perf")
	else:
		observer = nullcontext((args.base_url, None))
	with observer as (native_url, observed):
		frames = []
		status = run(args, native_url, frames)
		if status == 0 and observed:
			output = json.loads(args.out.read_text(encoding="utf-8"))
			if args.mode == "idle":
				start, end = output.pop("native_sample_window")
				output["native"]["network_requests"] = observed(start, end)
				output["native"].update(frame_evidence(frames, start, end))
			else:
				requested = output.pop("native_uncached_documents", [])
				timings = observed()
				matched = [(name, elapsed) for name, elapsed in timings if name in requested]
				if requested and sorted(name for name, _ in matched) == sorted(requested):
					latencies = sorted(elapsed for _, elapsed in matched)
					output["native"]["server_ms"] = latencies[(95 * len(latencies) + 99) // 100 - 1]
				else:
					output["native"]["network_error"] = "native uncached routes did not each make one successful document request"
			args.out.write_text(json.dumps(output, indent=2) + "\n", encoding="utf-8")
		return status


def collect_frames(stream, samples):
	for line in stream:
		match = re.search(rb"average frames per second: (\d+)\b", line)
		if match:
			samples.append((time.perf_counter(), int(match[1])))


def frame_evidence(samples, start, end):
	# Each Slint frame report counts renders over a trailing one-second window.
	# Repaints between uncovered windows cannot be ruled out.
	window = [(stamp, count) for stamp, count in samples if start + 1 <= stamp <= end]
	count = max((value for _, value in window), default=0)
	covering = [(stamp, value) for stamp, value in samples if start <= stamp <= end + 1]
	complete = (
		len(covering) >= 2 and covering[0][0] - 1 <= start and covering[-1][0] >= end
		and all(right[0] - left[0] <= 1 for left, right in zip(covering, covering[1:]))
		and not any(value for _, value in covering)
	)
	return {"repaints": count if count else 0 if complete else None, "frame_samples": len(covering)}


def run(args, native_url, frames):
	args.out = args.out.resolve()
	args.out.parent.mkdir(parents=True, exist_ok=True)
	port = free_port()
	env = native_environment() | {
		"SLINT_MCP_PORT": str(port),
		"SLINT_EMIT_DEBUG_INFO": "1",
		"KHITMEE_INITIAL_SCREEN": "9" if args.mode == "idle" else "5",
		"KHITMEE_FRAPPE_DOCTYPE": "Sales Invoice",
		"KHITMEE_ERP_URL": native_url,
		"APPDATA": str(args.out.parent / "native-profile"),
		"KHITMEE_NATIVE_DATA_DIR": str(args.out.parent / "native-data"),
	}
	idle = args.mode == "idle"
	if idle:
		env["SLINT_DEBUG_PERFORMANCE"] = "refresh_lazy,console"
	config_path = args.out.with_suffix(".config.json")
	actions = json.loads(args.action_file.read_text(encoding="utf-8")) if args.action_file else []
	with subprocess.Popen(
		[str(executable())], cwd=ROOT / "desktop-frontend", env=env,
		stdin=subprocess.DEVNULL,
		stdout=subprocess.PIPE if idle else subprocess.DEVNULL,
		stderr=subprocess.STDOUT if idle else subprocess.DEVNULL,
	) as process:
		collector = threading.Thread(target=collect_frames, args=(process.stdout, frames), daemon=True) if idle else None
		if collector:
			collector.start()
		try:
			config = {
				"mode": args.mode, "port": port, "pid": process.pid, "output": str(args.out),
				"nativeExe": str(executable()), "nativeUrl": native_url,
				"startupPort": free_port(),
				"python": sys.executable, "baseUrl": args.base_url, "seconds": args.seconds, "actions": actions,
			}
			config_path.write_text(json.dumps(config), encoding="utf-8")
			return subprocess.run(
				["node", str(Path(__file__).with_suffix(".mjs")), str(config_path)],
				cwd=ROOT, stdin=subprocess.DEVNULL, timeout=args.seconds + 180,
				env=os.environ | {key: value for key, value in env.items() if key in {"KHITMEE_ERP_USER", "KHITMEE_ERP_USERNAME", "KHITMEE_ERP_PASS", "KHITMEE_ERP_PASSWORD"}},
			).returncode
		finally:
			if process.poll() is None:
				process.kill()
			if collector:
				collector.join(timeout=3)


if __name__ == "__main__":
	raise SystemExit(main())
