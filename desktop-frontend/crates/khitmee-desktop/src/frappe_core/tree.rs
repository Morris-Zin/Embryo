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

fn tree_node(raw: &serde_json::Value, depth: i32, expanded: bool) -> Option<TreeNode> {
    let value = raw["value"].as_str()?.to_owned();
    if value.is_empty() {
        return None;
    }
    let title = raw.get("title")
        .or_else(|| raw.get("account_name"))
        .or_else(|| raw.get("cost_center_name"))
        .and_then(|item| item.as_str())
        .unwrap_or(&value)
        .to_owned();
    let expandable = frappe_truthy(raw.get("expandable"));
    Some(TreeNode { value, title, depth, expandable, expanded: expandable && expanded })
}

fn project_tree_node(node: TreeNode) -> FrappeTreeNode {
    FrappeTreeNode {
        value: node.value.into(),
        title: node.title.into(),
        depth: node.depth,
        expandable: node.expandable,
        expanded: node.expanded,
        is_root: node.depth == 0,
        balance: "".into(),
    }
}

struct FetchedChildren {
    rows: Vec<serde_json::Value>,
    branches: HashMap<usize, FetchedChildren>,
}

struct MissingChildren {
    path: Vec<usize>,
    parent: String,
    is_root: bool,
}

const TREE_FETCH_BATCH: usize = 8;

fn project_fetched_tree(
    fetched: Option<&FetchedChildren>,
    path: &mut Vec<usize>,
    parent: &str,
    is_root: bool,
    depth: i32,
    expanded_nodes: Option<&[String]>,
    output: &mut Vec<TreeNode>,
    missing: &mut Vec<MissingChildren>,
    estimate: usize,
    reserved: &mut usize,
) {
    if depth > 8 || output.len() + *reserved > 300 {
        return;
    }
    let Some(fetched) = fetched else {
        missing.push(MissingChildren { path: path.clone(), parent: parent.to_owned(), is_root });
        *reserved += estimate;
        return;
    };
    for (index, raw) in fetched.rows.iter().enumerate() {
        let expanded = expanded_nodes.is_none_or(|names| names.iter().any(|value| raw["value"].as_str() == Some(value)));
        let Some(node) = tree_node(raw, depth, expanded) else { continue };
        let branch = node.expanded.then(|| node.value.clone());
        output.push(node);
        if let Some(value) = branch {
            path.push(index);
            project_fetched_tree(
                fetched.branches.get(&index),
                path,
                &value,
                false,
                depth + 1,
                expanded_nodes,
                output,
                missing,
                estimate,
                reserved,
            );
            path.pop();
        }
    }
}

fn store_fetched_children(root: &mut Option<FetchedChildren>, path: &[usize], rows: Vec<serde_json::Value>) {
    let fetched = FetchedChildren { rows, branches: HashMap::new() };
    let Some((last, parents)) = path.split_last() else {
        *root = Some(fetched);
        return;
    };
    let Some(mut node) = root.as_mut() else { return };
    for index in parents {
        let Some(next) = node.branches.get_mut(index) else { return };
        node = next;
    }
    node.branches.insert(*last, fetched);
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
    expanded_nodes: Option<&[String]>,
    output: &mut Vec<TreeNode>,
) {
    let prefix = output.len();
    let mut fetched = None;
    let (mut responses, mut rows_seen) = (0, 0);
    loop {
        output.truncate(prefix);
        let mut missing = Vec::new();
        project_fetched_tree(
            fetched.as_ref(),
            &mut Vec::new(),
            parent,
            is_root,
            depth,
            expanded_nodes,
            output,
            &mut missing,
            rows_seen / responses.max(1),
            &mut 0,
        );
        if missing.is_empty() {
            return;
        }
        missing.truncate(TREE_FETCH_BATCH);
        let batch = std::thread::scope(|scope| {
            let handles = missing.iter().map(|request| scope.spawn(|| {
                frappe_tree_children(client, method, doctype, company, &request.parent, request.is_root, include_disabled)
            })).collect::<Vec<_>>();
            handles.into_iter().map(|handle| handle.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))).collect::<Vec<_>>()
        });
        for (request, rows) in missing.iter().zip(batch) {
            responses += 1;
            rows_seen += rows.len();
            store_fetched_children(&mut fetched, &request.path, rows);
        }
    }
}

