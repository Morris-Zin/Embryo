use crate::models::CatalogItem;
use memchr::memmem;
use std::collections::HashMap;

#[derive(Clone, Debug)]
struct IndexedItem {
    row: CatalogItem,
    prefix_fields: String,
    search_text: String,
}

impl IndexedItem {
    fn new(row: CatalogItem) -> Self {
        let folded_code = fold(&row.item_code);
        let folded_name = fold(row.item_name.as_deref().unwrap_or(""));
        let folded_group = fold(row.item_group.as_deref().unwrap_or(""));
        let folded_brand = fold(row.brand.as_deref().unwrap_or(""));
        let folded_barcode_text = fold(row.barcode_text.as_deref().unwrap_or(""));
        let prefix_fields = [
            folded_code.as_str(),
            folded_name.as_str(),
            folded_group.as_str(),
            folded_brand.as_str(),
        ]
        .join("\u{1e}");
        let search_text = [
            folded_code.as_str(),
            folded_name.as_str(),
            folded_group.as_str(),
            folded_brand.as_str(),
            folded_barcode_text.as_str(),
        ]
        .join("\u{1f}");
        Self {
            row,
            prefix_fields,
            search_text,
        }
    }
}

fn fold(value: &str) -> String {
    value.to_lowercase()
}

#[derive(Default)]
pub struct CatalogIndex {
    items: Vec<IndexedItem>,
    exact_barcode: HashMap<String, usize>,
}

