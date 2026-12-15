use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};

use chrono::NaiveDateTime;
use khitmee_proto::EngineError;
use khitmee_proto::wire::PublicItemRow;
use redis::AsyncCommands;
use redis::aio::ConnectionManager;
use rust_decimal::Decimal;
use sqlx::{FromRow, MySqlPool};
use tokio::sync::{Mutex, OnceCell};

use crate::folding::fold_text;

pub const ITEM_SEARCH_VERSION_KEY: &str = "khitmee_ops:item_search_version";
const SEPARATOR_CANDIDATES: [char; 6] = ['\x1f', '\x1e', '\x1d', '\x1c', '\u{fdd0}', '\u{fdd1}'];

/// Raw item row loaded from MariaDB (or supplied directly in tests).
#[derive(Debug, Clone)]
pub struct CatalogSourceRow {
    pub name: String,
    pub item_code: String,
    pub item_name: String,
    pub stock_uom: String,
    pub item_group: String,
    pub brand: String,
    pub barcode: String,
    pub barcode_text: String,
    pub barcodes: Vec<String>,
    pub uom_conversions: Vec<(String, Decimal)>,
}

#[derive(Debug, FromRow)]
struct DbCatalogRow {
    name: String,
    item_code: Option<String>,
    item_name: Option<String>,
    stock_uom: Option<String>,
    item_group: Option<String>,
    brand: Option<String>,
    barcode: Option<String>,
    barcode_text: Option<String>,
}

#[derive(Debug, FromRow)]
struct DbUomConversionRow {
    parent: Option<String>,
    uom: Option<String>,
    conversion_factor: Decimal,
}

#[derive(Debug, FromRow)]
struct DbItemBarcodeRow {
    parent: Option<String>,
    barcode: Option<String>,
}

fn exact_barcode_values(row: &CatalogSourceRow) -> Vec<&str> {
    let mut barcodes: Vec<&str> = row
        .barcodes
        .iter()
        .map(String::as_str)
        .filter(|barcode| !barcode.is_empty())
        .collect();
    if !row.barcode.is_empty() && !barcodes.contains(&row.barcode.as_str()) {
        barcodes.insert(0, row.barcode.as_str());
    }
    barcodes
}

