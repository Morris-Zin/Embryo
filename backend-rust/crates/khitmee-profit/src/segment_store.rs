//! Zero-Drift Clean-Day `lz4_flex` Segment Store for `<5s` Full-Year 1.35M-Row CSV Exports.
//!
//! Each clean past day (`posting_date < site_today`, `status == "clean"`, `is_additive_safe`,
//! zero linked-return involvement) may be stored as an atomically written, LZ4-frame-compressed
//! CSV body segment under:
//!   `{sites_dir}/{site}/private/files/khitmee_profit_segments/{company_hash12}_{YYYY-MM-DD}_ret{0|1}.kps`
//!
//! Every segment carries a strict `SegmentStamp` header encoding:
//! - `(schema_version, company, posting_date, include_returned_invoices)`
//! - live `dirty_generation` from `tabKhitmee Profit Day State`
//! - live cumulative `completed_repost_sig` `(count, watermark, xor_crc32)`
//! - live `calc_version`, `currency_precision`, `float_precision`, `rounding_method`
//! - live `hide_customer_name` (`Buying/Selling Settings` master-name flags) & `currency`
//! - live `tabItem` catalog watermark `(count, max_modified)` (catches `item_group` edits!)
//!
//! On read, a segment is used ONLY if:
//! 1. Its `SegmentStamp` matches the live `REPEATABLE READ` snapshot stamp field-for-field, AND
//! 2. Its LZ4 frame decompresses cleanly with exact `uncompressed_bytes` match into a bounded
//!    reusable buffer BEFORE a single byte is written to the output CSV.
//! Any mismatch, corruption, dirty day, today, or linked-return day transparently falls back to
//! live MariaDB computation with ZERO partial writes and ZERO drift.

use std::fs::{File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use chrono::{NaiveDate, NaiveDateTime};
use khitmee_proto::EngineError;
use lz4_flex::frame::{FrameDecoder, FrameEncoder};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::ProfitConfig;
use crate::rounding::SiteProfitFlags;
use crate::summary::RepostSignature;

pub const SEGMENT_DIRECTORY: &str = "khitmee_profit_segments";
pub const SEGMENT_MAGIC: &[u8; 8] = b"KPS1\0\0\0\0";
/// v4: packed `tabPacked Item` component rows ordered by `name` primary key AND ordered
/// per-child `[selling, buying]` float pairs appended to the LZ4 payload so warm-segment
/// grand-total folding reproduces Python's strict row-order summation bit-for-bit; any v3
/// segment persisted without canonical packed ordering or ordered pairs is invalidated.
/// (v3: `sii`.`name` export line order; v2: full-day un-truncated segment stream.)
pub const SEGMENT_SCHEMA_VERSION: u32 = 4;
const MAX_SEGMENT_HEADER_BYTES: usize = 64 * 1024;
/// Guard against accidentally reading/buffering a corrupted multi-gigabyte segment.
const MAX_SEGMENT_UNCOMPRESSED_BYTES: u64 = 64 * 1024 * 1024;

/// Strict zero-drift validity stamp verified against the live `REPEATABLE READ` snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SegmentStamp {
    pub schema_version: u32,
    pub company: String,
    pub posting_date: String,
    pub include_returned_invoices: bool,
    pub dirty_generation: i64,
    pub completed_repost_count: i32,
    pub completed_repost_watermark: Option<String>,
    pub completed_repost_digest: u64,
    pub calc_version: i32,
    pub currency_precision: i32,
    pub float_precision: i32,
    pub rounding_method: String,
    pub hide_customer_name: bool,
    pub currency: Option<String>,
    pub item_catalog_count: i64,
    pub item_catalog_max_modified: Option<String>,
}

