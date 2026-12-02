// Khitmee Desktop native Frappe rendering engine.
#![allow(unused_imports, dead_code)]
use crate::*;
#[cfg(feature = "encrypted-catalog")]
use khitmee_catalog::{hex_key, load_or_create_key, EncryptedStore};
use khitmee_catalog::{CatalogIndex, CatalogItem};
use khitmee_erp::{ErpClient, SaleItem};
use slint::{ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::HashMap;
use std::env;
use std::rc::Rc;

pub(crate) fn frappe_meta_is_tree(meta: &serde_json::Value) -> bool {
    meta.get("default_view").and_then(|value| value.as_str()) == Some("Tree")
}


pub(crate) fn frappe_user_settings(payload: &serde_json::Value) -> Option<serde_json::Value> {
    match payload.get("user_settings") {
        Some(serde_json::Value::String(text)) => serde_json::from_str(text).ok(),
        Some(value) => Some(value.clone()),
        None => None,
    }
}

pub(crate) fn frappe_meta_is_tree_view(metadata_payload: &serde_json::Value, meta: &serde_json::Value) -> bool {
    match frappe_user_settings(metadata_payload)
        .as_ref()
        .and_then(|settings| settings.get("last_view"))
        .and_then(|value| value.as_str())
    {
        Some("Tree") => true,
        Some(_) => false,
        None => frappe_meta_is_tree(meta),
    }
}

pub(crate) fn frappe_js_string_setting(js: &str, key: &str) -> Option<String> {
    let start = js.find(&format!("{key}:"))? + key.len() + 1;
    let rest = js[start..].trim_start();
    let rest = rest.strip_prefix("__(").unwrap_or(rest).trim_start();
    let rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(rest[..end].to_owned())
}

pub(crate) fn frappe_state_is_tree(state: &PilotState) -> bool {
    let doctype = active_frappe_doctype(state);
    state
        .frappe_metadata
        .get(doctype)
        .and_then(|payload| {
            frappe_root_meta(payload, doctype)
                .map(|meta| frappe_meta_is_tree_view(payload, &meta))
        })
        .unwrap_or(false)
}

pub(crate) fn frappe_tree_children(
    client: &ErpClient,
    method: &str,
    doctype: &str,
    company: &str,
    parent: &str,
    is_root: bool,
) -> Vec<serde_json::Value> {
    let mut args = serde_json::json!({
        "doctype": doctype,
        "parent": parent,
        "is_root": is_root,
        "include_disabled": false,
    });
    if !company.is_empty() {
        args["company"] = serde_json::Value::String(company.to_owned());
    }
    client
        .post_method(method, &args)
        .ok()
        .and_then(|payload| payload.as_array().cloned())
        .unwrap_or_default()
}

pub(crate) struct TreeNode {
    value: String,
    title: String,
    depth: i32,
    expandable: bool,
    expanded: bool,
}

pub(super) struct LoadedTree {
    title: String,
    company: String,
    nodes: Vec<TreeNode>,
}

pub(crate) fn append_frappe_tree_nodes(
    client: &ErpClient,
    method: &str,
    doctype: &str,
    company: &str,
    parent: &str,
    is_root: bool,
    depth: i32,
    expanded_nodes: &[String],
    output: &mut Vec<TreeNode>,
) {
    if depth > 8 || output.len() > 300 {
        return;
    }
    for node in frappe_tree_children(client, method, doctype, company, parent, is_root) {
        let value = node.get("value").and_then(|item| item.as_str()).unwrap_or_default().to_owned();
        if value.is_empty() {
            continue;
        }
        let title = node
            .get("title")
            .or_else(|| node.get("account_name"))
            .or_else(|| node.get("cost_center_name"))
            .and_then(|item| item.as_str())
            .unwrap_or(value.as_str())
            .to_owned();
        let expandable = node.get("expandable").and_then(|item| item.as_i64()).unwrap_or(0) != 0;
        let expanded = expanded_nodes.iter().any(|expanded| expanded == &value);
        output.push(TreeNode { value: value.clone(), title, depth, expandable, expanded });
        if expandable && expanded {
            append_frappe_tree_nodes(
                client,
                method,
                doctype,
                company,
                &value,
                false,
                depth + 1,
                expanded_nodes,
                output,
            );
        }
    }
}

pub(super) fn load_frappe_tree(
    client: &ErpClient,
    meta: &serde_json::Value,
    doctype: &str,
    expanded: &[String],
) -> LoadedTree {
    let js = meta.get("__tree_js").and_then(|value| value.as_str()).unwrap_or_default();
    let title = frappe_js_string_setting(js, "title").unwrap_or_else(|| format!("{doctype} Tree"));
    let method = frappe_js_string_setting(js, "get_tree_nodes")
        .unwrap_or_else(|| "frappe.desk.treeview.get_children".to_owned());
    let uses_company_filter = js.contains("fieldname: \"company\"") || js.contains("fieldname:\"company\"");
    let company = if uses_company_filter {
        client
            .post_method(
                "frappe.client.get_list",
                &serde_json::json!({"doctype":"Company","fields":["name"],"limit_page_length":1,"order_by":"name asc"}),
            )
            .ok()
            .and_then(|payload| payload.as_array().cloned())
            .and_then(|rows| rows.first()?.get("name")?.as_str().map(str::to_owned))
            .unwrap_or_default()
    } else {
        String::new()
    };
    let configured_root = frappe_js_string_setting(js, "root_label").unwrap_or_else(|| doctype.to_owned());
    let root_label = if uses_company_filter && !company.is_empty() { company.clone() } else { configured_root };
    let api_parent = if uses_company_filter { root_label.clone() } else { String::new() };
    let mut nodes = vec![TreeNode {
        value: root_label.clone(),
        title: root_label,
        depth: 0,
        expandable: true,
        expanded: true,
    }];
    append_frappe_tree_nodes(
        client,
        &method,
        doctype,
        &company,
        &api_parent,
        true,
        1,
        expanded,
        &mut nodes,
    );
    LoadedTree { title, company, nodes }
}

pub(super) fn apply_frappe_tree(app: &AppWindow, tree: LoadedTree) {
    let LoadedTree { title, company, nodes } = tree;
    let nodes = nodes.into_iter().map(|node| FrappeTreeNode {
        value: node.value.into(),
        title: node.title.into(),
        depth: node.depth,
        expandable: node.expandable,
        expanded: node.expanded,
        is_root: node.depth == 0,
        balance: "".into(),
    }).collect();
    app.set_frappe_tree_title(title.into());
    app.set_frappe_tree_company(company.into());
    app.set_frappe_tree_nodes(slint_model(nodes));
    app.set_frappe_tree_loading(false);
    app.set_frappe_tree_error_message("".into());
}

