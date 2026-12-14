use std::hint::black_box;
use std::time::Instant;

use khitmee_read::arena::{CatalogArena, CatalogSourceRow};
use serde_json::json;

fn catalog_row(index: usize) -> CatalogSourceRow {
    let code = format!("KM-{index:05}");
    let barcode = format!("885000{index:06}");
    CatalogSourceRow {
        name: code.clone(),
        item_code: code,
        item_name: format!("Tea {index} လက်ဖက်"),
        stock_uom: "Nos".into(),
        item_group: format!("Group {}", index % 32),
        brand: format!("Brand {}", index % 20),
        barcode: barcode.clone(),
        barcode_text: barcode.clone(),
        barcodes: vec![barcode],
        uom_conversions: Vec::new(),
    }
}

fn main() {
    let rows = (0..20_000).map(catalog_row).collect();
    let start = Instant::now();
    let arena = CatalogArena::build(rows, None);
    let build_ns = start.elapsed().as_nanos() as u64;
    let mut samples = Vec::new();
    for (name, terms) in [
        (
            "distinct_hits",
            (0..384)
                .map(|i| format!("km-{:05}", i * 47))
                .collect::<Vec<_>>(),
        ),
        (
            "distinct_misses",
            (0..384).map(|i| format!("absent-{i:05}")).collect(),
        ),
        ("common_prefix", vec!["tea".to_string(); 384]),
    ] {
        for (i, term) in terms.iter().enumerate() {
            let expected: Vec<u32> = match name {
                "distinct_hits" => vec![(i * 47) as u32],
                "distinct_misses" => Vec::new(),
                _ => (0..60).collect(),
            };
            assert_eq!(arena.ranked_indices(term, 15), expected);
        }
        let start = Instant::now();
        for term in &terms {
            black_box(arena.ranked_indices(black_box(term), 15));
        }
        samples.push(json!({
            "case": name,
            "queries": terms.len(),
            "elapsed_ns": start.elapsed().as_nanos() as u64
        }));
    }
    println!(
        "{}",
        json!({
            "item_count": arena.len(),
            "build_ns": build_ns,
            "arena_bytes": arena.estimated_memory_bytes(),
            "samples": samples
        })
    );
}