impl SegmentStamp {
    #[allow(clippy::too_many_arguments)]
    pub fn build(
        company: &str,
        posting_date: NaiveDate,
        include_returned_invoices: bool,
        dirty_generation: i64,
        repost_sig: &RepostSignature,
        flags: &SiteProfitFlags,
        hide_customer_name: bool,
        currency: Option<&str>,
        item_catalog_count: i64,
        item_catalog_max_modified: Option<&str>,
    ) -> Self {
        Self {
            schema_version: SEGMENT_SCHEMA_VERSION,
            company: company.to_string(),
            posting_date: posting_date.format("%Y-%m-%d").to_string(),
            include_returned_invoices,
            dirty_generation,
            completed_repost_count: repost_sig.completed_count,
            completed_repost_watermark: repost_sig.watermark.map(format_watermark),
            completed_repost_digest: repost_sig.set_digest,
            calc_version: flags.calc_version,
            currency_precision: flags.currency_precision,
            float_precision: flags.float_precision,
            rounding_method: flags.rounding_method.as_erpnext_str().to_string(),
            hide_customer_name,
            currency: currency.map(ToString::to_string),
            item_catalog_count,
            item_catalog_max_modified: item_catalog_max_modified.map(ToString::to_string),
        }
    }
}

/// Exact day-level totals stored inside each clean-day segment header so grand-total rows
/// match cold DB streaming bit-for-bit without re-parsing CSV bytes!
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SegmentTotals {
    pub row_count: u64,
    pub has_any_child: bool,
    pub total_base_amount: f64,
    pub total_buying_amount: f64,
    pub total_qty_decimal: String,
    pub total_base_decimal: String,
    pub total_buying_decimal: String,
    pub total_gp_decimal: String,
    pub uncompressed_bytes: u64,
    /// Ordered per-child `[selling_amount, buying_amount]` pairs in exact CSV row order.
    /// NEVER serialized into the JSON header (they ride inside the LZ4 payload as
    /// little-endian f64 pairs); empty after plain deserialization until the payload is read.
    #[serde(skip)]
    pub child_amounts: Vec<[f64; 2]>,
}

