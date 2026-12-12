use super::*;
use serde_json::json;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

#[path = "slow_desk_test_support.rs"]
mod slow_desk;
use slow_desk::SlowDesk;

const DOCTYPE: &str = "Account";

fn reply(route: &str) -> (&'static str, String) {
    let message = if route.ends_with("frappe.desk.treeview.get_children") {
        json!([
            {"value": "Group A", "title": "Group A", "expandable": 1},
            {"value": "Leaf", "title": "Leaf", "expandable": 0},
            {"value": "Group B", "title": "Group B", "expandable": 1},
        ])
    } else {
        json!({})
    };
    ("application/json", json!({"message": message}).to_string())
}

fn expected_nodes(depth: i32, expanded: Option<&[&str]>, output: &mut Vec<(String, i32, bool, bool)>) -> usize {
    if depth > 8 || output.len() > 300 {
        return 0;
    }
    let mut requests = 1;
    for (value, expandable) in [("Group A", true), ("Leaf", false), ("Group B", true)] {
        let open = expandable && expanded.is_none_or(|names| names.contains(&value));
        output.push((value.to_owned(), depth, expandable, open));
        if open {
            requests += expected_nodes(depth + 1, expanded, output);
        }
    }
    requests
}

fn open_tree(server: &SlowDesk, expanded: Option<&[String]>) -> (Duration, LoadedTree) {
    let client = ErpClient::from_session_sid(&server.url, "fixture-sid").unwrap();
    let started = Instant::now();
    let tree = load_frappe_tree(&client, &json!({}), DOCTYPE, expanded, false);
    (started.elapsed(), tree)
}

fn shape(tree: &LoadedTree) -> Vec<(String, i32, bool, bool)> {
    tree.nodes.iter().map(|node| (node.value.clone(), node.depth, node.expandable, node.expanded)).collect()
}

#[test]
fn tree_load_keeps_depth_first_nodes_and_limits() {
    for expanded in [None, Some(vec!["Group B"])] {
        let server = SlowDesk::new(Duration::ZERO, reply);
        let names = expanded.as_ref().map(|names| names.iter().map(|name| (*name).to_owned()).collect::<Vec<_>>());
        let (_, tree) = open_tree(&server, names.as_deref());
        let mut expected = vec![(DOCTYPE.to_owned(), 0, true, true)];
        let requests = expected_nodes(1, expanded.as_deref(), &mut expected);
        assert_eq!(tree.title, "Account Tree");
        assert_eq!(shape(&tree), expected);
        assert!((requests..=requests + 2 * TREE_FETCH_BATCH).contains(&server.routes().len()), "{requests} expected, {} sent", server.routes().len());
    }
}

/// Same-machine before/after receipt for opening a Chart of Accounts style
/// tree that reaches the node cap, against a Desk with a fixed server delay.
/// `cargo test -p khitmee-desktop tree_open_latency_receipt -- --ignored --nocapture`
#[test]
#[ignore]
fn tree_open_latency_receipt() {
    for latency in [Duration::from_millis(25), Duration::from_millis(80)] {
        let server = SlowDesk::new(latency, reply);
        let mut times = Vec::new();
        let mut requests = 0;
        let mut nodes = 0;
        for _ in 0..5 {
            let before = server.routes().len();
            let (elapsed, tree) = open_tree(&server, None);
            times.push(elapsed);
            requests = server.routes().len() - before;
            nodes = tree.nodes.len();
        }
        times.sort();
        println!(
            "server latency {:>3} ms | tree open median {:>5} ms ({} requests, {} nodes) | peak in flight {}",
            latency.as_millis(),
            times[2].as_millis(),
            requests,
            nodes,
            server.peak.load(Ordering::SeqCst),
        );
    }
}
