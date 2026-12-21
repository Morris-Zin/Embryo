use std::sync::{Arc, OnceLock, RwLock};

use khitmee_proto::EngineError;
use khitmee_proto::wire::{CustomerRowDto, SearchCustomersResponse};
use sqlx::{MySqlPool, Row};
use tokio::sync::Mutex;

use crate::folding::fold_text;

pub const DEFAULT_CUSTOMER_PAGE_LENGTH: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomerWatermark {
    pub count: i64,
    pub max_modified: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CustomerSourceRow {
    pub name: String,
    pub customer_name: String,
    pub customer_group: Option<String>,
    pub territory: Option<String>,
    pub default_currency: Option<String>,
}

#[derive(Debug, Clone, Copy)]
struct CompactCustomerEntry {
    group_idx: u16,
    territory_idx: u16,
    currency_idx: u16,
}

#[derive(Debug, Clone, Copy)]
struct CompressedStringEntry {
    suffix_off: u32,
    suffix_len: u16,
    prefix_len: u16,
}

#[derive(Debug)]
struct CompressedStringColumn {
    pool: String,
    entries: Vec<CompressedStringEntry>,
}

const COMPRESSED_STRING_BLOCK_LEN: usize = 32;
const INDEXED_ASCII_BYTE_KINDS: usize = 36;

impl CompressedStringColumn {
    fn build<'a>(values: impl ExactSizeIterator<Item = &'a str> + Clone) -> Self {
        let mut pool = String::with_capacity(values.clone().map(str::len).sum::<usize>() / 2);
        let mut entries = Vec::with_capacity(values.len());
        let mut previous = "";
        for (index, value) in values.enumerate() {
            let value = truncated_pool_str(value);
            let prefix_len = if index % COMPRESSED_STRING_BLOCK_LEN == 0 {
                0
            } else {
                common_prefix_len(previous, value)
            };
            let suffix = &value[prefix_len..];
            let (suffix_off, suffix_len) = push_pool(&mut pool, suffix);
            entries.push(CompressedStringEntry {
                suffix_off,
                suffix_len,
                prefix_len: prefix_len as u16,
            });
            previous = value;
        }
        pool.shrink_to_fit();
        entries.shrink_to_fit();
        Self { pool, entries }
    }

    fn materialize_into(&self, index: usize, out: &mut String, state: &mut usize) {
        if state.checked_add(1) == Some(index) && !index.is_multiple_of(COMPRESSED_STRING_BLOCK_LEN)
        {
            self.append_entry(index, out);
        } else {
            out.clear();
            let block_start = index - (index % COMPRESSED_STRING_BLOCK_LEN);
            for row in block_start..=index {
                self.append_entry(row, out);
            }
        }
        *state = index;
    }

    #[inline]
    fn append_entry(&self, index: usize, out: &mut String) {
        let entry = self.entries[index];
        out.truncate(entry.prefix_len as usize);
        out.push_str(slice_pool(&self.pool, entry.suffix_off, entry.suffix_len));
    }

    fn estimated_memory_bytes(&self) -> usize {
        self.pool.capacity()
            + self.entries.capacity() * std::mem::size_of::<CompressedStringEntry>()
    }
}

/// Immutable, `Arc`-shared compact customer catalog sorted in MariaDB `ORDER BY customer_name ASC` order.
#[derive(Debug)]
pub struct CustomerArena {
    pub watermark: Option<CustomerWatermark>,
    names: CompressedStringColumn,
    customer_names: CompressedStringColumn,
    groups: Vec<Box<str>>,
    territories: Vec<Box<str>>,
    currencies: Vec<Box<str>>,
    entries: Vec<CompactCustomerEntry>,
    search_index: OnceLock<CustomerSearchIndex>,
}

#[derive(Debug)]
struct CustomerSearchIndex {
    ascii_byte_rows: Vec<u64>,
    ngrams: Vec<u64>,
    bigrams: Vec<u32>,
}

impl CustomerSearchIndex {
    fn build(names: &CompressedStringColumn) -> Self {
        let len = names.entries.len();
        let words = len.div_ceil(64);
        let mut ascii_byte_rows = vec![0; INDEXED_ASCII_BYTE_KINDS * words];
        let mut ngrams = Vec::with_capacity(len);
        let mut bigrams = Vec::with_capacity(len);
        let mut name = String::new();
        let mut previous = usize::MAX;
        for row in 0..len {
            names.materialize_into(row, &mut name, &mut previous);
            let folded = fold_text(&name);
            let folded = truncated_pool_str(&folded);
            for byte in folded.bytes() {
                if let Some(index) = indexed_ascii_byte(byte) {
                    ascii_byte_rows[index * words + row / 64] |= 1 << (row % 64);
                }
            }
            ngrams.push(ngram_mask(folded));
            bigrams.push(bigram_mask32(folded));
        }
        Self {
            ascii_byte_rows,
            ngrams,
            bigrams,
        }
    }

    fn may_match(&self, row: usize, ngrams: u64, bigrams: u32) -> bool {
        self.ngrams[row] & ngrams == ngrams && self.bigrams[row] & bigrams == bigrams
    }
}

