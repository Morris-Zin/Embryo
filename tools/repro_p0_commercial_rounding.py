#!/usr/bin/env python3
"""Regression reproduction for the original Commercial Rounding ULP divergence P0.

Frappe's _round_away_from_zero keeps values just below a decimal midpoint (such as
194.38649999999996 and 476.7704999999999) rounded down; the fixed Rust implementation
must match that exact IEEE-754/math.ulp behavior.
"""

from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent

RUST_REPRO_TEST = r'''
use khitmee_profit::rounding::flt;
use khitmee_proto::RoundingMethod;

#[test]
fn p0_commercial_rounding_matches_frappe_ulp_boundary() {
    let val_1d: f64 = 194.38649999999996;
    let val_30d: f64 = 476.7704999999999;

    let rust_1d = flt(val_1d, Some(3), RoundingMethod::Commercial);
    let rust_30d = flt(val_30d, Some(3), RoundingMethod::Commercial);

    assert_eq!(
        (rust_1d, rust_30d),
        (194.386, 476.77),
        "P0: RoundingMethod::Commercial diverges from Frappe _round_away_from_zero on ULP boundaries"
    );
}
'''


def run_rust_repro(target_volume: str | None) -> int:
	with tempfile.TemporaryDirectory(prefix="p0_rounding_") as tmp:
		tmp_path = Path(tmp)
		work_rust = tmp_path / "backend-rust"
		shutil.copytree(REPO_ROOT / "backend-rust", work_rust, ignore=shutil.ignore_patterns("target"))
		test_file = work_rust / "crates" / "khitmee-profit" / "tests" / "p0_commercial_rounding.rs"
		test_file.parent.mkdir(parents=True, exist_ok=True)
		test_file.write_text(RUST_REPRO_TEST, encoding="utf-8")

		if os.name != "nt" and shutil.which("docker") and target_volume:
			cmd = [
				"docker",
				"run",
				"--rm",
				"--network",
				"none",
				"-v",
				f"{work_rust}:/work",
				"-v",
				"khitmee-cargo-registry:/usr/local/cargo/registry",
				"-v",
				f"{target_volume}:/target",
				"-e",
				"CARGO_TARGET_DIR=/target",
				"-e",
				"CARGO_BUILD_JOBS=1",
				"-w",
				"/work",
				"khitmee-rust-builder:local",
				"/usr/local/cargo/bin/cargo",
				"test",
				"--release",
				"--offline",
				"--locked",
				"-p",
				"khitmee-profit",
				"--test",
				"p0_commercial_rounding",
				"--",
				"--nocapture",
			]
		else:
			cmd = [
				"cargo",
				"test",
				"--release",
				"--offline",
				"--locked",
				"-p",
				"khitmee-profit",
				"--test",
				"p0_commercial_rounding",
				"--",
				"--nocapture",
			]
		proc = subprocess.run(cmd, check=False, cwd=work_rust if os.name == "nt" or not target_volume else None)
		return proc.returncode


def main() -> int:
	parser = argparse.ArgumentParser(description=__doc__)
	parser.add_argument(
		"--target-volume",
		default=None,
		help="Optional Docker cargo target volume when running inside WSL khitmee-rust-builder:local",
	)
	args = parser.parse_args()
	return run_rust_repro(args.target_volume)


if __name__ == "__main__":
	sys.exit(main())