impl CatalogIndex {
    pub fn rebuild(mut rows: Vec<CatalogItem>) -> Self {
        rows.retain(|row| !row.deleted && !row.item_code.is_empty());
        rows.sort_by(|left, right| left.item_code.cmp(&right.item_code));
        rows.dedup_by(|left, right| {
            if left.item_code == right.item_code {
                *right = left.clone();
                true
            } else {
                false
            }
        });

        let mut exact_barcode = HashMap::new();
        let items: Vec<IndexedItem> = rows.into_iter().map(IndexedItem::new).collect();
        for (position, item) in items.iter().enumerate() {
            let mut barcodes: Vec<&str> = item
                .row
                .barcodes
                .iter()
                .map(String::as_str)
                .filter(|barcode| !barcode.is_empty())
                .collect();
            if let Some(primary) = item.row.barcode.as_deref().filter(|barcode| !barcode.is_empty()) {
                if !barcodes.contains(&primary) {
                    barcodes.insert(0, primary);
                }
            }
            for barcode in barcodes {
                let folded = fold(barcode);
                if !folded.is_empty() {
                    exact_barcode.entry(folded).or_insert(position);
                }
            }
        }
        Self {
            items,
            exact_barcode,
        }
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn search(&self, term: &str, limit: usize) -> Vec<CatalogItem> {
        let folded_term = fold(term.trim());
        if folded_term.is_empty() || limit == 0 {
            return Vec::new();
        }
        let limit = limit.min(25);
        if let Some(position) = self.exact_barcode.get(&folded_term) {
            return vec![self.items[*position].row.clone()];
        }

        let mut prefix = Vec::new();
        let mut substring = Vec::new();
        for (position, item) in self.items.iter().enumerate() {
            let is_prefix = item
                .prefix_fields
                .split('\u{1e}')
                .any(|field| field.starts_with(&folded_term));
            if is_prefix {
                prefix.push(position);
            } else if memmem::find(item.search_text.as_bytes(), folded_term.as_bytes()).is_some() {
                substring.push(position);
            }
        }

        prefix
            .into_iter()
            .chain(substring)
            .take(limit)
            .map(|position| self.items[position].row.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(code: &str, name: &str, barcode_text: &str) -> CatalogItem {
        CatalogItem {
            item_code: code.to_string(),
            item_name: Some(name.to_string()),
            stock_uom: Some("Nos".to_string()),
            item_group: Some("Tools".to_string()),
            brand: Some("House".to_string()),
            barcode: barcode_text.split_whitespace().next().map(str::to_string),
            barcode_text: Some(barcode_text.to_string()),
            barcodes: barcode_text.split_whitespace().map(str::to_string).collect(),
            rate: 1.0,
            actual_qty: 2.0,
            modified: None,
            deleted: false,
        }
    }

    #[test]
    fn exact_barcode_wins_then_prefix_then_substring() {
        let index = CatalogIndex::rebuild(vec![
            row("A-PREFIX", "Red Hammer", "111"),
            row("B-SUBSTRING", "Large Red Nail", "222"),
            row("C-EXACT", "Other", "red"),
        ]);
        let hits = index.search("red", 10);
        let codes: Vec<&str> = hits.iter().map(|row| row.item_code.as_str()).collect();
        assert_eq!(codes, vec!["C-EXACT"]);

        let hits = index.search("ham", 10);
        let codes: Vec<&str> = hits.iter().map(|row| row.item_code.as_str()).collect();
        assert_eq!(codes, vec!["A-PREFIX"]);
    }

    #[test]
    fn barcode_containing_a_space_does_not_steal_another_items_exact_match() {
        let mut pad = row("A-PAD", "Pad", "111 222");
        pad.barcode = Some("111 222".to_string());
        pad.barcodes = vec!["111 222".to_string()];
        let mut pen = row("Z-PEN", "Pen", "222");
        pen.barcodes = vec!["222".to_string()];

        let index = CatalogIndex::rebuild(vec![pad, pen]);
        let hits = index.search("222", 10);

        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].item_code, "Z-PEN");
    }

    #[test]
    fn legacy_rows_do_not_split_a_barcode_at_spaces() {
        let mut pad = row("A-PAD", "Pad", "111 222");
        pad.barcode = Some("111 222".to_string());
        pad.barcodes.clear();
        let mut pen = row("Z-PEN", "Pen", "222");
        pen.barcodes.clear();

        let index = CatalogIndex::rebuild(vec![pad, pen]);
        let hits = index.search("222", 10);

        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].item_code, "Z-PEN");
    }

    #[test]
    fn substring_matches_do_not_hide_later_prefix_matches() {
        let mut rows = Vec::new();
        for index in 0..50 {
            rows.push(row(
                &format!("S-{index:02}"),
                &format!("Large red substring {index}"),
                &format!("9{index:03}"),
            ));
        }
        rows.push(row("RED-PREFIX", "Red final", "8888"));
        let index = CatalogIndex::rebuild(rows);
        let hits = index.search("red", 10);
        assert_eq!(
            hits.first().map(|row| row.item_code.as_str()),
            Some("RED-PREFIX")
        );
    }

    #[test]
    fn deleted_rows_are_removed() {
        let mut deleted = row("A", "A", "1");
        deleted.deleted = true;
        let index = CatalogIndex::rebuild(vec![deleted]);
        assert_eq!(index.len(), 0);
    }

    #[test]
    fn duplicate_item_codes_keep_latest_row() {
        let mut stale = row("ITEM-1", "Old Name", "111");
        stale.rate = 100.0;
        let mut fresh = row("ITEM-1", "New Name", "111");
        fresh.rate = 250.0;
        let index = CatalogIndex::rebuild(vec![stale, fresh]);
        assert_eq!(index.len(), 1);
        let hits = index.search("ITEM-1", 5);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].item_name.as_deref(), Some("New Name"));
        assert_eq!(hits[0].rate, 250.0);
    }

    #[test]
    fn burmese_names_are_searchable_without_lossy_ascii_folding() {
        let index = CatalogIndex::rebuild(vec![row("MM-1", "ဆန်၀ါး ၅ ကီလို", "111")]);
        let hits = index.search("ဆန်", 10);
        assert_eq!(hits.first().map(|row| row.item_code.as_str()), Some("MM-1"));
    }

    proptest::proptest! {
        #[test]
        fn exact_ascii_barcode_is_a_single_fast_result(barcode in "[0-9]{8,14}") {
            let mut exact = row("EXACT", "Barcode target", &barcode);
            exact.barcode = Some(barcode.clone());
            let index = CatalogIndex::rebuild(vec![
                row("PREFIX", &format!("{barcode} prefix"), "99999999999999"),
                exact,
            ]);
            let hits = index.search(&barcode, 25);
            proptest::prop_assert_eq!(hits.len(), 1);
            proptest::prop_assert_eq!(hits[0].item_code.as_str(), "EXACT");
        }
    }
}