impl CustomerArena {
    pub fn build(rows: Vec<CustomerSourceRow>, watermark: Option<CustomerWatermark>) -> Self {
        let names = CompressedStringColumn::build(rows.iter().map(|row| row.name.as_str()));
        let customer_names = CompressedStringColumn::build(rows.iter().map(|row| {
            if row.customer_name.is_empty() {
                row.name.as_str()
            } else {
                row.customer_name.as_str()
            }
        }));
        let mut groups: Vec<Box<str>> = Vec::new();
        let mut territories: Vec<Box<str>> = Vec::new();
        let mut currencies: Vec<Box<str>> = Vec::new();
        let mut entries = Vec::with_capacity(rows.len());

        let intern_opt = |table: &mut Vec<Box<str>>, val: Option<&str>| -> u16 {
            let Some(s) = val else {
                return u16::MAX;
            };
            if let Some(pos) = table.iter().position(|existing| existing.as_ref() == s) {
                return pos as u16;
            }
            let idx = table.len().min((u16::MAX - 1) as usize) as u16;
            if (idx as usize) == table.len() {
                table.push(s.into());
            }
            idx
        };

        for row in rows {
            let group_idx = intern_opt(&mut groups, row.customer_group.as_deref());
            let territory_idx = intern_opt(&mut territories, row.territory.as_deref());
            let currency_idx = intern_opt(&mut currencies, row.default_currency.as_deref());

            entries.push(CompactCustomerEntry {
                group_idx,
                territory_idx,
                currency_idx,
            });
        }

        groups.shrink_to_fit();
        territories.shrink_to_fit();
        currencies.shrink_to_fit();
        entries.shrink_to_fit();

        Self {
            watermark,
            names,
            customer_names,
            groups,
            territories,
            currencies,
            entries,
            search_index: OnceLock::new(),
        }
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
    fn to_dto(
        &self,
        index: usize,
        entry: &CompactCustomerEntry,
        cname: &str,
        name_out: &mut String,
        name_state: &mut usize,
    ) -> CustomerRowDto {
        self.names.materialize_into(index, name_out, name_state);
        CustomerRowDto {
            name: name_out.clone(),
            customer_name: cname.to_string(),
            customer_group: if entry.group_idx == u16::MAX {
                None
            } else {
                Some(self.groups[entry.group_idx as usize].to_string())
            },
            territory: if entry.territory_idx == u16::MAX {
                None
            } else {
                Some(self.territories[entry.territory_idx as usize].to_string())
            },
            default_currency: if entry.currency_idx == u16::MAX {
                None
            } else {
                Some(self.currencies[entry.currency_idx as usize].to_string())
            },
        }
    }

    fn indexed_ascii_page(
        &self,
        search_index: &CustomerSearchIndex,
        indexed_mask: u64,
        needle: &str,
        needle_mask: u64,
        needle_bigram_mask: u32,
        start: usize,
        page_length: usize,
    ) -> SearchCustomersResponse {
        let exact_indexed = needle.len() == 1;
        let row_words = self.entries.len().div_ceil(64);
        let mut customers = Vec::with_capacity(page_length);
        let mut matched_so_far = 0usize;
        let mut has_more = false;
        let mut cname = String::new();
        let mut name = String::new();
        let mut cname_state = usize::MAX;
        let mut name_state = usize::MAX;

        'scan: for word_index in 0..row_words {
            let mut bits = u64::MAX;
            let mut remaining_indexed = indexed_mask;
            while remaining_indexed != 0 && bits != 0 {
                let byte_index = remaining_indexed.trailing_zeros() as usize;
                bits &= search_index.ascii_byte_rows[byte_index * row_words + word_index];
                remaining_indexed &= remaining_indexed - 1;
            }
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let index = word_index * 64 + bit;
                if index >= self.entries.len() {
                    break 'scan;
                }
                let entry = &self.entries[index];
                if !exact_indexed {
                    if !search_index.may_match(index, needle_mask, needle_bigram_mask) {
                        continue;
                    }
                    self.customer_names
                        .materialize_into(index, &mut cname, &mut cname_state);
                    if !contains_folded(&cname, needle) {
                        continue;
                    }
                }
                if matched_so_far < start {
                    matched_so_far += 1;
                    continue;
                }
                if customers.len() < page_length {
                    if exact_indexed {
                        self.customer_names
                            .materialize_into(index, &mut cname, &mut cname_state);
                    }
                    customers.push(self.to_dto(index, entry, &cname, &mut name, &mut name_state));
                } else {
                    has_more = true;
                    break 'scan;
                }
            }
        }