pub(super) fn load_frappe_tree(
    client: &ErpClient,
    meta: &serde_json::Value,
    doctype: &str,
    expanded: Option<&[String]>,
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
    let nodes = nodes.into_iter().map(project_tree_node).collect();
    app.set_shell_window_title(format!("Khitmee ERPNext — {title}").into());
    app.set_shell_page_title(title.as_str().into());
    app.set_frappe_tree_company(company.into());
    app.set_frappe_tree_nodes(slint_model(nodes));
    filter_frappe_tree(app);
    app.set_frappe_tree_loading(false);
    app.set_frappe_tree_error_message("".into());
}

pub(crate) fn filter_frappe_tree(app: &AppWindow) {
    let mut nodes = app.get_frappe_tree_nodes();
    let query = app.get_frappe_tree_search().trim().to_lowercase();
    if query.is_empty() {
        app.set_frappe_tree_visible_nodes(nodes);
        return;
    }
    let deep = app.get_frappe_tree_search_nodes();
    if deep.row_count() > 0 {
        nodes = deep;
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

pub(crate) fn edit_frappe_tree_search(app: &AppWindow, state: &mut PilotState) {
    filter_frappe_tree(app);
    if app.get_frappe_tree_search().trim().is_empty() || state.desk_loads.tree_search_requested {
        return;
    }
    let Some(client) = state.erp_client.clone() else { return };
    let Some(root) = app.get_frappe_tree_nodes().row_data(0) else { return };
    let doctype = active_frappe_doctype(state).to_owned();
    let Some(meta) = state.frappe_metadata.get(&doctype).and_then(|metadata| frappe_root_meta(metadata, &doctype)) else { return };
    let method = frappe_js_string_setting(meta["__tree_js"].as_str().unwrap_or_default(), "get_tree_nodes")
        .unwrap_or_else(|| "frappe.desk.treeview.get_children".into());
    let company = app.get_frappe_tree_company().to_string();
    let root_value = root.value.to_string();
    let mut args = serde_json::json!({
        "doctype": doctype,
        "label": root_value,
        "parent": company,
        "tree_method": method,
        "is_root": true,
    });
    if !company.is_empty() {
        args["company"] = company.into();
    }
    if app.get_frappe_tree_include_disabled() {
        args["include_disabled"] = serde_json::json!(1);
    }
    state.desk_loads.tree_search_requested = true;
    super::integration::spawn_desk_background(
        app, &state.desk_loads.tree_search,
        move || client.post_method("frappe.desk.treeview.get_all_nodes", &args).ok()
            .and_then(|data| flatten_search_tree(&data, &root_value)),
        move |app, state, _, nodes| {
            if let Some(nodes) = nodes {
                app.set_frappe_tree_search_nodes(slint_model(nodes.into_iter().map(project_tree_node).collect()));
                filter_frappe_tree(app);
            } else {
                state.desk_loads.tree_search_requested = false;
            }
        },
    );
}

fn flatten_search_tree(data: &serde_json::Value, root: &str) -> Option<Vec<TreeNode>> {
    let groups = data.as_array()?.iter().filter_map(|group| {
        Some((group["parent"].as_str()?, group["data"].as_array()?))
    }).collect::<std::collections::HashMap<_, _>>();
    let mut result = vec![TreeNode {
        value: root.to_owned(), title: root.to_owned(), depth: 0, expandable: true, expanded: true,
    }];
    let mut seen = std::collections::HashSet::from([root]);
    let mut stack = groups.get(root)?.iter().rev().map(|raw| (raw, 1)).collect::<Vec<_>>();
    while let Some((raw, depth)) = stack.pop() {
        let Some(value) = raw["value"].as_str() else { continue };
        if !seen.insert(value) { continue; }
        if let Some(node) = tree_node(raw, depth, true) {
            if let Some(children) = groups.get(value) {
                stack.extend(children.iter().rev().map(|child| (child, depth + 1)));
            }
            result.push(node);
        }
    }
    Some(result)
}

pub(crate) fn reset_frappe_tree_search(app: &AppWindow, state: &mut PilotState) {
    state.desk_loads.tree_search.bump();
    state.desk_loads.tree_search_requested = false;
    app.set_frappe_tree_search("".into());
    app.set_frappe_tree_search_nodes(slint_model(Vec::new()));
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


#[cfg(test)]
#[path = "tree_load_tests.rs"]
mod tree_load_tests;
