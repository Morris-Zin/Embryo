use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use chrono::{NaiveDate, NaiveDateTime};
use khitmee_proto::EngineError;
use lz4_flex::frame::{FrameDecoder, FrameEncoder, FrameInfo};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::ProfitConfig;

pub const STOCK_SNAPSHOT_DIRECTORY: &str = "khitmee_stock_balance_snapshots";
pub const STOCK_SNAPSHOT_MAGIC: &[u8; 8] = b"KSB2\0\0\0\0";
pub const STOCK_SNAPSHOT_SCHEMA_VERSION: u32 = 3;
pub const MAX_SNAPSHOT_HEADER_BYTES: usize = 64 * 1024;
pub const MAX_SNAPSHOT_UNCOMPRESSED_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_SNAPSHOT_ROWS: u64 = 12_000;
pub const MAX_SNAPSHOTS_PER_SCOPE: usize = 12;
const MAX_FIELD_BYTES: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MultisetDigest {
    pub xor_crc32: u64,
    pub xor_crc32c: u64,
    pub sum_crc32: u64,
    pub sum_crc32c: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StockSnapshotStamp {
    pub schema_version: u32,
    pub company: String,
    pub snapshot_date: String,
    pub descendants: Vec<String>,
    pub rounding_method: String,
    pub sle_count: i64,
    pub sle_pk_digest: MultisetDigest,
    pub sle_docstatus_covered: bool,
    pub day_state_first_date: Option<String>,
    pub day_state_count: i64,
    pub day_state_dirty_gen_sum: i64,
    pub day_state_digest: MultisetDigest,
    pub completed_repost_count: i32,
    pub completed_repost_watermark: Option<String>,
    pub completed_repost_digest: MultisetDigest,
    pub item_catalog_count: i64,
    pub item_catalog_max_modified: Option<String>,
    pub item_catalog_digest: MultisetDigest,
    pub adjustment_vouchers_digest: String,
    pub reco_counts_digest: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StockSnapshotHeader {
    pub stamp: StockSnapshotStamp,
    pub row_count: u64,
    pub uncompressed_bytes: u64,
    pub payload_sha256: String,
    pub max_posting_datetime: Option<String>,
    pub last_adjustment_voucher: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StockSnapshotRow {
    pub item_code: String,
    pub warehouse: String,
    pub item_group: Option<String>,
    pub company: String,
    pub stock_uom: Option<String>,
    pub item_name: Option<String>,
    pub opening_qty: f64,
    pub opening_val: f64,
    pub bal_qty: f64,
    pub bal_val: f64,
    pub val_rate: f64,
}

#[derive(Debug, Clone)]
pub struct LoadedStockSnapshot {
    pub header: StockSnapshotHeader,
    pub max_posting_datetime: Option<NaiveDateTime>,
    pub rows: Vec<StockSnapshotRow>,
}

pub fn format_timestamp(dt: NaiveDateTime) -> String {
    dt.format("%Y-%m-%d %H:%M:%S%.6f").to_string()
}

pub fn parse_timestamp(raw: &str) -> Option<NaiveDateTime> {
    NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S%.f")
        .or_else(|_| NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S"))
        .ok()
}

pub fn hash_adjustment_vouchers(vouchers: &HashSet<String>) -> String {
    let mut sorted: Vec<&str> = vouchers.iter().map(String::as_str).collect();
    sorted.sort_unstable();
    let mut hasher = Sha256::new();
    for voucher in sorted {
        hasher.update((voucher.len() as u64).to_le_bytes());
        hasher.update(voucher.as_bytes());
    }
    hex::encode(hasher.finalize())
}

pub fn hash_reco_counts(counts: &HashMap<String, f64>) -> String {
    let mut sorted: Vec<(&str, u64)> = counts
        .iter()
        .map(|(k, v)| (k.as_str(), v.to_bits()))
        .collect();
    sorted.sort_unstable_by(|a, b| a.0.cmp(b.0));
    let mut hasher = Sha256::new();
    for (detail, qty_bits) in sorted {
        hasher.update((detail.len() as u64).to_le_bytes());
        hasher.update(detail.as_bytes());
        hasher.update(qty_bits.to_le_bytes());
    }
    hex::encode(hasher.finalize())
}

pub fn resolve_snapshot_dir(config: &ProfitConfig, site: &str) -> PathBuf {
    if let Some(ref override_dir) = config.stock_snapshot_dir_override {
        return override_dir.clone();
    }
    let effective_site = if !site.trim().is_empty() {
        site.trim()
    } else {
        config.site_name.as_str()
    };
    PathBuf::from(&config.sites_dir)
        .join(effective_site)
        .join("private")
        .join("files")
        .join(STOCK_SNAPSHOT_DIRECTORY)
}

fn company_prefix(company: &str) -> String {
    let digest = Sha256::digest(company.as_bytes());
    hex::encode(&digest[..6])
}

fn scope_prefix(company: &str, descendants: &[String]) -> String {
    let mut sorted: Vec<&str> = descendants.iter().map(String::as_str).collect();
    sorted.sort_unstable();
    let mut hasher = Sha256::new();
    hasher.update((company.len() as u64).to_le_bytes());
    hasher.update(company.as_bytes());
    for warehouse in sorted {
        hasher.update((warehouse.len() as u64).to_le_bytes());
        hasher.update(warehouse.as_bytes());
    }
    let digest = hasher.finalize();
    format!("{}_{}", company_prefix(company), hex::encode(&digest[..6]))
}

pub fn snapshot_path(
    dir: &Path,
    company: &str,
    descendants: &[String],
    snapshot_date: NaiveDate,
) -> PathBuf {
    let prefix = scope_prefix(company, descendants);
    dir.join(format!("{prefix}_{}.ksb", snapshot_date.format("%Y-%m-%d")))
}

fn parse_snapshot_filename_date(filename: &str, required_prefix: &str) -> Option<NaiveDate> {
    let rest = filename.strip_prefix(required_prefix)?;
    let date_part = rest.strip_suffix(".ksb")?;
    NaiveDate::parse_from_str(date_part, "%Y-%m-%d").ok()
}

pub fn list_candidate_dates(
    dir: &Path,
    company: &str,
    descendants: &[String],
    before_date: NaiveDate,
) -> Vec<NaiveDate> {
    let required_prefix = format!("{}_", scope_prefix(company, descendants));
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut dates = Vec::new();
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if let Some(date) = parse_snapshot_filename_date(&name, &required_prefix)
            && date < before_date
        {
            dates.push(date);
        }
    }
    dates.sort_unstable_by(|a, b| b.cmp(a));
    dates
}

fn encode_str(buf: &mut Vec<u8>, value: &str) -> Result<(), EngineError> {
    if value.len() > MAX_FIELD_BYTES {
        return Err(EngineError::Internal("snapshot string field too long".into()));
    }
    buf.extend_from_slice(&(value.len() as u32).to_le_bytes());
    buf.extend_from_slice(value.as_bytes());
    Ok(())
}

fn encode_opt_str(buf: &mut Vec<u8>, value: Option<&str>) -> Result<(), EngineError> {
    match value {
        Some(text) => {
            buf.push(1);
            encode_str(buf, text)
        }
        None => {
            buf.push(0);
            Ok(())
        }
    }
}

fn encode_rows(rows: &[StockSnapshotRow]) -> Result<Vec<u8>, EngineError> {
    if rows.len() as u64 > MAX_SNAPSHOT_ROWS {
        return Err(EngineError::Internal("snapshot row count exceeds cap".into()));
    }
    let mut buf = Vec::with_capacity(rows.len() * 96);
    for row in rows {
        for num in [
            row.opening_qty,
            row.opening_val,
            row.bal_qty,
            row.bal_val,
            row.val_rate,
        ] {
            if !num.is_finite() {
                return Err(EngineError::Internal("snapshot value must be finite".into()));
            }
        }
        encode_str(&mut buf, &row.item_code)?;
        encode_str(&mut buf, &row.warehouse)?;
        encode_str(&mut buf, &row.company)?;
        encode_opt_str(&mut buf, row.item_group.as_deref())?;
        encode_opt_str(&mut buf, row.stock_uom.as_deref())?;
        encode_opt_str(&mut buf, row.item_name.as_deref())?;
        buf.extend_from_slice(&row.opening_qty.to_le_bytes());
        buf.extend_from_slice(&row.opening_val.to_le_bytes());
        buf.extend_from_slice(&row.bal_qty.to_le_bytes());
        buf.extend_from_slice(&row.bal_val.to_le_bytes());
        buf.extend_from_slice(&row.val_rate.to_le_bytes());
        if buf.len() as u64 > MAX_SNAPSHOT_UNCOMPRESSED_BYTES {
            return Err(EngineError::Internal("snapshot payload exceeds cap".into()));
        }
    }
    Ok(buf)
}

fn read_bytes<'a>(slice: &mut &'a [u8], len: usize) -> Option<&'a [u8]> {
    if slice.len() < len {
        return None;
    }
    let (head, tail) = slice.split_at(len);
    *slice = tail;
    Some(head)
}

fn decode_str(slice: &mut &[u8]) -> Option<String> {
    let len = u32::from_le_bytes(read_bytes(slice, 4)?.try_into().ok()?) as usize;
    if len > MAX_FIELD_BYTES {
        return None;
    }
    let bytes = read_bytes(slice, len)?;
    std::str::from_utf8(bytes).ok().map(ToOwned::to_owned)
}

fn decode_opt_str(slice: &mut &[u8]) -> Option<Option<String>> {
    match read_bytes(slice, 1)?[0] {
        0 => Some(None),
        1 => Some(Some(decode_str(slice)?)),
        _ => None,
    }
}

fn decode_f64(slice: &mut &[u8]) -> Option<f64> {
    let value = f64::from_le_bytes(read_bytes(slice, 8)?.try_into().ok()?);
    value.is_finite().then_some(value)
}

fn decode_rows(payload: &[u8], row_count: usize) -> Option<Vec<StockSnapshotRow>> {
    let mut cursor = payload;
    let mut rows = Vec::with_capacity(row_count);
    for _ in 0..row_count {
        let item_code = decode_str(&mut cursor)?;
        let warehouse = decode_str(&mut cursor)?;
        let company = decode_str(&mut cursor)?;
        let item_group = decode_opt_str(&mut cursor)?;
        let stock_uom = decode_opt_str(&mut cursor)?;
        let item_name = decode_opt_str(&mut cursor)?;
        let opening_qty = decode_f64(&mut cursor)?;
        let opening_val = decode_f64(&mut cursor)?;
        let bal_qty = decode_f64(&mut cursor)?;
        let bal_val = decode_f64(&mut cursor)?;
        let val_rate = decode_f64(&mut cursor)?;
        rows.push(StockSnapshotRow {
            item_code,
            warehouse,
            item_group,
            company,
            stock_uom,
            item_name,
            opening_qty,
            opening_val,
            bal_qty,
            bal_val,
            val_rate,
        });
    }
    if !cursor.is_empty() {
        return None;
    }
    Some(rows)
}

fn compute_header_sha256(magic: &[u8; 8], len_bytes: &[u8; 4], header_bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(magic);
    hasher.update(len_bytes);
    hasher.update(header_bytes);
    hasher.finalize().into()
}

pub fn try_read_verified_snapshot(
    dir: &Path,
    expected_stamp: &StockSnapshotStamp,
    snapshot_date: NaiveDate,
) -> Option<LoadedStockSnapshot> {
    let path = snapshot_path(
        dir,
        &expected_stamp.company,
        &expected_stamp.descendants,
        snapshot_date,
    );
    let file = File::open(&path).ok()?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);

    let mut magic = [0u8; 8];
    reader.read_exact(&mut magic).ok()?;
    if &magic != STOCK_SNAPSHOT_MAGIC {
        return None;
    }

    let mut len_bytes = [0u8; 4];
    reader.read_exact(&mut len_bytes).ok()?;
    let header_len = u32::from_le_bytes(len_bytes) as usize;
    if header_len == 0 || header_len > MAX_SNAPSHOT_HEADER_BYTES {
        return None;
    }

    let mut header_bytes = vec![0u8; header_len];
    reader.read_exact(&mut header_bytes).ok()?;

    let mut stored_header_sha256 = [0u8; 32];
    reader.read_exact(&mut stored_header_sha256).ok()?;
    if compute_header_sha256(&magic, &len_bytes, &header_bytes) != stored_header_sha256 {
        return None;
    }

    let header: StockSnapshotHeader = serde_json::from_slice(&header_bytes).ok()?;

    if header.stamp.schema_version != STOCK_SNAPSHOT_SCHEMA_VERSION
        || &header.stamp != expected_stamp
    {
        return None;
    }
    if header.row_count > MAX_SNAPSHOT_ROWS
        || header.uncompressed_bytes > MAX_SNAPSHOT_UNCOMPRESSED_BYTES
    {
        return None;
    }

    let max_posting_datetime = match header.max_posting_datetime.as_deref() {
        Some(raw) => Some(parse_timestamp(raw)?),
        None => None,
    };

    let mut payload = vec![0u8; header.uncompressed_bytes as usize];
    let mut decoder = FrameDecoder::new(reader);
    decoder.read_exact(&mut payload).ok()?;
    let mut extra = [0u8; 1];
    match decoder.read(&mut extra) {
        Ok(0) => {}
        _ => return None,
    }
    let mut tail_reader = decoder.into_inner();
    match tail_reader.read(&mut extra) {
        Ok(0) => {}
        _ => return None,
    }

    let actual_payload_sha256 = hex::encode(Sha256::digest(&payload));
    if actual_payload_sha256 != header.payload_sha256 {
        return None;
    }

    let rows = decode_rows(&payload, header.row_count as usize)?;
    Some(LoadedStockSnapshot {
        header,
        max_posting_datetime,
        rows,
    })
}