/// Lightweight O(1) indexed MariaDB watermark (zero full-table `COUNT(*)` scans!).
/// `tabItem.modified` uses Frappe's standard `KEY modified (modified)` B-tree rightmost-leaf seek (~0.04ms).
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct DbCatalogWatermark {
    pub max_item_modified: Option<NaiveDateTime>,
    pub max_tombstone_modified: Option<NaiveDateTime>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogVersionStamp {
    pub redis_version: Option<String>,
    pub db_watermark: DbCatalogWatermark,
}

/// Fixed-size compact per-SKU descriptor pointing into flat arena buffers (~32 bytes).
#[derive(Debug, Clone, Copy)]
pub struct CompactItemEntry {
    pub name_off: u32,
    pub name_len: u16,
    pub item_name_off: u32,
    pub item_name_len: u16,
    pub barcode_off: u32,
    pub barcode_len: u16,
    pub stock_uom_idx: u16,
    pub item_group_idx: u16,
    pub brand_idx: u16,
    pub uom_conv_start: u32,
    pub uom_conv_len: u16,
}

#[derive(Debug, Clone)]
struct FallbackSearchEntry {
    prefix_folded: [Box<str>; 4],
    search_folded: [Box<str>; 6],
}

/// Compact sorted entry in the flat folded-barcode lookup table (12 bytes, 0 heap allocs).
#[derive(Debug, Clone, Copy)]
struct ExactBarcodeEntry {
    off: u32,
    len: u16,
    item_idx: u32,
}

type SearchFilter = [u64; 4];

#[derive(Debug, Default)]
struct RankCache {
    by_limit: HashMap<usize, HashMap<Box<str>, Arc<[u32]>>>,
    len: usize,
}

impl RankCache {
    fn get(&self, term: &str, limit: usize) -> Option<Arc<[u32]>> {
        self.by_limit
            .get(&limit)
            .and_then(|by_term| by_term.get(term))
            .cloned()
    }

    fn insert(&mut self, term: &str, limit: usize, value: Arc<[u32]>) {
        if self.len >= 128 {
            self.by_limit.clear();
            self.len = 0;
        }
        let by_term = self.by_limit.entry(limit).or_default();
        if !by_term.contains_key(term) {
            self.len += 1;
        }
        by_term.insert(term.into(), value);
    }
}

#[derive(Debug)]
struct SearchFilterIndex {
    words: Vec<u64>,
    blocks: usize,
    feature_counts: [u32; 256],
}

/// Immutable, `Arc`-shared compact catalog snapshot.
#[derive(Debug)]
pub struct CatalogArena {
    pub version: Option<CatalogVersionStamp>,
    string_pool: String,
    uoms: Vec<Box<str>>,
    groups: Vec<Box<str>>,
    brands: Vec<Box<str>>,
    uom_conversions: Vec<(u16, Decimal)>,
    entries: Vec<CompactItemEntry>,
    /// Indices into `entries` sorted by `item_code` for O(log N) lookup with 4 bytes/SKU.
    name_sorted_indices: Vec<u32>,
    /// Flat folded-barcode string pool + sorted lookup table (12 bytes/barcode, 0 HashMap bloat).
    exact_barcode_blob: String,
    exact_barcodes: Vec<ExactBarcodeEntry>,
    /// Dual-separator unified blob: `(prefix_sep, sub_sep)`.
    /// Prefix-searchable fields `(name, item_name, item_group, brand)` are prefixed by `prefix_sep`;
    /// substring-only fields `(item_code if != name, barcode_text)` are prefixed by `sub_sep`.
    /// Eliminates maintaining a duplicate `prefix_blob` (~1.3 MiB saved at 20k SKUs).
    seps: Option<(char, char)>,
    search_blob: String,
    search_starts: Vec<u32>,
    search_filter_index: SearchFilterIndex,
    fallback_entries: Vec<FallbackSearchEntry>,
    rank_cache: std::sync::Mutex<RankCache>,
}

struct StringInterner {
    values: Vec<Box<str>>,
    by_str: HashMap<Box<str>, u16>,
}

impl StringInterner {
    fn new() -> Self {
        Self {
            values: Vec::new(),
            by_str: HashMap::new(),
        }
    }

    fn intern(&mut self, s: &str) -> u16 {
        if let Some(&idx) = self.by_str.get(s) {
            return idx;
        }
        let idx = self.values.len() as u16;
        let boxed: Box<str> = s.into();
        self.values.push(boxed.clone());
        self.by_str.insert(boxed, idx);
        idx
    }

    fn into_vec(self) -> Vec<Box<str>> {
        self.values
    }
}

impl CatalogArena {
    /// Build a compact catalog arena from active non-variant rows (expected ordered by `name ASC`).
    pub fn build(rows: Vec<CatalogSourceRow>, version: Option<CatalogVersionStamp>) -> Self {
        let mut fold_cache: HashMap<String, Box<str>> = HashMap::new();
        let mut fold_field = |raw: &str| -> Box<str> {
            if let Some(cached) = fold_cache.get(raw) {
                return cached.clone();
            }
            let folded: Box<str> = fold_text(raw).into_boxed_str();
            fold_cache.insert(raw.to_string(), folded.clone());
            folded
        };

        let mut string_pool = String::with_capacity(rows.len() * 48);
        let mut uom_interner = StringInterner::new();
        let mut group_interner = StringInterner::new();
        let mut brand_interner = StringInterner::new();
        let mut uom_conversions: Vec<(u16, Decimal)> = Vec::new();
        let mut entries: Vec<CompactItemEntry> = Vec::with_capacity(rows.len());
        let mut seen_barcodes: HashSet<Box<str>> = HashSet::with_capacity(rows.len());
        let mut exact_barcode_blob = String::with_capacity(rows.len() * 14);
        let mut exact_barcodes: Vec<ExactBarcodeEntry> = Vec::with_capacity(rows.len());

        let mut prepared: Vec<([Box<str>; 4], [Box<str>; 6])> = Vec::with_capacity(rows.len());

        for row in rows {
            let exact_values: Vec<Box<str>> = exact_barcode_values(&row)
                .into_iter()
                .map(|barcode| fold_field(barcode))
                .collect();
            let name = if !row.name.is_empty() {
                row.name
            } else {
                row.item_code.clone()
            };
            if name.is_empty() {
                continue;
            }
            let item_code = if !row.item_code.is_empty() {
                row.item_code
            } else {
                name.clone()
            };

            let item_idx = entries.len() as u32;

            for folded_bc in exact_values {
                if !folded_bc.is_empty() && seen_barcodes.insert(folded_bc.clone()) {
                    let (off, len) = push_pool(&mut exact_barcode_blob, &folded_bc);
                    exact_barcodes.push(ExactBarcodeEntry { off, len, item_idx });
                }
            }

            let f_name = fold_field(&name);
            let f_item_code = fold_field(&item_code);
            let f_item_name = fold_field(&row.item_name);
            let f_item_group = fold_field(&row.item_group);
            let f_brand = fold_field(&row.brand);
            let f_barcode_text = fold_field(&row.barcode_text);

            let prefix_folded = [
                f_name.clone(),
                f_item_name.clone(),
                f_item_group.clone(),
                f_brand.clone(),
            ];
            let search_folded = [
                f_name,
                f_item_code,
                f_item_name,
                f_item_group,
                f_brand,
                f_barcode_text,
            ];
            prepared.push((prefix_folded, search_folded));

            let (name_off, name_len) = push_pool(&mut string_pool, &name);
            let (item_name_off, item_name_len) = push_pool(&mut string_pool, &row.item_name);
            let (barcode_off, barcode_len) = push_pool(&mut string_pool, &row.barcode);

            let stock_uom_idx = uom_interner.intern(&row.stock_uom);
            let item_group_idx = group_interner.intern(&row.item_group);
            let brand_idx = brand_interner.intern(&row.brand);

            let uom_conv_start = uom_conversions.len() as u32;
            for (conv_uom, factor) in row.uom_conversions {
                let conv_idx = uom_interner.intern(&conv_uom);
                uom_conversions.push((conv_idx, factor));
            }
            let uom_conv_len = (uom_conversions.len() as u32 - uom_conv_start) as u16;

            entries.push(CompactItemEntry {
                name_off,
                name_len,
                item_name_off,
                item_name_len,
                barcode_off,
                barcode_len,
                stock_uom_idx,
                item_group_idx,
                brand_idx,
                uom_conv_start,
                uom_conv_len,
            });
        }

        // Drop temporary dedup sets before allocating blobs to minimize peak RSS during build.
        drop(seen_barcodes);
        drop(fold_cache);

        let mut name_sorted_indices: Vec<u32> = (0..entries.len() as u32).collect();
        name_sorted_indices.sort_unstable_by(|&a, &b| {
            let ea = &entries[a as usize];
            let eb = &entries[b as usize];
            slice_pool(&string_pool, ea.name_off, ea.name_len)
                .cmp(slice_pool(&string_pool, eb.name_off, eb.name_len))
        });

        exact_barcodes.sort_unstable_by(|a, b| {
            slice_pool(&exact_barcode_blob, a.off, a.len)
                .cmp(slice_pool(&exact_barcode_blob, b.off, b.len))
        });

        // Choose two unused separator chars: `prefix_sep` for prefix-searchable fields and
        // `sub_sep` for substring-only fields, unifying both indexes into ONE compact blob.
        let mut unused_seps = SEPARATOR_CANDIDATES.into_iter().filter(|&candidate| {
            !prepared
                .iter()
                .any(|(_, sf)| sf.iter().any(|val| val.contains(candidate)))
        });
        let seps = match (unused_seps.next(), unused_seps.next()) {
            (Some(p), Some(s)) => Some((p, s)),
            _ => None,
        };

        let (search_blob, search_starts, search_filter_index, fallback_entries) =
            if let Some((prefix_sep, sub_sep)) = seps {
                let mut s_blob = String::with_capacity(entries.len() * 56);
                let mut s_starts = Vec::with_capacity(entries.len());
                let mut s_filter_index = SearchFilterIndex::for_item_count(entries.len());

                for (item_idx, (pf, sf)) in prepared.iter().enumerate() {
                    s_filter_index.push(item_idx, &search_filter_for_fields(sf));
                    s_starts.push(s_blob.len() as u32);
                    // Prefix-searchable fields: [f_name, f_item_name, f_item_group, f_brand]
                    for field in pf {
                        s_blob.push(prefix_sep);
                        s_blob.push_str(field);
                    }
                    // Substring-only fields: f_item_code (only if != f_name) and f_barcode_text
                    if sf[1] != sf[0] {
                        s_blob.push(sub_sep);
                        s_blob.push_str(&sf[1]);
                    }
                    if !sf[5].is_empty() {
                        s_blob.push(sub_sep);
                        s_blob.push_str(&sf[5]);
                    }
                }
                if !entries.is_empty() {
                    s_blob.push(sub_sep);
                }
                s_blob.shrink_to_fit();
                (s_blob, s_starts, s_filter_index, Vec::new())
            } else {
                let fallback = prepared
                    .into_iter()
                    .map(|(prefix_folded, search_folded)| FallbackSearchEntry {
                        prefix_folded,
                        search_folded,
                    })
                    .collect();
                (String::new(), Vec::new(), SearchFilterIndex::empty(), fallback)
            };

        string_pool.shrink_to_fit();
        entries.shrink_to_fit();
        uom_conversions.shrink_to_fit();
        name_sorted_indices.shrink_to_fit();
        exact_barcode_blob.shrink_to_fit();
        exact_barcodes.shrink_to_fit();

        Self {
            version,
            string_pool,
            uoms: uom_interner.into_vec(),
            groups: group_interner.into_vec(),
            brands: brand_interner.into_vec(),
            uom_conversions,
            entries,
            name_sorted_indices,
            exact_barcode_blob,
            exact_barcodes,
            seps,
            search_blob,
            search_starts,
            search_filter_index,
            fallback_entries,
            rank_cache: std::sync::Mutex::new(RankCache::default()),
        }
    }

    #[inline]
    pub fn has_redis_version(&self) -> bool {
        self.version
            .as_ref()
            .is_some_and(|v| v.redis_version.is_some())
    }

    #[inline]
    pub fn max_item_modified(&self) -> Option<NaiveDateTime> {
        self.version
            .as_ref()
            .and_then(|v| v.db_watermark.max_item_modified)
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[inline]
    pub fn sep(&self) -> Option<char> {
        self.seps.map(|(p, _)| p)
    }

    #[inline]
    pub fn index_of(&self, item_code: &str) -> Option<u32> {
        self.name_sorted_indices
            .binary_search_by(|&idx| self.item_code(idx).cmp(item_code))
            .ok()
            .map(|pos| self.name_sorted_indices[pos])
    }

    #[inline]
    fn exact_barcode_lookup(&self, folded_term: &str) -> Option<u32> {
        self.exact_barcodes
            .binary_search_by(|e| {
                slice_pool(&self.exact_barcode_blob, e.off, e.len).cmp(folded_term)
            })
            .ok()
            .map(|pos| self.exact_barcodes[pos].item_idx)
    }

    #[inline]
    pub fn item_code(&self, idx: u32) -> &str {
        let e = &self.entries[idx as usize];
        slice_pool(&self.string_pool, e.name_off, e.name_len)
    }

    #[inline]
    pub fn item_name(&self, idx: u32) -> &str {
        let e = &self.entries[idx as usize];
        slice_pool(&self.string_pool, e.item_name_off, e.item_name_len)
    }

    #[inline]
    pub fn barcode(&self, idx: u32) -> &str {
        let e = &self.entries[idx as usize];
        slice_pool(&self.string_pool, e.barcode_off, e.barcode_len)
    }

    #[inline]
    pub fn stock_uom(&self, idx: u32) -> &str {
        let e = &self.entries[idx as usize];
        &self.uoms[e.stock_uom_idx as usize]
    }

    #[inline]
    pub fn item_group(&self, idx: u32) -> &str {
        let e = &self.entries[idx as usize];
        &self.groups[e.item_group_idx as usize]
    }

    #[inline]
    pub fn brand(&self, idx: u32) -> &str {
        let e = &self.entries[idx as usize];
        &self.brands[e.brand_idx as usize]
    }

    /// Look up the conversion factor for `(item_idx, uom)` from cached `tabUOM Conversion Detail`.
    pub fn uom_conversion_factor(&self, idx: u32, uom: &str) -> Option<Decimal> {
        let e = &self.entries[idx as usize];
        if self.stock_uom(idx) == uom {
            return Some(Decimal::ONE);
        }
        let start = e.uom_conv_start as usize;
        let end = start + e.uom_conv_len as usize;
        for &(uom_idx, factor) in &self.uom_conversions[start..end] {
            if self.uoms[uom_idx as usize].as_ref() == uom {
                return Some(factor);
            }
        }
        None
    }

    /// Build a zero-leakage `PublicItemRow` stub (rate & actual_qty default 0 until live SQL fills them).
    pub fn public_row_stub(&self, idx: u32) -> PublicItemRow {
        PublicItemRow {
            item_code: self.item_code(idx).to_string(),
            item_name: self.item_name(idx).to_string(),
            stock_uom: self.stock_uom(idx).to_string(),
            barcode: self.barcode(idx).to_string(),
            rate: 0.0,
            actual_qty: 0.0,
        }
    }

    /// Exact 3-tier ranking algorithm matching `khitmee_ops.api.search._ranked_item_codes`.
    ///
    pub fn ranked_indices(&self, folded_term: &str, limit: usize) -> Vec<u32> {
        let cap = (limit.saturating_mul(4)).max(limit);
        if cap == 0 || self.entries.is_empty() {
            return Vec::new();
        }
        if folded_term.is_empty() {
            return (0..self.entries.len().min(cap) as u32).collect();
        }

        let mut ordered: Vec<u32> = Vec::with_capacity(cap.min(64));
        let mut seen_large: Option<HashSet<u32>> = if cap > 128 {
            Some(HashSet::with_capacity(cap.min(256)))
        } else {
            None
        };

        let contains_idx = |idx: u32, ordered: &[u32], seen_large: &Option<HashSet<u32>>| -> bool {
            match seen_large {
                Some(set) => set.contains(&idx),
                None => ordered.contains(&idx),
            }
        };

        let add = |idx: u32, ordered: &mut Vec<u32>, seen_large: &mut Option<HashSet<u32>>| {
            if ordered.len() >= cap {
                return;
            }
            match seen_large {
                Some(set) => {
                    if set.insert(idx) {
                        ordered.push(idx);
                    }
                }
                None => {
                    if !ordered.contains(&idx) {
                        ordered.push(idx);
                    }
                }
            }
        };

        // Tier 1: Exact folded barcode match (first item in `name ASC` order).
        if let Some(idx) = self.exact_barcode_lookup(folded_term) {
            add(idx, &mut ordered, &mut seen_large);
        }

        if let Some((prefix_sep, sub_sep)) = self.seps {
            if folded_term.contains(prefix_sep) || folded_term.contains(sub_sep) {
                return ordered;
            }

            // Tier 2: Prefix match on `(name, item_name, item_group, brand)` up to `limit` distinct items.
            // Use stack buffer for queries up to 252 bytes (zero heap allocation!).
            let sep_len = prefix_sep.len_utf8();
            let needed_len = sep_len + folded_term.len();
            let mut stack_buf = [0u8; 256];
            let heap_needle;
            let prefix_needle: &str = if needed_len <= stack_buf.len() {
                prefix_sep.encode_utf8(&mut stack_buf[..sep_len]);
                stack_buf[sep_len..needed_len].copy_from_slice(folded_term.as_bytes());
                std::str::from_utf8(&stack_buf[..needed_len]).expect("valid UTF-8 prefix needle")
            } else {
                let mut s = String::with_capacity(needed_len);
                s.push(prefix_sep);
                s.push_str(folded_term);
                heap_needle = s;
                &heap_needle
            };

            let mut prefix_matches = 0usize;
            let query_filter = search_filter_for_query(folded_term);
            let mut substring_candidates: Vec<u32> = Vec::with_capacity(cap.min(64));
            let (feature_indices, feature_len) = self.search_filter_index.sorted_features(&query_filter);
            'scan_blocks: for block in 0..self.search_filter_index.blocks {
                let mut matches = self.search_filter_index.matching_word(
                    block,
                    &feature_indices[..feature_len],
                );
                while matches != 0 {
                    let bit = matches.trailing_zeros() as usize;
                    matches &= matches - 1;
                    let item_idx = block * 64 + bit;
                    if item_idx >= self.entries.len() {
                        continue;
                    }
                    if prefix_matches >= limit
                        && ordered.len() + substring_candidates.len() >= cap
                    {
                        break 'scan_blocks;
                    }
                    let start = self.search_starts[item_idx] as usize;
                    let end = self
                        .search_starts
                        .get(item_idx + 1)
                        .map(|&v| v as usize)
                        .unwrap_or(self.search_blob.len());
                    let segment = &self.search_blob[start..end];
                    let idx = item_idx as u32;
                    if prefix_matches < limit && segment.contains(prefix_needle) {
                        if !contains_idx(idx, &ordered, &seen_large) {
                            prefix_matches += 1;
                        }
                        add(idx, &mut ordered, &mut seen_large);
                    } else if substring_candidates.len() < cap
                        && !contains_idx(idx, &ordered, &seen_large)
                        && segment.contains(folded_term)
                    {
                        substring_candidates.push(idx);
                    }
                }
            }
            for idx in substring_candidates {
                if ordered.len() >= cap {
                    break;
                }
                add(idx, &mut ordered, &mut seen_large);
            }
            return ordered;
        }

        // Fallback loop when every candidate separator appeared in catalog text.
        let mut prefix_matches = 0usize;
        for (i, entry) in self.fallback_entries.iter().enumerate() {
            if prefix_matches >= limit {
                break;
            }
            if entry
                .prefix_folded
                .iter()
                .any(|val| val.starts_with(folded_term))
            {
                let idx = i as u32;
                if !contains_idx(idx, &ordered, &seen_large) {
                    prefix_matches += 1;
                }
                add(idx, &mut ordered, &mut seen_large);
            }
        }

        for (i, entry) in self.fallback_entries.iter().enumerate() {
            if ordered.len() >= cap {
                break;
            }
            if entry
                .search_folded
                .iter()
                .any(|val| val.contains(folded_term))
            {
                add(i as u32, &mut ordered, &mut seen_large);
            }
        }

        ordered
    }

    pub fn search_ranking(&self, term: &str, limit: usize) -> Arc<[u32]> {
        let cacheable = !term.is_empty() && term.len() <= 128 && (1..=25).contains(&limit);
        if !cacheable {
            return self.ranked_indices(term, limit).into();
        }

        if let Ok(guard) = self.rank_cache.try_lock()
            && let Some(hit) = guard.get(term, limit)
        {
            return hit;
        }

        let computed: Arc<[u32]> = self.ranked_indices(term, limit).into();

        if let Ok(mut guard) = self.rank_cache.try_lock() {
            guard.insert(term, limit, computed.clone());
        }
        computed
    }

    /// Convenience wrapper returning item codes in exact ranked order.
    pub fn ranked_item_codes(&self, term: &str, limit: usize) -> Vec<String> {
        let folded = fold_text(term);
        self.ranked_indices(&folded, limit)
            .into_iter()
            .map(|idx| self.item_code(idx).to_string())
            .collect()
    }

    /// Exact match to `khitmee_ops.api.search._catalog_item_matches_term`.
    pub fn item_matches_term(&self, idx: u32, folded_term: &str) -> bool {
        if folded_term.is_empty() || (idx as usize) >= self.entries.len() {
            return false;
        }
        if let Some((prefix_sep, sub_sep)) = self.seps {
            if folded_term.contains(prefix_sep) || folded_term.contains(sub_sep) {
                return false;
            }
            let start = self.search_starts[idx as usize] as usize;
            let end = self
                .search_starts
                .get(idx as usize + 1)
                .map(|&v| v as usize)
                .unwrap_or(self.search_blob.len());
            return self.search_blob[start..end].contains(folded_term);
        }
        self.fallback_entries[idx as usize]
            .search_folded
            .iter()
            .any(|v| v.contains(folded_term))
    }

    /// Estimate heap + inline memory footprint in bytes (used in tests & metrics).
    pub fn estimated_memory_bytes(&self) -> usize {
        let interned_bytes = |v: &[Box<str>]| -> usize {
            v.len() * std::mem::size_of::<Box<str>>() + v.iter().map(|s| s.len()).sum::<usize>()
        };

        std::mem::size_of::<Self>()
            + self.string_pool.capacity()
            + interned_bytes(&self.uoms)
            + interned_bytes(&self.groups)
            + interned_bytes(&self.brands)
            + self.uom_conversions.capacity() * std::mem::size_of::<(u16, Decimal)>()
            + self.entries.capacity() * std::mem::size_of::<CompactItemEntry>()
            + self.name_sorted_indices.capacity() * std::mem::size_of::<u32>()
            + self.exact_barcode_blob.capacity()
            + self.exact_barcodes.capacity() * std::mem::size_of::<ExactBarcodeEntry>()
            + self.search_blob.capacity()
            + self.search_starts.capacity() * std::mem::size_of::<u32>()
            + self.search_filter_index.words.capacity() * std::mem::size_of::<u64>()
    }
}

#[inline]
fn search_filter_hash(bytes: &[u8], seed: u64) -> u64 {
    let mut hash = seed;
    for &byte in bytes {
        hash = (hash ^ u64::from(byte)).wrapping_mul(1099511628211);
    }
    hash ^ (hash >> 32)
}

#[inline]
fn set_search_filter_bit(filter: &mut SearchFilter, hash: u64) {
    let bit = (hash as usize) & 255;
    filter[bit / 64] |= 1u64 << (bit % 64);
}

fn add_search_filter_bytes(filter: &mut SearchFilter, bytes: &[u8]) {
    for &byte in bytes {
        let byte_slice = [byte];
        set_search_filter_bit(filter, search_filter_hash(&byte_slice, 0x243f6a8885a308d3));
        set_search_filter_bit(filter, search_filter_hash(&byte_slice, 0x13198a2e03707344));
    }
    for bigram in bytes.windows(2) {
        set_search_filter_bit(filter, search_filter_hash(bigram, 0xcbf29ce484222325));
        set_search_filter_bit(filter, search_filter_hash(bigram, 0x9e3779b97f4a7c15));
    }
    for trigram in bytes.windows(3) {
        set_search_filter_bit(filter, search_filter_hash(trigram, 0x51633e2d1b55a7f9));
    }
}

fn search_filter_for_fields(fields: &[Box<str>; 6]) -> SearchFilter {
    let mut filter = [0u64; 4];
    for field in fields {
        add_search_filter_bytes(&mut filter, field.as_bytes());
    }
    filter
}

fn search_filter_for_query(folded_term: &str) -> SearchFilter {
    let mut filter = [0u64; 4];
    add_search_filter_bytes(&mut filter, folded_term.as_bytes());
    filter
}

impl SearchFilterIndex {
    fn empty() -> Self {
        Self {
            words: Vec::new(),
            blocks: 0,
            feature_counts: [0; 256],
        }
    }

    fn for_item_count(len: usize) -> Self {
        let blocks = len.div_ceil(64);
        Self {
            words: vec![0u64; 256 * blocks],
            blocks,
            feature_counts: [0; 256],
        }
    }

    fn push(&mut self, item_idx: usize, filter: &SearchFilter) {
        let block = item_idx / 64;
        let item_bit = 1u64 << (item_idx % 64);
        for (word_idx, &word) in filter.iter().enumerate() {
            let mut bits = word;
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let feature = word_idx * 64 + bit;
                self.words[feature * self.blocks + block] |= item_bit;
                self.feature_counts[feature] += 1;
            }
        }
    }

    fn sorted_features(&self, filter: &SearchFilter) -> ([u8; 256], usize) {
        let mut features = [0u8; 256];
        let mut len = 0usize;
        for (word_idx, &word) in filter.iter().enumerate() {
            let mut bits = word;
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                features[len] = (word_idx * 64 + bit) as u8;
                len += 1;
            }
        }
        features[..len].sort_unstable_by_key(|&feature| self.feature_counts[feature as usize]);
        (features, len)
    }

    #[inline]
    fn matching_word(&self, block: usize, features: &[u8]) -> u64 {
        let mut word = u64::MAX;
        for &feature in features {
            word &= self.words[feature as usize * self.blocks + block];
            if word == 0 {
                break;
            }
        }
        word
    }
}

