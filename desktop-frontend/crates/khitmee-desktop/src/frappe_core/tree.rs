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

fn frappe_tree_settings_title(js: &str, doctype: &str) -> Option<String> {
    use std::sync::LazyLock;

    static COMMENTS_OR_STRINGS: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"(?s)"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|//[^\r\n]*|/\*.*?\*/"#).unwrap()
    });
    static SETTINGS: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r#"frappe\.treeview_settings\s*\[\s*("(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*')\s*\]\s*=\s*\{"#,
        ).unwrap()
    });
    let js = COMMENTS_OR_STRINGS.replace_all(js, |capture: &regex::Captures<'_>| {
        let text = &capture[0];
        if text.starts_with('/') { " ".to_owned() } else { text.to_owned() }
    });
    let settings = SETTINGS.captures_iter(&js).find(|capture| {
        matches!(frappe_js_lex(&capture[1]).as_slice(),
            [FrappeJsToken::String(name), FrappeJsToken::End] if name == doctype)
    })?;
    let start = settings.get(0)?.end() - 1;
    let (properties, _) = frappe_js_balanced_block(&js, start, '{', '}')?;
    let title = frappe_js_split_top_level_commas(&properties)
        .into_iter()
        .find_map(|property| {
            let (name, value) = property.split_once(':')?;
            (name.trim().trim_matches(['\'', '"']) == "title").then(|| value.trim().to_owned())
        })?;
    match frappe_js_lex(&title).as_slice() {
        [FrappeJsToken::String(text), FrappeJsToken::End] => Some(text.clone()),
        [FrappeJsToken::Identifier(function), FrappeJsToken::Operator("("), FrappeJsToken::String(text), ..]
            if function == "__" => Some(text.clone()),
        _ => None,
    }
}

fn frappe_tree_title(js: &str, doctype: &str) -> String {
    frappe_tree_settings_title(js, doctype)
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| format!("{doctype} Tree"))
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
    include_disabled: bool,
) -> Vec<serde_json::Value> {
    let mut args = serde_json::json!({
        "doctype": doctype,
        "parent": parent,
    });
    if is_root {
        args["is_root"] = serde_json::json!(true);
    }
    if include_disabled {
        args["include_disabled"] = serde_json::json!(1);
    }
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
    include_disabled: bool,
    depth: i32,
    expanded_nodes: &[String],
    output: &mut Vec<TreeNode>,
) {
    if depth > 8 || output.len() > 300 {
        return;
    }
    for node in frappe_tree_children(client, method, doctype, company, parent, is_root, include_disabled) {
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
                include_disabled,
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
    include_disabled: bool,
) -> LoadedTree {
    let js = meta.get("__tree_js").and_then(|value| value.as_str()).unwrap_or_default();
    let title = frappe_tree_title(js, doctype);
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
        include_disabled,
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
    app.set_shell_window_title(format!("Khitmee ERPNext — {title}").into());
    app.set_shell_page_title(title.as_str().into());
    app.set_frappe_tree_company(company.into());
    app.set_frappe_tree_nodes(slint_model(nodes));
    filter_frappe_tree(app);
    app.set_frappe_tree_loading(false);
    app.set_frappe_tree_error_message("".into());
}

pub(crate) fn filter_frappe_tree(app: &AppWindow) {
    use slint::Model;

    let nodes = app.get_frappe_tree_nodes();
    let query = app.get_frappe_tree_search().trim().to_lowercase();
    if query.is_empty() {
        app.set_frappe_tree_visible_nodes(nodes);
        return;
    }
    let mut visible = Vec::new();
    let mut ancestors = Vec::new();
    let mut last_visible = None;
    for (index, node) in nodes.iter().enumerate() {
        ancestors.truncate(node.depth as usize);
        if node.title.to_lowercase().contains(&query) || node.value.to_lowercase().contains(&query) {
            for (ancestor_index, ancestor) in &ancestors {
                if last_visible.is_none_or(|last| *ancestor_index > last) {
                    visible.push(FrappeTreeNode::clone(ancestor));
                    last_visible = Some(*ancestor_index);
                }
            }
            visible.push(node.clone());
            last_visible = Some(index);
        }
        ancestors.push((index, node));
    }
    app.set_frappe_tree_visible_nodes(slint_model(visible));
}

#[cfg(test)]
mod tests {
    use super::frappe_tree_title;

    #[test]
    fn tree_title_uses_the_settings_title() {
        assert_eq!(
            frappe_tree_title(r#"
              frappe.treeview_settings["Cost Center"] = { title: "Cost Center" };
              frappe.treeview_settings["Account"] = {
                // Use the site's chart title.
                title: __("Chart of Accounts"),
                onload(tree) { tree.show({ title: __("Nested title") }); },
                // The user's settings may contain apostrophes.
            };"#, "Account"),
            "Chart of Accounts",
        );
        assert_eq!(
            frappe_tree_title("frappe.treeview_settings['BOM'] = { 'title': 'BOM' };", "BOM"),
            "BOM",
        );
    }

    #[test]
    fn tree_title_defaults_when_no_top_level_title_is_set() {
        assert_eq!(
            frappe_tree_title(r#"frappe.treeview_settings["Warehouse"] = {
                onload(tree) { tree.show({ title: __("Nested title") }); },
            };"#, "Warehouse"),
            "Warehouse Tree",
        );
        assert_eq!(frappe_tree_title("", "Department"), "Department Tree");
        assert_eq!(
            frappe_tree_title(r#"frappe.treeview_settings["Cost Center"] = { title: "" };"#, "Cost Center"),
            "Cost Center Tree",
        );
    }
}

