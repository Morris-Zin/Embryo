#!/usr/bin/env python3
"""Regression reproduction for the original unverified-LZ4-payload P0 in .ksb snapshots.

The fixed KSB2 format must reject a flipped compressed-payload byte through its header,
payload, and LZ4 frame integrity checks instead of decoding corrupted StockSnapshotRow values.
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
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;

use chrono::NaiveDate;
use khitmee_profit::stock_snapshot::{
    MultisetDigest, STOCK_SNAPSHOT_SCHEMA_VERSION, StockSnapshotRow, StockSnapshotStamp,
    hash_adjustment_vouchers, hash_reco_counts, snapshot_path,
    try_read_verified_snapshot, write_snapshot_atomic,
};

#[test]
fn p0_flipped_byte_in_lz4_payload_must_be_rejected() {
    let dir: PathBuf = std::env::temp_dir().join(format!(
        "p0_lz4_tamper_{}_{:016x}",
        std::process::id(),
        rand::random::<u64>()
    ));
    let day = NaiveDate::from_ymd_opt(2026, 10, 26).unwrap();
    let stamp = StockSnapshotStamp {
        schema_version: STOCK_SNAPSHOT_SCHEMA_VERSION,
        company: "Khit Me Distribution".into(),
        snapshot_date: "2026-10-26".into(),
        descendants: vec!["Shop 1 - KMD".into()],
        rounding_method: "Banker's Rounding (legacy)".into(),
        sle_count: 1,
        sle_pk_digest: MultisetDigest {
            xor_crc32: 12345,
            xor_crc32c: 12346,
            sum_crc32: 12347,
            sum_crc32c: 12348,
        },
        sle_docstatus_covered: false,
        day_state_first_date: Some("2025-11-26".into()),
        day_state_count: 335,
        day_state_dirty_gen_sum: 335,
        day_state_digest: MultisetDigest {
            xor_crc32: 67890,
            xor_crc32c: 67891,
            sum_crc32: 67892,
            sum_crc32c: 67893,
        },
        completed_repost_count: 0,
        completed_repost_watermark: None,
        completed_repost_digest: MultisetDigest::default(),
        item_catalog_count: 1,
        item_catalog_max_modified: Some("2025-11-26 00:00:00.000000".into()),
        item_catalog_digest: MultisetDigest::default(),
        adjustment_vouchers_digest: hash_adjustment_vouchers(&HashSet::new()),
        reco_counts_digest: hash_reco_counts(&HashMap::new()),
    };
    let rows = vec![StockSnapshotRow {
        item_code: "KM-00001".into(),
        warehouse: "Shop 1 - KMD".into(),
        item_group: Some("Beverages".into()),
        company: "Khit Me Distribution".into(),
        stock_uom: Some("Nos".into()),
        item_name: Some("Angkor Best Beverage 00001".into()),
        opening_qty: 100.0,
        opening_val: 1000.0,
        bal_qty: 100.0,
        bal_val: 1000.0,
        val_rate: 10.0,
    }];

    write_snapshot_atomic(&dir, &stamp, day, None, None, &rows).unwrap();
    let path = snapshot_path(&dir, &stamp.company, &stamp.descendants, day);
    let mut bytes = fs::read(&path).unwrap();
    let header_len = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
    let lz4_start = 12 + header_len + 32;
    let payload_offset = lz4_start + 24;
    assert!(payload_offset < bytes.len(), "snapshot payload too short");
    bytes[payload_offset] ^= 0x01;
    fs::write(&path, &bytes).unwrap();

    let loaded = try_read_verified_snapshot(&dir, &stamp, day);
    let _ = fs::remove_dir_all(&dir);
    assert!(
        loaded.is_none(),
        "P0: tampered LZ4 payload was accepted by try_read_verified_snapshot: {:?}",
        loaded.as_ref().map(|s| &s.rows)
    );
}
'''


def run_rust_repro(target_volume: str | None) -> int:
	with tempfile.TemporaryDirectory(prefix="p0_repro_") as tmp:
		tmp_path = Path(tmp)
		work_rust = tmp_path / "backend-rust"
		shutil.copytree(REPO_ROOT / "backend-rust", work_rust, ignore=shutil.ignore_patterns("target"))
		test_file = work_rust / "crates" / "khitmee-profit" / "tests" / "p0_lz4_payload_tamper.rs"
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
				"p0_lz4_payload_tamper",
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
				"p0_lz4_payload_tamper",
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