impl SegmentTotals {
    pub fn from_accumulators(
        row_count: u64,
        has_any_child: bool,
        total_base_amount: f64,
        total_buying_amount: f64,
        total_qty_dec: Decimal,
        total_base_dec: Decimal,
        total_buying_dec: Decimal,
        uncompressed_bytes: u64,
        child_amounts: Vec<[f64; 2]>,
    ) -> Self {
        let gp_dec = if total_buying_dec.is_sign_negative() {
            total_base_dec + total_buying_dec.abs()
        } else {
            total_base_dec - total_buying_dec
        };
        Self {
            row_count,
            has_any_child,
            total_base_amount,
            total_buying_amount,
            total_qty_decimal: total_qty_dec.to_string(),
            total_base_decimal: total_base_dec.to_string(),
            total_buying_decimal: total_buying_dec.to_string(),
            total_gp_decimal: gp_dec.to_string(),
            uncompressed_bytes,
            child_amounts,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SegmentHeader {
    pub stamp: SegmentStamp,
    pub totals: SegmentTotals,
    #[serde(default)]
    pub child_amount_count: u64,
}

/// Borrowed serialization view so writers never clone the ordered amounts vector
/// (the amounts themselves ride in the LZ4 payload, not the JSON header).
#[derive(Serialize)]
struct SegmentHeaderRef<'a> {
    stamp: &'a SegmentStamp,
    totals: &'a SegmentTotals,
    child_amount_count: u64,
}

fn format_watermark(dt: NaiveDateTime) -> String {
    dt.format("%Y-%m-%d %H:%M:%S%.6f").to_string()
}

/// Resolve the clean-day segment store directory for a site:
/// `{sites_dir}/{site}/private/files/khitmee_profit_segments` (or `segment_dir_override`).
pub fn resolve_segment_dir(config: &ProfitConfig, site: &str) -> PathBuf {
    if let Some(ref override_dir) = config.segment_dir_override {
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
        .join(SEGMENT_DIRECTORY)
}

/// Deterministic, path-traversal-proof segment filename for `(company, posting_date, include_returns)`.
pub fn segment_path(
    dir: &Path,
    company: &str,
    posting_date: NaiveDate,
    include_returned_invoices: bool,
) -> PathBuf {
    let digest = Sha256::digest(company.as_bytes());
    let company_prefix = hex::encode(&digest[..6]); // 12 hex chars
    let ret_flag = if include_returned_invoices { 1 } else { 0 };
    dir.join(format!(
        "{company_prefix}_{}_ret{ret_flag}.kps",
        posting_date.format("%Y-%m-%d")
    ))
}

/// Attempt to read and verify a cached clean-day segment into `out_buf` (clearing `out_buf` first).
///
/// Returns `Ok(Some(SegmentTotals))` ONLY when:
/// - The segment file exists and has valid magic + header
/// - `header.stamp == *expected_stamp` (exact zero-drift match on every field!)
/// - LZ4 frame decompression succeeds with `out_buf.len() as u64 == header.totals.uncompressed_bytes`.
///
/// Any miss, stamp drift, or I/O/corruption error returns `Ok(None)` so caller computes live!
pub fn try_read_verified_segment(
    dir: &Path,
    expected_stamp: &SegmentStamp,
    posting_date: NaiveDate,
    out_buf: &mut Vec<u8>,
) -> Option<SegmentTotals> {
    out_buf.clear();
    let path = segment_path(
        dir,
        &expected_stamp.company,
        posting_date,
        expected_stamp.include_returned_invoices,
    );
    let file = File::open(&path).ok()?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);

    let mut magic = [0u8; 8];
    reader.read_exact(&mut magic).ok()?;
    if &magic != SEGMENT_MAGIC {
        return None;
    }

    let mut len_bytes = [0u8; 4];
    reader.read_exact(&mut len_bytes).ok()?;
    let header_len = u32::from_le_bytes(len_bytes) as usize;
    if header_len == 0 || header_len > MAX_SEGMENT_HEADER_BYTES {
        return None;
    }

    let mut header_bytes = vec![0u8; header_len];
    reader.read_exact(&mut header_bytes).ok()?;
    let header: SegmentHeader = serde_json::from_slice(&header_bytes).ok()?;

    // Strict zero-drift stamp match!
    if &header.stamp != expected_stamp {
        return None;
    }

    // Structural validation BEFORE allocating: pair count consistent with the row shape,
    // and the combined advertised payload length strictly bounded.
    let count = header.child_amount_count;
    if count > header.totals.row_count {
        return None;
    }
    if header.totals.has_any_child != (count > 0) {
        return None;
    }
    let csv_len = header.totals.uncompressed_bytes;
    let Some(pairs_bytes) = count.checked_mul(16) else {
        return None;
    };
    let Some(combined) = pairs_bytes.checked_add(csv_len) else {
        return None;
    };
    if combined > MAX_SEGMENT_UNCOMPRESSED_BYTES {
        return None;
    }

    // Read EXACTLY the advertised CSV bytes, then exactly `count` little-endian f64 pairs,
    // then require clean EOF — never `read_to_end` on untrusted lengths, never accept
    // truncation or a single trailing decoded byte.
    out_buf.resize(csv_len as usize, 0);
    let mut decoder = FrameDecoder::new(reader);
    if decoder.read_exact(&mut out_buf[..]).is_err() {
        out_buf.clear();
        return None;
    }
    let mut child_amounts: Vec<[f64; 2]> = Vec::with_capacity(count as usize);
    let mut pair_buf = [0u8; 16];
    for _ in 0..count {
        if decoder.read_exact(&mut pair_buf).is_err() {
            out_buf.clear();
            return None;
        }
        let base = f64::from_le_bytes(pair_buf[..8].try_into().unwrap());
        let buying = f64::from_le_bytes(pair_buf[8..].try_into().unwrap());
        if !base.is_finite() || !buying.is_finite() {
            out_buf.clear();
            return None;
        }
        child_amounts.push([base, buying]);
    }
    let mut extra = [0u8; 1];
    match decoder.read(&mut extra) {
        Ok(0) => {}
        _ => {
            out_buf.clear();
            return None;
        }
    }

    let mut totals = header.totals;
    totals.child_amounts = child_amounts;
    Some(totals)
}

/// Atomically write an LZ4-frame-compressed clean-day segment (`tmp` -> flush -> `rename`).
pub fn write_segment_atomic(
    dir: &Path,
    stamp: &SegmentStamp,
    totals: &SegmentTotals,
    posting_date: NaiveDate,
    raw_csv_bytes: &[u8],
) -> Result<PathBuf, EngineError> {
    if raw_csv_bytes.len() as u64 != totals.uncompressed_bytes {
        return Err(EngineError::Internal(
            "segment uncompressed_bytes mismatch".into(),
        ));
    }
    let count = totals.child_amounts.len() as u64;
    if count > totals.row_count {
        return Err(EngineError::Internal(
            "segment child_amount_count exceeds row_count".into(),
        ));
    }
    if totals.has_any_child != !totals.child_amounts.is_empty() {
        return Err(EngineError::Internal(
            "segment has_any_child inconsistent with child amounts".into(),
        ));
    }
    for pair in &totals.child_amounts {
        if !pair[0].is_finite() || !pair[1].is_finite() {
            return Err(EngineError::Internal(
                "segment child amounts must be finite".into(),
            ));
        }
    }
    let combined = count
        .checked_mul(16)
        .and_then(|pairs_bytes| pairs_bytes.checked_add(totals.uncompressed_bytes))
        .ok_or_else(|| EngineError::Internal("segment payload length overflow".into()))?;
    if combined > MAX_SEGMENT_UNCOMPRESSED_BYTES {
        return Err(EngineError::Internal(
            "segment payload exceeds maximum size".into(),
        ));
    }
    std::fs::create_dir_all(dir)
        .map_err(|e| EngineError::Internal(format!("create segment dir failed: {e}")))?;

    let final_path = segment_path(
        dir,
        &stamp.company,
        posting_date,
        stamp.include_returned_invoices,
    );
    let unique_suffix: u64 = rand::random();
    let tmp_path = dir.join(format!(
        ".{}.{unique_suffix:016x}.tmp",
        final_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("seg")
    ));

    let header = SegmentHeaderRef {
        stamp,
        totals,
        child_amount_count: count,
    };
    let header_json = serde_json::to_vec(&header)
        .map_err(|e| EngineError::Internal(format!("serialize segment header failed: {e}")))?;
    if header_json.len() > MAX_SEGMENT_HEADER_BYTES {
        return Err(EngineError::Internal("segment header exceeds 64 KiB".into()));
    }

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
        writer.write_all(SEGMENT_MAGIC)?;
        writer.write_all(&(header_json.len() as u32).to_le_bytes())?;
        writer.write_all(&header_json)?;
        let mut encoder = FrameEncoder::new(writer);
        encoder.write_all(raw_csv_bytes)?;
        for pair in &totals.child_amounts {
            encoder.write_all(&pair[0].to_le_bytes())?;
            encoder.write_all(&pair[1].to_le_bytes())?;
        }
        let mut inner = encoder
            .finish()
            .map_err(|e| std::io::Error::other(format!("lz4 finish failed: {e}")))?;
        inner.flush()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(EngineError::Internal(format!(
            "write segment tmp failed: {err}"
        )));
    }

    if let Err(err) = std::fs::rename(&tmp_path, &final_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(EngineError::Internal(format!(
            "atomic segment rename failed: {err}"
        )));
    }

    Ok(final_path)
}

/// Proactively remove both `ret0` and `ret1` segment files for a `(company, posting_date)`
/// whenever the scheduler rebuilds a dirty day (belt-and-suspenders alongside stamp verification!).
pub fn invalidate_day_segments(
    config: &ProfitConfig,
    site: &str,
    company: &str,
    posting_date: NaiveDate,
) {
    let dir = resolve_segment_dir(config, site);
    for include_returns in [false, true] {
        let path = segment_path(&dir, company, posting_date, include_returns);
        let _ = std::fs::remove_file(path);
    }
}