        SearchCustomersResponse {
            next_start: start + customers.len(),
            customers,
            has_more,
        }
    }

    fn unfiltered_page(&self, start: usize, page_length: usize) -> SearchCustomersResponse {
        if start >= self.entries.len() {
            return SearchCustomersResponse {
                customers: Vec::new(),
                next_start: start,
                has_more: false,
            };
        }
        let end = (start + page_length).min(self.entries.len());
        let has_more = self.entries.len() > end;
        let mut customers = Vec::with_capacity(end - start);
        let mut cname = String::new();
        let mut name = String::new();
        let mut cname_state = usize::MAX;
        let mut name_state = usize::MAX;
        for index in start..end {
            let entry = &self.entries[index];
            self.customer_names
                .materialize_into(index, &mut cname, &mut cname_state);
            customers.push(self.to_dto(index, entry, &cname, &mut name, &mut name_state));
        }
        let next_start = start + customers.len();
        SearchCustomersResponse {
            customers,
            next_start,
            has_more,
        }
    }

    /// Exact pagination & case-insensitive substring match matching
    /// `khitmee_ops.api.search._customer_page` (`ORDER BY customer_name ASC`, `LIKE '%q%'`).
    pub fn search_page(
        &self,
        query: Option<&str>,
        start: usize,
        raw_page_length: usize,
    ) -> SearchCustomersResponse {
        let page_length = if raw_page_length == 0 {
            DEFAULT_CUSTOMER_PAGE_LENGTH
        } else {
            raw_page_length.clamp(1, 100)
        };

        let trimmed_q = query.map(str::trim).filter(|s| !s.is_empty());
        if trimmed_q.is_none() {
            return self.unfiltered_page(start, page_length);
        }

        let needle = fold_text(trimmed_q.unwrap());
        if needle.is_empty() {
            return self.unfiltered_page(start, page_length);
        }
        let search_index = self
            .search_index
            .get_or_init(|| CustomerSearchIndex::build(&self.customer_names));
        let indexed_mask = indexed_ascii_byte_mask(&needle);
        if indexed_mask != 0 && (needle.len() == 1 || indexed_mask.count_ones() > 1) {
            let (needle_mask, needle_bigram_mask) = if needle.len() == 1 {
                (0, 0)
            } else {
                (ngram_mask(&needle), bigram_mask32(&needle))
            };
            return self.indexed_ascii_page(
                search_index,
                indexed_mask,
                &needle,
                needle_mask,
                needle_bigram_mask,
                start,
                page_length,
            );
        }
        let needle_mask = ngram_mask(&needle);
        let needle_bigram_mask = bigram_mask32(&needle);
        let mut customers = Vec::with_capacity(page_length);
        let mut matched_so_far = 0usize;
        let mut has_more = false;

        let mut cname = String::new();
        let mut name = String::new();
        let mut cname_state = usize::MAX;
        let mut name_state = usize::MAX;
        for (index, entry) in self.entries.iter().enumerate() {
            if !search_index.may_match(index, needle_mask, needle_bigram_mask) {
                continue;
            }
            self.customer_names
                .materialize_into(index, &mut cname, &mut cname_state);
            if !contains_folded(&cname, &needle) {
                continue;
            }
            if matched_so_far < start {
                matched_so_far += 1;
                continue;
            }
            if customers.len() < page_length {
                customers.push(self.to_dto(index, entry, &cname, &mut name, &mut name_state));
            } else {
                has_more = true;
                break;
            }
        }

        let next_start = start + customers.len();
        SearchCustomersResponse {
            customers,
            next_start,
            has_more,
        }
    }

    pub fn estimated_memory_bytes(&self) -> usize {
        let table_bytes = |v: &[Box<str>]| -> usize {
            std::mem::size_of_val(v) + v.iter().map(|s| s.len()).sum::<usize>()
        };
        std::mem::size_of::<Self>()
            + self.names.estimated_memory_bytes()
            + self.customer_names.estimated_memory_bytes()
            + table_bytes(&self.groups)
            + table_bytes(&self.territories)
            + table_bytes(&self.currencies)
            + self.entries.capacity() * std::mem::size_of::<CompactCustomerEntry>()
            + self.search_index.get().map_or(0, |idx| {
                (idx.ascii_byte_rows.capacity() + idx.ngrams.capacity())
                    * std::mem::size_of::<u64>()
                    + idx.bigrams.capacity() * std::mem::size_of::<u32>()
            })
    }
}

fn common_prefix_len(previous: &str, value: &str) -> usize {
    let previous = previous.as_bytes();
    let value_bytes = value.as_bytes();
    let mut len = 0usize;
    while len < previous.len() && len < value_bytes.len() && previous[len] == value_bytes[len] {
        len += 1;
    }
    while len > 0 && !value.is_char_boundary(len) {
        len -= 1;
    }
    len
}