#[inline]
fn push_pool(pool: &mut String, s: &str) -> (u32, u16) {
    let off = pool.len() as u32;
    let clamped_len = s.len().min(u16::MAX as usize);
    // Ensure valid UTF-8 boundary if truncated (impossible for ERPNext 140-char fields).
    let mut end = clamped_len;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    pool.push_str(&s[..end]);
    (off, end as u16)
}

#[inline]
fn slice_pool(pool: &str, off: u32, len: u16) -> &str {
    let start = off as usize;
    let end = start + len as usize;
    &pool[start..end]
}

/// Thread-safe, version-validated catalog cache with single-flight rebuild and atomic `Arc` swap.
///
/// Reuses ONE persistent auto-reconnecting Redis `ConnectionManager` and caches the resolved
/// MariaDB database name prefix once (zero per-request TCP handshake or `SELECT DATABASE()`).
pub struct CatalogStore {
    current: RwLock<Option<Arc<CatalogArena>>>,
    rebuild_lock: Mutex<()>,
    redis_client: Option<redis::Client>,
    redis_conn: OnceCell<ConnectionManager>,
    db_prefix_cell: OnceCell<String>,
    configured_db_prefix: Option<String>,
}

impl CatalogStore {
    pub fn new(redis_url: Option<&str>, db_name: Option<&str>) -> Self {
        let redis_client = redis_url.and_then(|url| redis::Client::open(url).ok());
        let configured_db_prefix = db_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        let db_prefix_cell = OnceCell::new();
        if let Some(ref prefix) = configured_db_prefix {
            let _ = db_prefix_cell.set(prefix.clone());
        }
        Self {
            current: RwLock::new(None),
            rebuild_lock: Mutex::new(()),
            redis_client,
            redis_conn: OnceCell::new(),
            db_prefix_cell,
            configured_db_prefix,
        }
    }