fn prune_scope_snapshots(dir: &Path, company: &str, descendants: &[String], keep: usize) {
    let required_prefix = format!("{}_", scope_prefix(company, descendants));
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut dated_files: Vec<(NaiveDate, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if let Some(date) = parse_snapshot_filename_date(&name, &required_prefix) {
            dated_files.push((date, entry.path()));
        }
    }
    if dated_files.len() <= keep {
        return;
    }
    dated_files.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    for (_, path) in dated_files.into_iter().skip(keep) {
        let _ = std::fs::remove_file(path);
    }
}

pub fn sweep_stock_snapshots(
    dir: &Path,
    max_total_files: usize,
    orphan_tmp_age: std::time::Duration,
) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let now = std::time::SystemTime::now();
    let mut removed = 0usize;
    let mut live_snapshots: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
        if name.ends_with(".tmp") {
            if now.duration_since(modified).unwrap_or_default() >= orphan_tmp_age
                && std::fs::remove_file(&path).is_ok()
            {
                removed += 1;
            }
            continue;
        }
        if name.ends_with(".ksb") {
            live_snapshots.push((modified, path));
        }
    }
    if live_snapshots.len() > max_total_files {
        live_snapshots.sort_unstable_by(|a, b| b.0.cmp(&a.0));
        for (_, path) in live_snapshots.into_iter().skip(max_total_files) {
            if std::fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        }
    }
    removed
}

