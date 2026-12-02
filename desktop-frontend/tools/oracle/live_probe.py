"""Launch an owned native process and run one authenticated Edge comparison."""

import argparse
import json
import os
import subprocess
import sys
from contextlib import nullcontext
from pathlib import Path

from capture_pair import ROOT, executable, free_port
from idle_gateway import observe_erp_requests


def main() -> int:
	parser = argparse.ArgumentParser()
	parser.add_argument("mode", choices=("navigation", "perf", "idle"))
	parser.add_argument("--out", required=True, type=Path)
	parser.add_argument("--base-url", required=True)
	parser.add_argument("--seconds", type=int, default=60)
	parser.add_argument("--action-file", type=Path)
	args = parser.parse_args()
	observer = observe_erp_requests(args.base_url) if args.mode == "idle" else nullcontext((args.base_url, None))
	with observer as (native_url, observed):
		status = run(args, native_url)
		if status == 0 and observed:
			output = json.loads(args.out.read_text(encoding="utf-8"))
			start, end = output.pop("native_sample_window")
			output["native"]["network_requests"] = observed(start, end)
			args.out.write_text(json.dumps(output, indent=2) + "\n", encoding="utf-8")
		return status


def run(args, native_url):
	args.out = args.out.resolve()
	args.out.parent.mkdir(parents=True, exist_ok=True)
	port = free_port()
	env = os.environ | {
		"SLINT_MCP_PORT": str(port),
		"SLINT_EMIT_DEBUG_INFO": "1",
		"KHITMEE_INITIAL_SCREEN": "9" if args.mode == "idle" else "5",
		"KHITMEE_FRAPPE_DOCTYPE": "Sales Invoice",
		"KHITMEE_ERP_URL": native_url,
		"APPDATA": str(args.out.parent / "native-profile"),
		"KHITMEE_NATIVE_DATA_DIR": str(args.out.parent / "native-data"),
	}
	env.pop("KHITMEE_VERIFY_SID", None)
	config_path = args.out.with_suffix(".config.json")
	actions = json.loads(args.action_file.read_text(encoding="utf-8")) if args.action_file else []
	with subprocess.Popen(
		[str(executable())], cwd=ROOT / "desktop-frontend", env=env,
		stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
	) as process:
		try:
			config = {
				"mode": args.mode, "port": port, "pid": process.pid, "output": str(args.out),
				"python": sys.executable, "baseUrl": args.base_url, "seconds": args.seconds, "actions": actions,
			}
			config_path.write_text(json.dumps(config), encoding="utf-8")
			return subprocess.run(
				["node", str(Path(__file__).with_suffix(".mjs")), str(config_path)],
				cwd=ROOT, stdin=subprocess.DEVNULL, timeout=args.seconds + 180,
			).returncode
		finally:
			if process.poll() is None:
				process.kill()


if __name__ == "__main__":
	raise SystemExit(main())