    /// Seed the store with a prebuilt arena (for offline unit tests).
    pub fn from_arena(arena: CatalogArena) -> Self {
        Self {
            current: RwLock::new(Some(Arc::new(arena))),
            rebuild_lock: Mutex::new(()),
            redis_client: None,
            redis_conn: OnceCell::new(),
            db_prefix_cell: OnceCell::new(),
            configured_db_prefix: None,
        }
    }

    /// Drop the cached snapshot immediately so the next request rebuilds from MariaDB.
    pub fn invalidate(&self) {
        if let Ok(mut guard) = self.current.write() {
            *guard = None;
        }
    }

    /// Return the currently loaded arena without touching DB/Redis (useful for tests/metrics).
    pub fn cached_snapshot(&self) -> Option<Arc<CatalogArena>> {
        self.current.read().ok().and_then(|g| g.clone())
    }

    pub async fn get_or_refresh(&self, pool: &MySqlPool) -> Result<Arc<CatalogArena>, EngineError> {
        let redis_version = self.fetch_redis_version(pool).await;

        if let Some(existing) = self.cached_snapshot() {
            if let Some(ref existing_stamp) = existing.version {
                if redis_version.is_some() && existing_stamp.redis_version == redis_version {
                    return Ok(existing);
                }
                if redis_version.is_none() && existing_stamp.redis_version.is_none() {
                    let wm = fetch_db_watermark(pool).await?;
                    if existing_stamp.db_watermark == wm {
                        return Ok(existing);
                    }
                }
            }
        }

        // Single-flight rebuild so concurrent misses share one MariaDB load.
        self.rebuild_single_flight(pool, false).await
    }

