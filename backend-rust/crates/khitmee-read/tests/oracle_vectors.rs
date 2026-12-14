//! Offline Golden ERPNext Oracle Vector Parity Tests for `khitmee-read`.
//!
//! Validates `CatalogArena`, `fold_text`, 3-tier ranking, 6-field public allowlist,
//! and live price/qty wire serialization against `backend-rust/fixtures/oracle_vectors.json`
//! (extracted from live unmodified ERPNext `khitmee-perf` with 0 persisted writes).

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use khitmee_read::DirectReadEngine;
use khitmee_read::arena::{CatalogArena, CatalogSourceRow};
use khitmee_read::folding::fold_text;
use khitmee_read::permissions::ItemPermissionFilter;
use serde_json::Value;

fn load_oracle_vectors() -> Value {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let fixture_path = manifest_dir
        .join("..")
        .join("..")
        .join("fixtures")
        .join("oracle_vectors.json");
    let raw = std::fs::read_to_string(&fixture_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", fixture_path.display()));
    serde_json::from_str(&raw).expect("valid oracle_vectors.json")
}

/// Infer ERPNext item_group & brand from the seeded item_name pattern
/// (`"{Brand} {GroupSingular} {NNNNN}"`, e.g. `"Angkor Best Beverage 00001"` ->
/// brand `"Angkor Best"`, item_group `"Beverages"`).
fn infer_brand_and_group(item_name: &str) -> (String, String) {
    const BRANDS: [&str; 8] = [
        "Angkor Best",
        "Phsar Select",
        "Lotus House",
        "Sahakum",
        "Golden Star",
        "Royal Choice",
        "Khit Me",
        "Mekong Fresh",
    ];
    let mut brand = String::new();
    let mut rest = item_name;
    for b in BRANDS {
        if let Some(after) = item_name.strip_prefix(b) {
            brand = b.to_string();
            rest = after.trim();
            break;
        }
    }
    // Strip trailing 5-digit suffix
    let group_part = rest
        .rsplit_once(' ')
        .map(|(head, _)| head)
        .unwrap_or(rest);
    let item_group = match group_part {
        "Beverage" => "Beverages".to_string(),
        other => other.to_string(),
    };
    (brand, item_group)
}

#[test]
fn golden_oracle_search_vectors_match_ranking_and_6_field_wire_contract() {
    let doc = load_oracle_vectors();
    let search_vectors = doc["search_vectors"]
        .as_array()
        .expect("search_vectors array");
    assert_eq!(search_vectors.len(), 10, "expected 10 golden search vectors");

    // Reconstruct the catalog subset from every item returned across all 10 oracle vectors
    // (sorted by item_code ASC, matching `ORDER BY item.name ASC`).
    let mut items_by_code: BTreeMap<String, (CatalogSourceRow, f64, f64)> = BTreeMap::new();
    for vec_entry in search_vectors {
        let items = vec_entry["oracle_response"]["items"]
            .as_array()
            .expect("items array");
        for item in items {
            let item_code = item["item_code"].as_str().unwrap().to_string();
            let item_name = item["item_name"].as_str().unwrap().to_string();
            let stock_uom = item["stock_uom"].as_str().unwrap().to_string();
            let barcode = item["barcode"].as_str().unwrap().to_string();
            let rate = item["rate"].as_f64().unwrap();
            let actual_qty = item["actual_qty"].as_f64().unwrap();
            let (brand, item_group) = infer_brand_and_group(&item_name);

            items_by_code.entry(item_code.clone()).or_insert_with(|| {
                (
                    CatalogSourceRow {
                        name: item_code.clone(),
                        item_code,
                        item_name,
                        stock_uom,
                        item_group,
                        brand,
                        barcode: barcode.clone(),
                        barcode_text: barcode.clone(),
                        barcodes: vec![barcode],
                        uom_conversions: Vec::new(),
                    },
                    rate,
                    actual_qty,
                )
            });
        }
    }

    let source_rows: Vec<CatalogSourceRow> =
        items_by_code.values().map(|(r, _, _)| r.clone()).collect();
    let arena = CatalogArena::build(source_rows, None);

    let expected_keys: BTreeSet<&str> = BTreeSet::from([
        "item_code",
        "item_name",
        "stock_uom",
        "barcode",
        "rate",
        "actual_qty",
    ]);

    for (case_idx, vec_entry) in search_vectors.iter().enumerate() {
        let q = vec_entry["request"]["q"].as_str().unwrap();
        let limit = vec_entry["request"]["limit"].as_u64().unwrap() as usize;
        let oracle_items = vec_entry["oracle_response"]["items"].as_array().unwrap();
        let expected_codes: Vec<&str> = oracle_items
            .iter()
            .map(|r| r["item_code"].as_str().unwrap())
            .collect();

        let folded = fold_text(q.trim());
        let selected = DirectReadEngine::select_ranked_candidates(
            &arena,
            &ItemPermissionFilter::Unrestricted,
            &folded,
            limit,
        );
        let actual_codes: Vec<&str> = selected.iter().map(|&idx| arena.item_code(idx)).collect();

        assert_eq!(
            actual_codes, expected_codes,
            "case #{case_idx} (q={q:?}) ranked item codes diverged from ERPNext Oracle"
        );

        // Verify exact 6-field public wire shape and values for every returned row.
        for (row_idx, &arena_idx) in selected.iter().enumerate() {
            let mut public_row = arena.public_row_stub(arena_idx);
            let (_, rate, qty) = &items_by_code[&public_row.item_code];
            public_row.rate = *rate;
            public_row.actual_qty = *qty;

            let serialized = serde_json::to_value(&public_row).unwrap();
            let actual_keys: BTreeSet<&str> = serialized
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            assert_eq!(actual_keys, expected_keys);
            assert_eq!(
                serialized, oracle_items[row_idx],
                "case #{case_idx} row #{row_idx} (q={q:?}) JSON wire diverged from Oracle"
            );
        }
    }
}