pub fn write_snapshot_atomic(
    dir: &Path,
    stamp: &StockSnapshotStamp,
    snapshot_date: NaiveDate,
    max_posting_datetime: Option<NaiveDateTime>,
    last_adjustment_voucher: Option<String>,
    rows: &[StockSnapshotRow],
) -> Result<PathBuf, EngineError> {
    let payload = encode_rows(rows)?;
    std::fs::create_dir_all(dir)
        .map_err(|e| EngineError::Internal(format!("create stock snapshot dir failed: {e}")))?;

    let final_path = snapshot_path(dir, &stamp.company, &stamp.descendants, snapshot_date);
    let unique_suffix: u64 = rand::random();
    let tmp_path = dir.join(format!(
        ".{}.{unique_suffix:016x}.tmp",
        final_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("ksb")
    ));

    let payload_sha256 = hex::encode(Sha256::digest(&payload));
    let header = StockSnapshotHeader {
        stamp: stamp.clone(),
        row_count: rows.len() as u64,
        uncompressed_bytes: payload.len() as u64,
        payload_sha256,
        max_posting_datetime: max_posting_datetime.map(format_timestamp),
        last_adjustment_voucher,
    };
    let header_json = serde_json::to_vec(&header)
        .map_err(|e| EngineError::Internal(format!("serialize stock snapshot header failed: {e}")))?;
    if header_json.len() > MAX_SNAPSHOT_HEADER_BYTES {
        return Err(EngineError::Internal("stock snapshot header exceeds 64 KiB".into()));
    }
    let header_len_bytes = (header_json.len() as u32).to_le_bytes();
    let header_sha256 = compute_header_sha256(STOCK_SNAPSHOT_MAGIC, &header_len_bytes, &header_json);

    let write_res: std::io::Result<()> = (|| {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let file = opts.open(&tmp_path)?;
        let mut writer = BufWriter::with_capacity(64 * 1024, file);
        writer.write_all(STOCK_SNAPSHOT_MAGIC)?;
        writer.write_all(&header_len_bytes)?;
        writer.write_all(&header_json)?;
        writer.write_all(&header_sha256)?;
        let frame_info = FrameInfo::new()
            .content_size(Some(payload.len() as u64))
            .content_checksum(true)
            .block_checksums(true);
        let mut encoder = FrameEncoder::with_frame_info(frame_info, writer);
        encoder.write_all(&payload)?;
        let mut inner = encoder
            .finish()
            .map_err(|e| std::io::Error::other(format!("lz4 finish failed: {e}")))?;
        inner.flush()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(EngineError::Internal(format!(
            "write stock snapshot tmp failed: {err}"
        )));
    }

    if let Err(err) = std::fs::rename(&tmp_path, &final_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(EngineError::Internal(format!(
            "atomic stock snapshot rename failed: {err}"
        )));
    }

    prune_scope_snapshots(dir, &stamp.company, &stamp.descendants, MAX_SNAPSHOTS_PER_SCOPE);
    Ok(final_path)
}

pub fn invalidate_company_snapshots_from(
    config: &ProfitConfig,
    site: &str,
    company: &str,
    from_date: NaiveDate,
) -> usize {
    let dir = resolve_snapshot_dir(config, site);
    invalidate_company_snapshots_in_dir(&dir, company, from_date)
}

pub fn invalidate_company_snapshots_in_dir(
    dir: &Path,
    company: &str,
    from_date: NaiveDate,
) -> usize {
    let comp_prefix = format!("{}_", company_prefix(company));
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Some(after_company) = name.strip_prefix(&comp_prefix) else {
            continue;
        };
        let Some((_, date_with_ext)) = after_company.split_once('_') else {
            continue;
        };
        let Some(date_str) = date_with_ext.strip_suffix(".ksb") else {
            continue;
        };
        if let Ok(file_date) = NaiveDate::parse_from_str(date_str, "%Y-%m-%d")
            && file_date >= from_date
            && std::fs::remove_file(entry.path()).is_ok()
        {
            removed += 1;
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_stamp(date: NaiveDate) -> StockSnapshotStamp {
        StockSnapshotStamp {
            schema_version: STOCK_SNAPSHOT_SCHEMA_VERSION,
            company: "Khit Me Distribution".into(),
            snapshot_date: date.format("%Y-%m-%d").to_string(),
            descendants: vec!["Shop 1 - KMD".into()],
            rounding_method: "Banker's Rounding (legacy)".into(),
            sle_count: 223_415,
            sle_pk_digest: MultisetDigest {
                xor_crc32: 3_450_688_185,
                xor_crc32c: 1_195_862_304,
                sum_crc32: 518_278_846_659_007,
                sum_crc32c: 518_301_676_268_010,
            },
            sle_docstatus_covered: false,
            day_state_first_date: Some("2025-11-26".into()),
            day_state_count: 335,
            day_state_dirty_gen_sum: 335,
            day_state_digest: MultisetDigest {
                xor_crc32: 1_483_058_351,
                xor_crc32c: 2_314_159_265,
                sum_crc32: 719_884_231_912,
                sum_crc32c: 721_104_555_001,
            },
            completed_repost_count: 0,
            completed_repost_watermark: None,
            completed_repost_digest: MultisetDigest::default(),
            item_catalog_count: 14_828,
            item_catalog_max_modified: Some("2025-11-26 00:00:00.014827".into()),
            item_catalog_digest: MultisetDigest {
                xor_crc32: 2_814_395_000,
                xor_crc32c: 1_352_795_682,
                sum_crc32: 32_003_577_742_030,
                sum_crc32c: 31_752_100_331_688,
            },
            adjustment_vouchers_digest: hash_adjustment_vouchers(&HashSet::new()),
            reco_counts_digest: hash_reco_counts(&HashMap::new()),
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "khitmee_sb_snap_{tag}_{}_{:016x}",
            std::process::id(),
            rand::random::<u64>()
        ))
    }

    #[test]
    fn snapshot_round_trips_exact_ieee754_bits_and_row_order() {
        let dir = temp_dir("roundtrip");
        let day = NaiveDate::from_ymd_opt(2026, 10, 26).unwrap();
        let stamp = sample_stamp(day);
        let max_dt = NaiveDateTime::parse_from_str("2026-10-26 23:59:58.123456", "%Y-%m-%d %H:%M:%S%.f").unwrap();
        let rows = vec![
            StockSnapshotRow {
                item_code: "KM-00053".into(),
                warehouse: "Shop 1 - KMD".into(),
                item_group: Some("Staples".into()),
                company: "Khit Me Distribution".into(),
                stock_uom: Some("Nos".into()),
                item_name: Some("မင်္ဂလာပါ Item".into()),
                opening_qty: -0.0,
                opening_val: 12345.6789012345,
                bal_qty: 231.0,
                bal_val: 8933.803657,
                val_rate: 38.674475,
            },
            StockSnapshotRow {
                item_code: "KM-00011".into(),
                warehouse: "Shop 1 - KMD".into(),
                item_group: None,
                company: "Khit Me Distribution".into(),
                stock_uom: None,
                item_name: None,
                opening_qty: 0.1 + 0.2,
                opening_val: -42.5,
                bal_qty: 0.0,
                bal_val: 0.0,
                val_rate: 14.172457,
            },
        ];

        write_snapshot_atomic(&dir, &stamp, day, Some(max_dt), Some("MAT-RECO-1".into()), &rows).unwrap();
        let loaded = try_read_verified_snapshot(&dir, &stamp, day).unwrap();
        assert_eq!(loaded.rows.len(), rows.len());
        assert_eq!(loaded.max_posting_datetime, Some(max_dt));
        assert_eq!(loaded.header.last_adjustment_voucher.as_deref(), Some("MAT-RECO-1"));
        assert_eq!(loaded.rows[0].opening_qty.to_bits(), (-0.0_f64).to_bits());
        assert_eq!(loaded.rows[1].opening_qty.to_bits(), (0.1_f64 + 0.2_f64).to_bits());
        assert_eq!(loaded.rows, rows);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn snapshot_fails_closed_on_any_stamp_drift() {
        let dir = temp_dir("drift");
        let day = NaiveDate::from_ymd_opt(2026, 10, 26).unwrap();
        let stamp = sample_stamp(day);
        write_snapshot_atomic(&dir, &stamp, day, None, None, &[]).unwrap();

        let mut bad_sle = stamp.clone();
        bad_sle.sle_pk_digest.xor_crc32c ^= 1;
        assert!(try_read_verified_snapshot(&dir, &bad_sle, day).is_none());

        let mut bad_sle_sum = stamp.clone();
        bad_sle_sum.sle_pk_digest.sum_crc32 += 1;
        assert!(try_read_verified_snapshot(&dir, &bad_sle_sum, day).is_none());

        let mut bad_day = stamp.clone();
        bad_day.day_state_dirty_gen_sum += 1;
        assert!(try_read_verified_snapshot(&dir, &bad_day, day).is_none());

        let mut bad_repost = stamp.clone();
        bad_repost.completed_repost_count += 1;
        assert!(try_read_verified_snapshot(&dir, &bad_repost, day).is_none());

        let mut bad_item = stamp.clone();
        bad_item.item_catalog_digest.sum_crc32c += 1;
        assert!(try_read_verified_snapshot(&dir, &bad_item, day).is_none());

        let mut bad_rounding = stamp.clone();
        bad_rounding.rounding_method = "Commercial Rounding".into();
        assert!(try_read_verified_snapshot(&dir, &bad_rounding, day).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalidation_removes_only_target_company_from_dirty_date_onward() {
        let dir = temp_dir("invalidate");
        let d1 = NaiveDate::from_ymd_opt(2026, 10, 26).unwrap();
        let d2 = NaiveDate::from_ymd_opt(2026, 11, 20).unwrap();
        let d3 = NaiveDate::from_ymd_opt(2026, 11, 25).unwrap();

        for d in [d1, d2, d3] {
            write_snapshot_atomic(&dir, &sample_stamp(d), d, None, None, &[]).unwrap();
        }
        let mut other = sample_stamp(d3);
        other.company = "Other Company".into();
        write_snapshot_atomic(&dir, &other, d3, None, None, &[]).unwrap();

        let removed = invalidate_company_snapshots_in_dir(&dir, "Khit Me Distribution", d2);
        assert_eq!(removed, 2);
        let remaining = list_candidate_dates(
            &dir,
            "Khit Me Distribution",
            &["Shop 1 - KMD".into()],
            NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(),
        );
        assert_eq!(remaining, vec![d1]);
        assert!(try_read_verified_snapshot(&dir, &other, d3).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn snapshot_rejects_any_flipped_byte_in_header_digest_or_lz4_payload() {
        let dir = temp_dir("tamper");
        let day = NaiveDate::from_ymd_opt(2026, 10, 26).unwrap();
        let stamp = sample_stamp(day);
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

        let path = write_snapshot_atomic(&dir, &stamp, day, None, None, &rows).unwrap();
        let original = std::fs::read(&path).unwrap();
        let header_len = u32::from_le_bytes(original[8..12].try_into().unwrap()) as usize;
        let header_digest_start = 12 + header_len;
        let lz4_start = header_digest_start + 32;

        for offset in [
            0,
            8,
            12 + (header_len / 2),
            header_digest_start,
            header_digest_start + 31,
            lz4_start,
            lz4_start + 15,
            lz4_start + 24,
            original.len() - 1,
        ] {
            let mut mutated = original.clone();
            mutated[offset] ^= 0x01;
            std::fs::write(&path, &mutated).unwrap();
            assert!(
                try_read_verified_snapshot(&dir, &stamp, day).is_none(),
                "tampered byte at offset {offset} must fail closed"
            );
        }

        let mut trailing = original.clone();
        trailing.push(0x00);
        std::fs::write(&path, &trailing).unwrap();
        assert!(try_read_verified_snapshot(&dir, &stamp, day).is_none());

        std::fs::write(&path, &original).unwrap();
        assert!(try_read_verified_snapshot(&dir, &stamp, day).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sweep_stock_snapshots_caps_total_files_and_cleans_orphan_tmps() {
        let dir = std::env::temp_dir().join(format!(
            "khitmee_snap_sweep_{}_{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".partial.tmp"), b"tmp").unwrap();
        for idx in 0..4 {
            std::fs::write(dir.join(format!("snap_{idx}.ksb")), b"data").unwrap();
        }
        let removed = sweep_stock_snapshots(&dir, 2, std::time::Duration::ZERO);
        assert_eq!(removed, 3);
        let remaining: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().to_str().map(str::to_owned))
            .collect();
        assert_eq!(remaining.len(), 2);
        assert!(remaining.iter().all(|name| name.ends_with(".ksb")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