    /// Force a single-flight reload from MariaDB (called if the piggybacked `MAX(modified)`
    /// watermark in `search_items` detects a raw-SQL `tabItem` edit bypassing Redis).
    pub async fn force_refresh(&self, pool: &MySqlPool) -> Result<Arc<CatalogArena>, EngineError> {
        self.rebuild_single_flight(pool, true).await
    }

    async fn rebuild_single_flight(
        &self,
        pool: &MySqlPool,
        force: bool,
    ) -> Result<Arc<CatalogArena>, EngineError> {
        let _guard = self.rebuild_lock.lock().await;
        let fresh_stamp = self.fetch_full_version_stamp(pool).await?;
        if !force {
            if let Some(existing) = self.cached_snapshot() {
                if existing.version.as_ref() == Some(&fresh_stamp) {
                    return Ok(existing);
                }
            }
        }

        let rows = load_catalog_rows_from_db(pool).await?;
        let arena = Arc::new(CatalogArena::build(rows, Some(fresh_stamp)));
        if let Ok(mut guard) = self.current.write() {
            *guard = Some(arena.clone());
        }
        Ok(arena)
    }

    async fn fetch_full_version_stamp(
        &self,
        pool: &MySqlPool,
    ) -> Result<CatalogVersionStamp, EngineError> {
        let redis_version = self.fetch_redis_version(pool).await;
        let db_watermark = fetch_db_watermark(pool).await?;
        Ok(CatalogVersionStamp {
            redis_version,
            db_watermark,
        })
    }

    async fn fetch_redis_version(&self, pool: &MySqlPool) -> Option<String> {
        let client = self.redis_client.as_ref()?;
        let mut conn = self
            .redis_conn
            .get_or_try_init(|| async { ConnectionManager::new(client.clone()).await })
            .await
            .ok()?
            .clone();

        let db_prefix = self
            .db_prefix_cell
            .get_or_try_init(|| async {
                if let Some(ref configured) = self.configured_db_prefix {
                    return Ok::<String, sqlx::Error>(configured.clone());
                }
                let db: Option<String> = sqlx::query_scalar("SELECT DATABASE()")
                    .fetch_one(pool)
                    .await?;
                Ok(db.unwrap_or_default())
            })
            .await
            .ok()?;

        let key = if db_prefix.is_empty() {
            ITEM_SEARCH_VERSION_KEY.to_string()
        } else {
            format!("{db_prefix}|{ITEM_SEARCH_VERSION_KEY}")
        };
        let raw: Option<Vec<u8>> = conn.get(&key).await.ok()?;
        if let Some(val) = raw.and_then(|bytes| String::from_utf8(bytes).ok()) {
            return Some(val);
        }

        // Seed missing raw Redis version key with nanosecond timestamp via SET NX
        // (exact match to `khitmee_ops.api.search._seed_raw_item_search_version`).
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos().to_string())
            .unwrap_or_else(|_| "1".to_string());
        let _: Result<Option<String>, _> = redis::cmd("SET")
            .arg(&key)
            .arg(&seed)
            .arg("NX")
            .query_async(&mut conn)
            .await;
        let after: Option<Vec<u8>> = conn.get(&key).await.ok()?;
        after
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .or(Some(seed))
    }
}