fn truncated_pool_str(s: &str) -> &str {
    let mut end = s.len().min(u16::MAX as usize);
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

#[inline]
fn push_pool(pool: &mut String, s: &str) -> (u32, u16) {
    let off = pool.len() as u32;
    let truncated = truncated_pool_str(s);
    pool.push_str(truncated);
    (off, truncated.len() as u16)
}

#[inline]
fn slice_pool(pool: &str, off: u32, len: u16) -> &str {
    let start = off as usize;
    let end = start + len as usize;
    &pool[start..end]
}

fn indexed_ascii_byte(byte: u8) -> Option<usize> {
    match byte {
        b'0'..=b'9' => Some((byte - b'0') as usize),
        b'a'..=b'z' => Some(10 + (byte - b'a') as usize),
        _ => None,
    }
}

fn indexed_ascii_byte_mask(text: &str) -> u64 {
    let mut mask = 0u64;
    for &byte in text.as_bytes() {
        if let Some(byte_index) = indexed_ascii_byte(byte) {
            mask |= 1u64 << byte_index;
        }
    }
    mask
}

fn ngram_mask(text: &str) -> u64 {
    let bytes = text.as_bytes();
    let mut mask = 0u64;
    for &byte in bytes {
        mask |= ngram_bit(&[byte]);
    }
    for pair in bytes.windows(2) {
        mask |= ngram_bit(pair);
    }
    mask
}

fn ngram_bit(bytes: &[u8]) -> u64 {
    let mut hash =
        0xcbf2_9ce4_8422_2325u64 ^ (bytes.len() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    for &byte in bytes {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash ^= hash >> 32;
    1u64 << (hash & 63)
}

fn bigram_mask32(text: &str) -> u32 {
    let mut mask = 0u32;
    for pair in text.as_bytes().windows(2) {
        let mut hash = 0x811c_9dc5u32;
        for &byte in pair {
            hash ^= byte as u32;
            hash = hash.wrapping_mul(0x0100_0193);
        }
        hash ^= hash >> 16;
        mask |= 1u32 << (hash & 31);
    }
    mask
}

fn contains_folded(cname: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if cname.is_ascii() && needle.is_ascii() {
        contains_ascii_case_insensitive(cname, needle)
    } else {
        let folded = fold_text(cname);
        truncated_pool_str(&folded).contains(needle)
    }
}

fn contains_ascii_case_insensitive(haystack: &str, needle: &str) -> bool {
    let haystack = haystack.as_bytes();
    let needle = needle.as_bytes();
    if needle.is_empty() {
        return true;
    }
    if needle.len() > haystack.len() {
        return false;
    }

    let first = needle[0].to_ascii_lowercase();
    let last_start = haystack.len() - needle.len();
    let mut offset = 0usize;
    while offset <= last_start {
        let Some(pos) = haystack[offset..=last_start]
            .iter()
            .position(|&byte| byte.to_ascii_lowercase() == first)
        else {
            return false;
        };
        let start = offset + pos;
        if haystack[start..start + needle.len()].eq_ignore_ascii_case(needle) {
            return true;
        }
        offset = start + 1;
    }
    false
}

/// Thread-safe, zero-stale `CustomerArena` store with single-flight reload.
pub struct CustomerStore {
    current: RwLock<Option<Arc<CustomerArena>>>,
    rebuild_lock: Mutex<()>,
}

impl CustomerStore {
    pub fn new() -> Self {
        Self {
            current: RwLock::new(None),
            rebuild_lock: Mutex::new(()),
        }
    }

    pub fn invalidate(&self) {
        if let Ok(mut guard) = self.current.write() {
            *guard = None;
        }
    }

    pub fn cached_snapshot(&self) -> Option<Arc<CustomerArena>> {
        self.current.read().ok().and_then(|g| g.clone())
    }

    /// Validate against a caller-supplied watermark (e.g. piggybacked inside `get_counter_context`'s
    /// single `UNION ALL` query!) — **0 extra DB queries on warm hit**!
    pub async fn get_or_refresh_with_watermark(
        &self,
        pool: &MySqlPool,
        wm: CustomerWatermark,
    ) -> Result<Arc<CustomerArena>, EngineError> {
        if let Some(existing) = self.cached_snapshot() {
            if existing.watermark.as_ref() == Some(&wm) {
                return Ok(existing);
            }
        }
        self.rebuild_single_flight(pool).await
    }

    /// Fetch lightweight `(COUNT(*), MAX(modified))` via text-protocol `raw_sql` (1 RTT, 0 prepare)
    /// and return an up-to-date `CustomerArena`.
    pub async fn get_or_refresh(
        &self,
        pool: &MySqlPool,
    ) -> Result<Arc<CustomerArena>, EngineError> {
        let wm = fetch_customer_watermark(pool).await?;
        self.get_or_refresh_with_watermark(pool, wm).await
    }

    async fn rebuild_single_flight(
        &self,
        pool: &MySqlPool,
    ) -> Result<Arc<CustomerArena>, EngineError> {
        let _guard = self.rebuild_lock.lock().await;
        // Always fetch a fresh watermark inside the single-flight lock before loading rows
        // so a waiter carrying an older watermark can never stamp newer DB rows as stale.
        let fresh_wm = fetch_customer_watermark(pool).await?;
        if let Some(existing) = self.cached_snapshot() {
            if existing.watermark.as_ref() == Some(&fresh_wm) {
                return Ok(existing);
            }
        }

        let rows = load_customers_from_db(pool).await?;
        let arena = Arc::new(CustomerArena::build(rows, Some(fresh_wm)));
        if let Ok(mut guard) = self.current.write() {
            *guard = Some(arena.clone());
        }
        Ok(arena)
    }
}

impl Default for CustomerStore {
    fn default() -> Self {
        Self::new()
    }
}

async fn fetch_customer_watermark(pool: &MySqlPool) -> Result<CustomerWatermark, EngineError> {
    let row = sqlx::raw_sql(
        "SELECT COUNT(*) AS cnt, CAST(MAX(modified) AS CHAR(32)) AS max_mod \
         FROM `tabCustomer` WHERE disabled = 0",
    )
    .fetch_one(pool)
    .await?;
    let count: i64 = row.try_get("cnt")?;
    let max_modified: Option<String> = row.try_get("max_mod")?;
    Ok(CustomerWatermark {
        count,
        max_modified,
    })
}

async fn load_customers_from_db(pool: &MySqlPool) -> Result<Vec<CustomerSourceRow>, EngineError> {
    let rows = sqlx::raw_sql(
        "SELECT name, COALESCE(customer_name, name) AS customer_name, customer_group, territory, default_currency \
         FROM `tabCustomer` WHERE disabled = 0 ORDER BY customer_name ASC",
    )
    .fetch_all(pool)
    .await?;

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(CustomerSourceRow {
            name: row.try_get("name")?,
            customer_name: row.try_get("customer_name")?,
            customer_group: row.try_get("customer_group")?,
            territory: row.try_get("territory")?,
            default_currency: row.try_get("default_currency")?,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_customers(n: usize) -> Vec<CustomerSourceRow> {
        (0..n)
            .map(|i| CustomerSourceRow {
                name: format!("KM-CUST-{i:04}"),
                customer_name: format!("Customer {i:04} Shop"),
                customer_group: Some("Commercial".into()),
                territory: Some("Myanmar".into()),
                default_currency: None,
            })
            .collect()
    }

    #[test]
    fn customer_arena_pagination_and_case_insensitive_search() {
        let mut rows = sample_customers(60);
        rows.push(CustomerSourceRow {
            name: "KM-CUST-MM".into(),
            customer_name: "Yangon မြန်မာ Mart".into(),
            customer_group: Some("Retail".into()),
            territory: None,
            default_currency: Some("MMK".into()),
        });
        let arena = CustomerArena::build(rows, None);

        // Unfiltered pagination (page 0 -> 50 items, has_more = true)
        let p0 = arena.search_page(None, 0, 50);
        assert_eq!(p0.customers.len(), 50);
        assert_eq!(p0.next_start, 50);
        assert!(p0.has_more);

        // Page 1 -> remaining 11 items, has_more = false
        let p1 = arena.search_page(None, 50, 50);
        assert_eq!(p1.customers.len(), 11);
        assert_eq!(p1.next_start, 61);
        assert!(!p1.has_more);

        // Case-insensitive & Myanmar substring search
        let q1 = arena.search_page(Some("customer 0042"), 0, 50);
        assert_eq!(q1.customers.len(), 1);
        assert_eq!(q1.customers[0].name, "KM-CUST-0042");
        assert!(!q1.has_more);

        let q2 = arena.search_page(Some("မြန်မာ"), 0, 50);
        assert_eq!(q2.customers.len(), 1);
        assert_eq!(q2.customers[0].name, "KM-CUST-MM");
        assert_eq!(q2.customers[0].territory, None);
    }

    #[test]
    fn customer_arena_stays_under_100_kib_for_500_customers() {
        let arena = CustomerArena::build(sample_customers(500), None);
        let bytes = arena.estimated_memory_bytes();
        println!(
            "500-customer arena bytes: {bytes} ({:.1} KiB)",
            bytes as f64 / 1024.0
        );
        assert!(
            bytes < 100 * 1024,
            "500-customer arena took {bytes} bytes (>100 KiB)"
        );
    }

    fn realistic_customers(n: usize) -> Vec<CustomerSourceRow> {
        const GIVEN: [&str; 12] = [
            "Aung Moe",
            "Shwe Sin",
            "Min Khant",
            "Thiri",
            "Nanda",
            "Hla Hla",
            "Sokha",
            "Dara",
            "Mekong",
            "Golden Star",
            "Royal Choice",
            "Khit Me",
        ];
        const TRADE: [&str; 10] = [
            "Mart",
            "Shop",
            "Store",
            "Trading",
            "Market",
            "Pharmacy",
            "Electronics",
            "Wholesale",
            "Bakery",
            "Cafe",
        ];
        const GROUPS: [&str; 4] = ["Commercial", "Retail", "Wholesale", "Individual"];
        const TERRITORIES: [&str; 5] = [
            "Myanmar",
            "Yangon",
            "Mandalay",
            "Cambodia",
            "All Territories",
        ];

        let mut rows: Vec<CustomerSourceRow> = (0..n)
            .map(|i| {
                let customer_name = match i % 48 {
                    0 => format!("Shwe Sin မြန်မာ Mart {:04}", i / 48),
                    1 => format!("Café Éclair {:04}", i / 48),
                    2 => format!("Straße Märkte {:04}", i / 48),
                    3 => format!("カタカナ ストア {:04}", i / 48),
                    4..=7 => format!("Duplicate Tie Customer {:02}", i % 4),
                    _ => format!(
                        "{} {} {:04}",
                        GIVEN[i % GIVEN.len()],
                        TRADE[(i / 3) % TRADE.len()],
                        i
                    ),
                };
                let serial = i % 997;
                CustomerSourceRow {
                    name: format!("KM-CUST-{serial:05}-{i:05}"),
                    customer_name,
                    customer_group: Some(GROUPS[i % GROUPS.len()].into()),
                    territory: (i % 11 != 0).then(|| TERRITORIES[i % TERRITORIES.len()].into()),
                    default_currency: (i % 7 == 0).then(|| "MMK".into()),
                }
            })
            .collect();
        rows.sort_by(|a, b| {
            a.customer_name
                .to_lowercase()
                .cmp(&b.customer_name.to_lowercase())
                .then_with(|| a.name.cmp(&b.name))
        });
        rows
    }

    #[derive(Clone, Copy)]
    struct BaselineCompactCustomerEntry {
        name_off: u32,
        name_len: u16,
        cname_off: u32,
        cname_len: u16,
        folded_off: u32,
        folded_len: u16,
        group_idx: u16,
        territory_idx: u16,
    }

    struct BaselineCustomerArena {
        string_pool: String,
        folded_pool: String,
        groups: Vec<Box<str>>,
        territories: Vec<Box<str>>,
        entries: Vec<BaselineCompactCustomerEntry>,
    }

    impl BaselineCustomerArena {
        fn build(rows: Vec<CustomerSourceRow>) -> Self {
            let mut string_pool = String::with_capacity(rows.len() * 36);
            let mut folded_pool = String::with_capacity(rows.len() * 24);
            let mut groups: Vec<Box<str>> = Vec::new();
            let mut territories: Vec<Box<str>> = Vec::new();
            let mut entries = Vec::with_capacity(rows.len());

            let intern_opt = |table: &mut Vec<Box<str>>, val: Option<&str>| -> u16 {
                let Some(s) = val else {
                    return u16::MAX;
                };
                if let Some(pos) = table.iter().position(|existing| existing.as_ref() == s) {
                    return pos as u16;
                }
                let idx = table.len().min((u16::MAX - 1) as usize) as u16;
                if (idx as usize) == table.len() {
                    table.push(s.into());
                }
                idx
            };

            for row in rows {
                let cname = if row.customer_name.is_empty() {
                    row.name.as_str()
                } else {
                    row.customer_name.as_str()
                };
                let folded = fold_text(cname);
                let (name_off, name_len) = push_pool(&mut string_pool, &row.name);
                let (cname_off, cname_len) = push_pool(&mut string_pool, cname);
                let (folded_off, folded_len) = push_pool(&mut folded_pool, &folded);
                let group_idx = intern_opt(&mut groups, row.customer_group.as_deref());
                let territory_idx = intern_opt(&mut territories, row.territory.as_deref());
                entries.push(BaselineCompactCustomerEntry {
                    name_off,
                    name_len,
                    cname_off,
                    cname_len,
                    folded_off,
                    folded_len,
                    group_idx,
                    territory_idx,
                });
            }

            string_pool.shrink_to_fit();
            folded_pool.shrink_to_fit();
            entries.shrink_to_fit();
            Self {
                string_pool,
                folded_pool,
                groups,
                territories,
                entries,
            }
        }

        fn to_dto(&self, entry: &BaselineCompactCustomerEntry) -> CustomerRowDto {
            CustomerRowDto {
                name: slice_pool(&self.string_pool, entry.name_off, entry.name_len).to_string(),
                customer_name: slice_pool(&self.string_pool, entry.cname_off, entry.cname_len)
                    .to_string(),
                customer_group: if entry.group_idx == u16::MAX {
                    None
                } else {
                    Some(self.groups[entry.group_idx as usize].to_string())
                },
                territory: if entry.territory_idx == u16::MAX {
                    None
                } else {
                    Some(self.territories[entry.territory_idx as usize].to_string())
                },
                default_currency: None,
            }
        }

        fn estimated_memory_bytes(&self) -> usize {
            let table_bytes = |v: &[Box<str>]| -> usize {
                std::mem::size_of_val(v) + v.iter().map(|s| s.len()).sum::<usize>()
            };
            std::mem::size_of::<Self>()
                + self.string_pool.capacity()
                + self.folded_pool.capacity()
                + table_bytes(&self.groups)
                + table_bytes(&self.territories)
                + self.entries.capacity() * std::mem::size_of::<BaselineCompactCustomerEntry>()
        }

        fn search_page(
            &self,
            query: Option<&str>,
            start: usize,
            raw_page_length: usize,
        ) -> SearchCustomersResponse {
            let page_length = if raw_page_length == 0 {
                DEFAULT_CUSTOMER_PAGE_LENGTH
            } else {
                raw_page_length.clamp(1, 100)
            };
            let trimmed_q = query.map(str::trim).filter(|s| !s.is_empty());
            if trimmed_q.is_none() {
                if start >= self.entries.len() {
                    return SearchCustomersResponse {
                        customers: Vec::new(),
                        next_start: start,
                        has_more: false,
                    };
                }
                let end = (start + page_length).min(self.entries.len());
                let has_more = self.entries.len() > end;
                let customers: Vec<CustomerRowDto> = self.entries[start..end]
                    .iter()
                    .map(|entry| self.to_dto(entry))
                    .collect();
                let next_start = start + customers.len();
                return SearchCustomersResponse {
                    customers,
                    next_start,
                    has_more,
                };
            }

            let needle = fold_text(trimmed_q.unwrap());
            let mut customers = Vec::with_capacity(page_length);
            let mut matched_so_far = 0usize;
            let mut has_more = false;
            for entry in &self.entries {
                let folded = slice_pool(&self.folded_pool, entry.folded_off, entry.folded_len);
                if !folded.contains(&needle) {
                    continue;
                }
                if matched_so_far < start {
                    matched_so_far += 1;
                    continue;
                }
                if customers.len() < page_length {
                    customers.push(self.to_dto(entry));
                } else {
                    has_more = true;
                    break;
                }
            }
            SearchCustomersResponse {
                next_start: start + customers.len(),
                customers,
                has_more,
            }
        }
    }

    fn reference_cname(row: &CustomerSourceRow) -> &str {
        if row.customer_name.is_empty() {
            row.name.as_str()
        } else {
            row.customer_name.as_str()
        }
    }

    fn reference_dto(row: &CustomerSourceRow) -> CustomerRowDto {
        CustomerRowDto {
            name: truncated_pool_str(&row.name).to_string(),
            customer_name: truncated_pool_str(reference_cname(row)).to_string(),
            customer_group: row.customer_group.clone(),
            territory: row.territory.clone(),
            default_currency: row.default_currency.clone(),
        }
    }

    fn reference_search_page(
        rows: &[CustomerSourceRow],
        query: Option<&str>,
        start: usize,
        raw_page_length: usize,
    ) -> SearchCustomersResponse {
        let page_length = if raw_page_length == 0 {
            DEFAULT_CUSTOMER_PAGE_LENGTH
        } else {
            raw_page_length.clamp(1, 100)
        };

        let trimmed_q = query.map(str::trim).filter(|s| !s.is_empty());
        if trimmed_q.is_none() {
            if start >= rows.len() {
                return SearchCustomersResponse {
                    customers: Vec::new(),
                    next_start: start,
                    has_more: false,
                };
            }
            let end = (start + page_length).min(rows.len());
            let has_more = rows.len() > end;
            let customers: Vec<CustomerRowDto> =
                rows[start..end].iter().map(reference_dto).collect();
            let next_start = start + customers.len();
            return SearchCustomersResponse {
                customers,
                next_start,
                has_more,
            };
        }

        let needle = fold_text(trimmed_q.unwrap());
        let mut customers = Vec::with_capacity(page_length);
        let mut matched_so_far = 0usize;
        let mut has_more = false;

        for row in rows {
            let folded = fold_text(reference_cname(row));
            if !truncated_pool_str(&folded).contains(&needle) {
                continue;
            }
            if matched_so_far < start {
                matched_so_far += 1;
                continue;
            }
            if customers.len() < page_length {
                customers.push(reference_dto(row));
            } else {
                has_more = true;
                break;
            }
        }

        let next_start = start + customers.len();
        SearchCustomersResponse {
            customers,
            next_start,
            has_more,
        }
    }

    fn response_json(response: &SearchCustomersResponse) -> serde_json::Value {
        serde_json::json!({
            "customers": response.customers,
            "next_start": response.next_start,
            "has_more": response.has_more,
        })
    }

    #[test]
    fn customer_arena_matches_reference_across_ties_unicode_empty_terms_and_pagination() {
        let rows = realistic_customers(2_000);
        let arena = CustomerArena::build(rows.clone(), None);
        let cases = [
            (None, 0usize, 50usize),
            (None, 1_950, 50),
            (None, 2_000, 50),
            (Some(""), 0, 50),
            (Some("   \t"), 100, 50),
            (Some("shwe sin"), 0, 50),
            (Some("SHWE SIN"), 20, 25),
            (Some("မြန်မာ"), 0, 50),
            (Some("café"), 0, 20),
            (Some("strasse"), 0, 20),
            (Some("かたかな"), 0, 20),
            (Some("duplicate tie customer"), 0, 100),
            (Some("duplicate tie customer"), 75, 100),
            (Some("mart"), 0, 1),
            (Some("mart"), 250, 100),
            (Some("mart"), 250, 101),
            (Some("zz-no-such-customer"), 0, 50),
            (Some("aa"), 0, 50),
            (Some("a-"), 0, 50),
            (Some("a"), 0, 0),
        ];

        for (query, start, page_length) in cases {
            let expected = reference_search_page(&rows, query, start, page_length);
            let actual = arena.search_page(query, start, page_length);
            assert_eq!(
                response_json(&actual),
                response_json(&expected),
                "query={query:?} start={start} page_length={page_length}"
            );
        }

        let ties = arena.search_page(Some("duplicate tie customer"), 0, 100);
        let tie_names: Vec<&str> = ties.customers.iter().map(|c| c.name.as_str()).collect();
        let expected_response =
            reference_search_page(&rows, Some("duplicate tie customer"), 0, 100);
        let expected_ties = expected_response
            .customers
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(tie_names, expected_ties);
        assert!(ties.customers.len() >= 2);
        assert!(
            ties.customers
                .windows(2)
                .any(|pair| pair[0].customer_name == pair[1].customer_name)
        );
    }

    #[test]
    fn customer_arena_materializes_unicode_prefix_chains_fallback_names_and_empty_fold_terms() {
        let mut rows: Vec<CustomerSourceRow> = (0..40)
            .map(|i| CustomerSourceRow {
                name: format!("KM-CODE-{i:02}"),
                customer_name: if i == 5 {
                    String::new()
                } else {
                    format!("မြန်မာ Customer Prefix {i:02}")
                },
                customer_group: (i % 2 == 0).then(|| "Retail".to_string()),
                territory: None,
                default_currency: (i % 3 == 0).then(|| "USD".to_string()),
            })
            .collect();
        rows.sort_by(|a, b| {
            reference_cname(a)
                .to_lowercase()
                .cmp(&reference_cname(b).to_lowercase())
                .then_with(|| a.name.cmp(&b.name))
        });
        let arena = CustomerArena::build(rows.clone(), None);

        let cases = [
            (None, 14usize, 16usize),
            (Some("\u{301}"), 0, 20),
            (Some("မြန်မာ customer prefix 1"), 0, 50),
            (Some("km-code-05"), 0, 50),
            (Some("a"), 0, 25),
            (Some("é"), 0, 50),
        ];
        for (query, start, page_length) in cases {
            let expected = reference_search_page(&rows, query, start, page_length);
            let actual = arena.search_page(query, start, page_length);
            assert_eq!(
                response_json(&actual),
                response_json(&expected),
                "query={query:?} start={start} page_length={page_length}"
            );
        }
    }

    #[test]
    fn customer_arena_preserves_watermark_and_large_catalog_memory_budget() {
        let watermark = CustomerWatermark {
            count: 2_000,
            max_modified: Some("2026-12-10 12:00:00.000000".into()),
        };
        let arena = CustomerArena::build(realistic_customers(2_000), Some(watermark.clone()));
        assert_eq!(arena.watermark.as_ref(), Some(&watermark));
        arena.search_page(None, 0, 50);
        assert!(arena.search_index.get().is_none());
        let pagination_bytes = arena.estimated_memory_bytes();
        arena.search_page(Some("mart"), 0, 50);
        assert!(arena.search_index.get().is_some());
        assert!(pagination_bytes < arena.estimated_memory_bytes());
        assert_eq!(std::mem::size_of::<CompactCustomerEntry>(), 6);
        assert_eq!(std::mem::size_of::<CompressedStringEntry>(), 8);
        let bytes = arena.estimated_memory_bytes();
        println!(
            "2000-customer realistic arena bytes: {bytes} ({:.1} KiB), name_pool={}, cname_pool={}, entries={}",
            bytes as f64 / 1024.0,
            arena.names.pool.capacity(),
            arena.customer_names.pool.capacity(),
            arena.entries.capacity() * std::mem::size_of::<CompactCustomerEntry>(),
        );
        assert!(
            bytes < 100 * 1024,
            "2000-customer realistic arena took {bytes} bytes (>100 KiB)"
        );
    }

    fn timed_ns_per_op(
        operation: &mut impl FnMut() -> SearchCustomersResponse,
        iterations: usize,
    ) -> u128 {
        let began = std::time::Instant::now();
        let mut checksum = 0usize;
        for _ in 0..iterations {
            let response = std::hint::black_box(operation());
            checksum = checksum.wrapping_add(response.next_start + response.customers.len());
        }
        std::hint::black_box(checksum);
        began.elapsed().as_nanos() / iterations as u128
    }

    fn paired_median_ns_per_op(
        mut optimized: impl FnMut() -> SearchCustomersResponse,
        mut baseline: impl FnMut() -> SearchCustomersResponse,
        iterations: usize,
    ) -> (u128, u128) {
        for _ in 0..iterations / 10 + 1 {
            std::hint::black_box(optimized());
            std::hint::black_box(baseline());
        }
        let mut optimized_samples = Vec::with_capacity(9);
        let mut baseline_samples = Vec::with_capacity(9);
        for sample in 0..9 {
            if sample % 2 == 0 {
                optimized_samples.push(timed_ns_per_op(&mut optimized, iterations));
                baseline_samples.push(timed_ns_per_op(&mut baseline, iterations));
            } else {
                baseline_samples.push(timed_ns_per_op(&mut baseline, iterations));
                optimized_samples.push(timed_ns_per_op(&mut optimized, iterations));
            }
        }
        optimized_samples.sort_unstable();
        baseline_samples.sort_unstable();
        (
            optimized_samples[optimized_samples.len() / 2],
            baseline_samples[baseline_samples.len() / 2],
        )
    }

    #[test]
    fn customer_row_dto_projects_default_currency() {
        let arena = CustomerArena::build(
            vec![
                CustomerSourceRow {
                    name: "CUST-1".to_string(),
                    customer_name: "Alpha Trading".to_string(),
                    customer_group: Some("Commercial".to_string()),
                    territory: Some("Yangon".to_string()),
                    default_currency: Some("MMK".to_string()),
                },
                CustomerSourceRow {
                    name: "CUST-2".to_string(),
                    customer_name: "Beta Trading".to_string(),
                    customer_group: Some("Commercial".to_string()),
                    territory: Some("Mandalay".to_string()),
                    default_currency: None,
                },
            ],
            None,
        );
        let page = arena.search_page(None, 0, 10);
        assert_eq!(page.customers.len(), 2);
        assert_eq!(page.customers[0].default_currency.as_deref(), Some("MMK"));
        assert_eq!(page.customers[1].default_currency, None);
        let json = serde_json::to_value(&page.customers[0]).unwrap();
        assert_eq!(json["default_currency"], "MMK");
        let json2 = serde_json::to_value(&page.customers[1]).unwrap();
        assert!(json2.get("default_currency").is_some());
        assert!(json2["default_currency"].is_null());
    }

    #[test]
    #[ignore = "deterministic local performance probe; run explicitly in release mode"]
    fn customer_arena_perf_probe() {
        let rows = realistic_customers(2_000);
        let arena = CustomerArena::build(rows.clone(), None);
        let pagination_bytes = arena.estimated_memory_bytes();
        let baseline = BaselineCustomerArena::build(rows);
        let cases = [
            ("unfiltered_first_page", None, 0usize, 50usize, 1_000usize),
            ("empty_term_first_page", Some(""), 0, 50, 1_000),
            ("whitespace_deep_page", Some("  "), 1_000, 50, 1_000),
            ("common_ascii_first_page", Some("mart"), 0, 50, 500),
            ("common_ascii_deep_page", Some("mart"), 250, 100, 300),
            ("selective_ascii", Some("shwe sin"), 0, 50, 500),
            ("single_ascii_first_page", Some("a"), 0, 50, 500),
            ("single_ascii_deep_page", Some("a"), 250, 100, 300),
            ("negative_ascii", Some("zz-no-such-customer"), 0, 50, 300),
            ("empty_fold_combining", Some("\u{301}"), 0, 50, 500),
            ("unicode_myanmar", Some("မြန်မာ"), 0, 50, 500),
            ("unicode_casefold", Some("STRASSE"), 0, 50, 500),
        ];
        let results: Vec<serde_json::Value> = cases
            .iter()
            .map(|(label, query, start, page_length, iterations)| {
                let (optimized_ns_per_op, baseline_ns_per_op) = paired_median_ns_per_op(
                    || arena.search_page(*query, *start, *page_length),
                    || baseline.search_page(*query, *start, *page_length),
                    *iterations,
                );
                serde_json::json!({
                    "case": label,
                    "start": start,
                    "page_length": page_length,
                    "iterations": iterations,
                    "baseline_median_ns_per_op": baseline_ns_per_op,
                    "optimized_median_ns_per_op": optimized_ns_per_op,
                    "speedup": ((baseline_ns_per_op as f64 / optimized_ns_per_op as f64) * 100.0).round() / 100.0,
                })
            })
            .collect();
        println!(
            "CUSTOMER_ARENA_BENCH {}",
            serde_json::json!({
                "catalog_len": arena.len(),
                "baseline_estimated_memory_bytes": baseline.estimated_memory_bytes(),
                "pagination_estimated_memory_bytes": pagination_bytes,
                "optimized_estimated_memory_bytes": arena.estimated_memory_bytes(),
                "results": results,
            })
        );
    }
}