async fn fetch_db_watermark(pool: &MySqlPool) -> Result<DbCatalogWatermark, EngineError> {
    let watermark = sqlx::query_as::<_, DbCatalogWatermark>(
        r#"
        SELECT
            (SELECT MAX(modified) FROM `tabItem`) AS max_item_modified,
            (SELECT MAX(modified) FROM `tabKhitmee Catalog Tombstone`) AS max_tombstone_modified
        "#,
    )
    .fetch_one(pool)
    .await?;
    Ok(watermark)
}

async fn load_catalog_rows_from_db(pool: &MySqlPool) -> Result<Vec<CatalogSourceRow>, EngineError> {
    let item_rows = sqlx::query_as::<_, DbCatalogRow>(
        r#"
        SELECT
            item.name,
            item.item_code,
            item.item_name,
            item.stock_uom,
            item.item_group,
            item.brand,
            COALESCE(barcode.barcode, '') AS barcode,
            COALESCE(barcode.barcode_text, '') AS barcode_text
        FROM `tabItem` AS item
        LEFT JOIN (
            SELECT
                parent,
                MIN(barcode) AS barcode,
                GROUP_CONCAT(barcode ORDER BY barcode SEPARATOR ' ') AS barcode_text
            FROM `tabItem Barcode`
            WHERE parentfield = 'barcodes'
            GROUP BY parent
        ) AS barcode ON barcode.parent = item.name
        WHERE item.disabled = 0 AND item.has_variants = 0
        ORDER BY item.name ASC
        "#,
    )
    .fetch_all(pool)
    .await?;

    let barcode_rows = sqlx::query_as::<_, DbItemBarcodeRow>(
        r#"
        SELECT parent, barcode
        FROM `tabItem Barcode`
        WHERE parentfield = 'barcodes'
        ORDER BY parent ASC, barcode ASC
        "#,
    )
    .fetch_all(pool)
    .await?;

    let uom_rows = sqlx::query_as::<_, DbUomConversionRow>(
        r#"
        SELECT parent, uom, conversion_factor
        FROM `tabUOM Conversion Detail`
        WHERE parenttype = 'Item'
        ORDER BY parent ASC, idx ASC
        "#,
    )
    .fetch_all(pool)
    .await?;

    let mut barcode_map: HashMap<String, Vec<String>> = HashMap::new();
    for row in barcode_rows {
        if let (Some(parent), Some(barcode)) = (row.parent, row.barcode)
            && !barcode.is_empty()
        {
            barcode_map.entry(parent).or_default().push(barcode);
        }
    }

    let mut uom_map: HashMap<String, Vec<(String, Decimal)>> = HashMap::new();
    for u in uom_rows {
        if let (Some(parent), Some(uom)) = (u.parent, u.uom) {
            uom_map
                .entry(parent)
                .or_default()
                .push((uom, u.conversion_factor));
        }
    }

    let mut out = Vec::with_capacity(item_rows.len());
    for row in item_rows {
        let uom_conversions = uom_map.remove(&row.name).unwrap_or_default();
        let barcodes = barcode_map.remove(&row.name).unwrap_or_default();
        let item_code = row.item_code.unwrap_or_else(|| row.name.clone());
        out.push(CatalogSourceRow {
            name: row.name,
            item_code,
            item_name: row.item_name.unwrap_or_default(),
            stock_uom: row.stock_uom.unwrap_or_default(),
            item_group: row.item_group.unwrap_or_default(),
            brand: row.brand.unwrap_or_default(),
            barcode: row.barcode.unwrap_or_default(),
            barcode_text: row.barcode_text.unwrap_or_default(),
            barcodes,
            uom_conversions,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(
        name: &str,
        item_name: &str,
        item_group: &str,
        brand: &str,
        barcode: &str,
        barcode_text: &str,
    ) -> CatalogSourceRow {
        CatalogSourceRow {
            name: name.to_string(),
            item_code: name.to_string(),
            item_name: item_name.to_string(),
            stock_uom: "Nos".to_string(),
            item_group: item_group.to_string(),
            brand: brand.to_string(),
            barcode: barcode.to_string(),
            barcode_text: barcode_text.to_string(),
            barcodes: test_barcodes(barcode, barcode_text),
            uom_conversions: Vec::new(),
        }
    }

    fn test_barcodes(barcode: &str, barcode_text: &str) -> Vec<String> {
        let mut barcodes: Vec<String> = barcode_text
            .split_whitespace()
            .map(str::to_string)
            .collect();
        if !barcode.is_empty() && !barcodes.iter().any(|value| value == barcode) {
            barcodes.insert(0, barcode.to_string());
        }
        barcodes
    }

    fn naive_ranked_item_codes(rows: &[CatalogSourceRow], term: &str, limit: usize) -> Vec<String> {
        let mut exact_barcode_map: HashMap<String, String> = HashMap::new();
        let mut entries = Vec::new();
        for r in rows {
            for bc in exact_barcode_values(r) {
                let f = fold_text(bc);
                if !f.is_empty() {
                    exact_barcode_map.entry(f).or_insert_with(|| r.name.clone());
                }
            }
            entries.push((
                r.name.clone(),
                [
                    fold_text(&r.name),
                    fold_text(&r.item_name),
                    fold_text(&r.item_group),
                    fold_text(&r.brand),
                ],
                [
                    fold_text(&r.name),
                    fold_text(&r.item_code),
                    fold_text(&r.item_name),
                    fold_text(&r.item_group),
                    fold_text(&r.brand),
                    fold_text(&r.barcode_text),
                ],
            ));
        }
        let folded = fold_text(term);
        let cap = (limit * 4).max(limit);
        if folded.is_empty() {
            return entries.into_iter().take(cap).map(|e| e.0).collect();
        }
        let mut ordered = Vec::new();
        let mut seen = HashSet::new();
        if let Some(code) = exact_barcode_map.get(&folded)
            && ordered.len() < cap
            && seen.insert(code.clone())
        {
            ordered.push(code.clone());
        }
        let mut prefix_matches = 0;
        for (name, pf, _) in &entries {
            if prefix_matches >= limit {
                break;
            }
            if pf.iter().any(|v| v.starts_with(&folded)) {
                if !seen.contains(name) {
                    prefix_matches += 1;
                }
                if ordered.len() < cap && seen.insert(name.clone()) {
                    ordered.push(name.clone());
                }
            }
        }
        for (name, _, sf) in &entries {
            if ordered.len() >= cap {
                break;
            }
            if sf.iter().any(|v| v.contains(&folded))
                && ordered.len() < cap
                && seen.insert(name.clone())
            {
                ordered.push(name.clone());
            }
        }
        ordered
    }

    #[test]
    fn ranking_is_exact_barcode_then_prefix_then_substring() {
        let arena = CatalogArena::build(
            vec![
                row("A-PREFIX", "Red Hammer", "Tools", "Brand", "111", "111"),
                row("B-SUBSTRING", "Large Red Nail", "Tools", "Brand", "222", "222"),
                row("C-EXACT", "Other", "Tools", "Brand", "red", "red"),
            ],
            None,
        );
        assert_eq!(
            arena.ranked_item_codes("red", 10),
            vec!["C-EXACT", "A-PREFIX", "B-SUBSTRING"]
        );
    }

    #[test]
    fn barcode_containing_a_space_does_not_steal_another_items_exact_match() {
        let mut pad = row("A-PAD", "Pad", "Tools", "Brand", "111 222", "111 222");
        pad.barcodes = vec!["111 222".to_string()];
        let pen = row("Z-PEN", "Pen", "Tools", "Brand", "222", "222");

        let arena = CatalogArena::build(vec![pad, pen], None);

        assert_eq!(arena.ranked_item_codes("222", 10)[0], "Z-PEN");
        assert_eq!(arena.ranked_item_codes("111 222", 10), vec!["A-PAD"]);
    }

    #[test]
    fn ranking_ties_preserve_name_asc_and_prefix_limit_cap() {
        let arena = CatalogArena::build(
            vec![
                row("ITEM-01", "Alpha One", "Tools", "Acme", "1001", "1001"),
                row("ITEM-02", "Alpha Two", "Tools", "Acme", "1002", "1002"),
                row("ITEM-03", "Alpha Three", "Tools", "Acme", "1003", "1003"),
                row("ITEM-04", "Big Alpha Four", "Tools", "Acme", "1004", "1004"),
                row("ITEM-05", "Other", "Tools", "Acme", "alpha", "alpha"),
            ],
            None,
        );
        // limit=2 -> cap=8:
        // Tier 1: ITEM-05 (exact barcode)
        // Tier 2: ITEM-01, ITEM-02 (prefix limit=2 stops before ITEM-03!)
        // Tier 3: ITEM-03, ITEM-04 (substring picks up ITEM-03 & ITEM-04 in name ASC order!)
        assert_eq!(
            arena.ranked_item_codes("alpha", 2),
            vec!["ITEM-05", "ITEM-01", "ITEM-02", "ITEM-03", "ITEM-04"]
        );
    }

    #[test]
    fn like_wildcards_percent_and_underscore_are_literal() {
        let arena = CatalogArena::build(
            vec![
                row("A", "10% discount", "G", "B", "", ""),
                row("B", "plain", "G", "B", "", ""),
                row("C", "under_score", "G", "B", "", ""),
            ],
            None,
        );
        assert_eq!(arena.ranked_item_codes("%", 10), vec!["A"]);
        assert_eq!(arena.ranked_item_codes("_", 10), vec!["C"]);
    }

    #[test]
    fn myanmar_unicode_and_digits_search_matches() {
        let arena = CatalogArena::build(
            vec![
                row(
                    "KM-00327",
                    "Phsar Select Baby Care 00327 မြန်မာ",
                    "Baby Care",
                    "Phsar Select",
                    "8850000327",
                    "8850000327",
                ),
                row("KM-00328", "Other Item", "Snacks", "Other", "8850000328", "8850000328"),
            ],
            None,
        );
        assert_eq!(arena.ranked_item_codes("မြန်မာ", 10), vec!["KM-00327"]);
        assert_eq!(arena.ranked_item_codes("၀၀၃၂၇", 10), vec!["KM-00327"]);
        assert_eq!(arena.ranked_item_codes("မရှိသောကုန်ပစ္စည်း", 10), Vec::<String>::new());
    }

    #[test]
    fn all_separator_chars_use_fallback_loop_with_parity() {
        let all_seps = "\x1f\x1e\x1d\x1c\u{fdd0}\u{fdd1}";
        let arena = CatalogArena::build(
            vec![row(
                "SEP-ITEM",
                &format!("contains {all_seps} every separator"),
                "G",
                "B",
                "",
                "",
            )],
            None,
        );
        assert!(arena.sep().is_none());
        assert_eq!(arena.ranked_item_codes("\x1f", 10), vec!["SEP-ITEM"]);
        assert_eq!(arena.ranked_item_codes("separator", 10), vec!["SEP-ITEM"]);
        assert_eq!(arena.ranked_item_codes("contains", 10), vec!["SEP-ITEM"]);
    }

    #[test]
    fn separator_in_term_has_no_blob_matches_when_unused() {
        let arena = CatalogArena::build(
            vec![row("A-PREFIX", "Red Hammer", "Tools", "Brand", "111", "111")],
            None,
        );
        let sep = arena.sep().expect("separator should be selected");
        assert_eq!(
            arena.ranked_item_codes(&format!("red{sep}"), 10),
            Vec::<String>::new()
        );
    }

    #[test]
    fn memory_footprint_for_15k_and_20k_skus_stays_under_budget() {
        let groups = ["Beverages", "Snacks", "Baby Care", "Household", "Personal Care"];
        let brands = ["Phsar Select", "Angkor Best", "Golden Star", "Royal Choice", "Khit Me"];
        let make_rows = |n: usize| -> Vec<CatalogSourceRow> {
            (0..n)
                .map(|i| CatalogSourceRow {
                    name: format!("KM-{i:05}"),
                    item_code: format!("KM-{i:05}"),
                    item_name: format!("{} {} {i:05}", brands[i % brands.len()], groups[i % groups.len()]),
                    stock_uom: "Nos".to_string(),
                    item_group: groups[i % groups.len()].to_string(),
                    brand: brands[i % brands.len()].to_string(),
                    barcode: format!("8850000{i:05}"),
                    barcode_text: format!("8850000{i:05}"),
                    barcodes: vec![format!("8850000{i:05}")],
                    uom_conversions: vec![("Box".to_string(), Decimal::from(12))],
                })
                .collect()
        };

        let arena_15k = CatalogArena::build(make_rows(15_000), None);
        let bytes_15k = arena_15k.estimated_memory_bytes();
        println!("15k SKU arena bytes: {bytes_15k} ({:.2} MiB)", bytes_15k as f64 / (1024.0 * 1024.0));
        assert!(
            bytes_15k < 4 * 1024 * 1024,
            "15k SKU arena took {bytes_15k} bytes (> 4 MiB)"
        );

        let arena_20k = CatalogArena::build(make_rows(20_000), None);
        let bytes_20k = arena_20k.estimated_memory_bytes();
        println!("20k SKU arena bytes: {bytes_20k} ({:.2} MiB)", bytes_20k as f64 / (1024.0 * 1024.0));
        assert!(
            bytes_20k < 5 * 1024 * 1024,
            "20k SKU arena took {bytes_20k} bytes (> 5 MiB)"
        );
        assert_eq!(arena_20k.index_of("KM-19999"), Some(19_999));
        assert_eq!(arena_20k.ranked_item_codes("885000019999", 5), vec!["KM-19999"]);
    }


    #[test]
    fn bloom_prefix_tier_checks_later_fields_after_inner_substring_hit() {
        let arena = CatalogArena::build(
            vec![
                row("A-ZQ-EARLY", "plain", "G", "B", "", ""),
                row("B-ZQ-TARGET", "q target", "G", "B", "", ""),
            ],
            None,
        );
        assert_eq!(arena.ranked_item_codes("q", 1), vec!["B-ZQ-TARGET", "A-ZQ-EARLY"]);
    }

    #[test]
    fn bloom_exact_barcode_prefix_duplicate_does_not_consume_prefix_limit() {
        let rows = vec![
            row("A-EXACT", "q exact", "G", "B", "q", "q"),
            row("B-SUB", "xxq", "G", "B", "", ""),
            row("C-PREFIX", "q one", "G", "B", "", ""),
            row("D-PREFIX", "q two", "G", "B", "", ""),
        ];
        let arena = CatalogArena::build(rows.clone(), None);
        assert_eq!(
            arena.ranked_item_codes("q", 2),
            vec!["A-EXACT", "C-PREFIX", "D-PREFIX", "B-SUB"]
        );
        assert_eq!(
            arena.ranked_item_codes("q", 2),
            naive_ranked_item_codes(&rows, "q", 2)
        );
    }
    #[test]
    fn bloom_ranking_matches_naive_loop_across_generated_differential_corpus() {
        let groups = ["Beverages", "Snacks", "Baby Care", "Household", "Personal Care"];
        let brands = ["Phsar Select", "Angkor Best", "Golden Star", "Royal Choice", "Khit Me"];
        let rows: Vec<CatalogSourceRow> = (0..180usize)
            .map(|i| {
                let name = format!("D-{i:05}");
                let item_code = if i % 11 == 0 {
                    format!("ALT-{i:05}")
                } else {
                    name.clone()
                };
                let mut item_name = format!(
                    "{} {} {i:05}",
                    brands[i % brands.len()],
                    groups[(i + 1) % groups.len()]
                );
                if i % 13 == 0 {
                    item_name.push_str(" မြန်မာ");
                }
                if i % 17 == 0 {
                    item_name.push_str(" Éclair");
                }
                if i % 19 == 0 {
                    item_name.push_str(" カタカナ");
                }
                if i % 23 == 0 {
                    item_name.push_str(" 10%_special");
                }
                let barcode = if i % 7 == 0 {
                    String::new()
                } else {
                    format!("98{i:010}")
                };
                let barcode_text = match i % 9 {
                    0 => format!("{barcode} XBC{:03}", i % 97),
                    1 => format!("OMITTED{:05}", i),
                    2 => String::new(),
                    _ => barcode.clone(),
                };
                CatalogSourceRow {
                    name,
                    item_code,
                    item_name,
                    stock_uom: "Nos".to_string(),
                    item_group: groups[(i + 2) % groups.len()].to_string(),
                    brand: brands[(i + 3) % brands.len()].to_string(),
                    barcodes: test_barcodes(&barcode, &barcode_text),
                    barcode,
                    barcode_text,
                    uom_conversions: Vec::new(),
                }
            })
            .collect();
        let arena = CatalogArena::build(rows.clone(), None);
        assert!(arena.sep().is_some());

        let mut terms = vec![
            "".to_string(),
            "d".to_string(),
            "d-".to_string(),
            "00".to_string(),
            "00042".to_string(),
            "phsar select".to_string(),
            "beverage".to_string(),
            "eclair".to_string(),
            "éclair".to_string(),
            "မြန်မာ".to_string(),
            "၀၀၀၄၂".to_string(),
            "カタカナ".to_string(),
            "かたかな".to_string(),
            "10%_".to_string(),
            "%".to_string(),
            "_".to_string(),
            "zz-no-hit".to_string(),
            "omitted00001".to_string(),
            "xbc".to_string(),
            "alt-00000".to_string(),
        ];
        for i in (0..rows.len()).step_by(23) {
            terms.push(format!("{i:05}"));
            terms.push(format!("alt-{i:05}"));
            terms.push(format!("98{i:010}"));
        }

        for term in terms {
            for limit in [1, 2, 5, 15, 25] {
                assert_eq!(
                    arena.ranked_item_codes(&term, limit),
                    naive_ranked_item_codes(&rows, &term, limit),
                    "mismatch for term={term:?} limit={limit}"
                );
            }
        }
    }

    #[test]
    fn store_invalidation_clears_cached_snapshot() {
        let arena = CatalogArena::build(
            vec![row("KM-00001", "Tea", "Beverages", "Brand", "111", "111")],
            None,
        );
        let store = CatalogStore::from_arena(arena);
        assert!(store.cached_snapshot().is_some());
        store.invalidate();
        assert!(store.cached_snapshot().is_none());
    }

    #[test]
    fn dual_separator_unified_blob_matches_naive_loop_differential_corpus() {
        let rows = vec![
            CatalogSourceRow {
                name: "I-01".into(),
                item_code: "ALT-CODE-1".into(),
                item_name: "Red Éclair 10%".into(),
                stock_uom: "Nos".into(),
                item_group: "Tools".into(),
                brand: "Angkor".into(),
                barcode: "bc-red".into(),
                barcode_text: "bc-red extra_bc".into(),
                barcodes: vec!["bc-red".into(), "extra_bc".into()],
                uom_conversions: vec![],
            },
            CatalogSourceRow {
                name: "I-02".into(),
                item_code: "I-02".into(),
                item_name: "Big red hammer".into(),
                stock_uom: "Nos".into(),
                item_group: "Red Group".into(),
                brand: "Straße".into(),
                barcode: "ALT-CODE-1".into(),
                barcode_text: "ALT-CODE-1".into(),
                barcodes: vec!["ALT-CODE-1".into()],
                uom_conversions: vec![],
            },
            CatalogSourceRow {
                name: "I-03".into(),
                item_code: "I-03".into(),
                item_name: "Plain item မြန်မာ ၀၁၂".into(),
                stock_uom: "Nos".into(),
                item_group: "Misc".into(),
                brand: "Brand".into(),
                barcode: "red".into(),
                barcode_text: "red".into(),
                barcodes: vec!["red".into()],
                uom_conversions: vec![],
            },
        ];

        let arena = CatalogArena::build(rows.clone(), None);
        for term in [
            "red",
            "alt-code",
            "ALT-CODE-1",
            "eclair",
            "straße",
            "strasse",
            "%",
            "_",
            "extra_bc",
            "012",
            "မြန်မာ",
            "",
        ] {
            for limit in [1, 2, 5, 15] {
                assert_eq!(
                    arena.ranked_item_codes(term, limit),
                    naive_ranked_item_codes(&rows, term, limit),
                    "mismatch for term={term:?} limit={limit}"
                );
            }
        }
    }
}
