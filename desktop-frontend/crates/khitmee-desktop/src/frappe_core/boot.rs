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

pub(crate) fn live_erp_client(state: &mut PilotState) -> Option<ErpClient> {
    if state.erp_client.is_none() {
        let config = state.runtime_config.clone()?;
        state.erp_client = ErpClient::login(&config.base_url, &config.username, &config.password).ok();
    }
    let client = state.erp_client.clone()?;
    // A client handed over by the Desk login may arrive without this state's
    // site defaults; without them amounts would carry the fallback currency.
    // `system_defaults` is cached on the client after the first call.
    if state.sysdefaults == khitmee_erp::sysdefaults::SysDefaults::default() {
        state.sysdefaults = client.system_defaults();
        crate::format::set_site_sysdefaults(state.sysdefaults.clone());
    }
    Some(client)
}

pub(crate) fn active_frappe_doctype(state: &PilotState) -> &str {
    state
        .frappe_doctypes
        .get(state.frappe_active_doctype)
        .map(String::as_str)
        .unwrap_or("")
}

pub(crate) fn frappe_company_doc<'a>(
    boot: Option<&'a serde_json::Value>,
    company: Option<&serde_json::Value>,
) -> Option<&'a serde_json::Value> {
    let company = company?;
    boot?.get("docs")?.as_array()?.iter().find(|doc| {
        doc.get("doctype").and_then(|value| value.as_str()) == Some(":Company")
            && doc.get("name") == Some(company)
    })
}

pub(crate) fn frappe_perpetual_inventory_enabled(
    boot: Option<&serde_json::Value>,
    document: &serde_json::Value,
) -> Option<bool> {
    let company = frappe_company_doc(boot, document.get("company"))?;
    let enabled = match company.get("enable_perpetual_inventory") {
        Some(serde_json::Value::Bool(flag)) => *flag,
        Some(serde_json::Value::Number(number)) => number.as_f64().unwrap_or_default() != 0.0,
        Some(serde_json::Value::String(text)) => text.trim().parse::<f64>().unwrap_or_default() != 0.0,
        _ => false,
    };
    Some(enabled)
}

pub(crate) fn frappe_extract_boot(html: &str) -> Option<serde_json::Value> {
    let start = html.find("frappe.boot = ")? + "frappe.boot = ".len();
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (offset, character) in html[start..].char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_string = false;
            }
            continue;
        }
        if character == '"' {
            in_string = true;
        } else if character == '{' {
            depth += 1;
        } else if character == '}' {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return serde_json::from_str(&html[start..start + offset + 1]).ok();
            }
        }
    }
    None
}

pub(crate) fn frappe_boot_for(state: &mut PilotState, client: &ErpClient) -> Option<serde_json::Value> {
    if state.frappe_boot.is_none() {
        state.frappe_boot = client
            .app_html()
            .ok()
            .and_then(|html| frappe_extract_boot(&html));
    }
    state.frappe_boot.clone()
}

pub(crate) fn frappe_shell_for_doctype(boot: Option<&serde_json::Value>, doctype: &str, fallback: &str) -> String {
    boot.and_then(|boot| boot.get("canonical_shell"))
        .and_then(|shells| shells.get("DocType"))
        .and_then(|doctypes| doctypes.get(doctype))
        .and_then(|value| value.as_str())
        .unwrap_or(fallback)
        .to_owned()
}

pub(crate) fn frappe_sidebar_title(boot: Option<&serde_json::Value>, shell: &str) -> String {
    boot.and_then(|boot| boot.get("module_sidebars"))
        .and_then(|sidebars| sidebars.get(shell))
        .and_then(|sidebar| sidebar.get("label"))
        .and_then(|value| value.as_str())
        .unwrap_or(shell)
        .to_owned()
}

fn frappe_workspace_words(value: &str) -> Vec<String> {
    value
        .split(|character: char| !character.is_ascii_alphanumeric())
        .filter(|word| word.len() >= 3)
        .map(str::to_owned)
        .collect()
}

fn frappe_common_prefix_len(left: &str, right: &str) -> usize {
    left.chars()
        .zip(right.chars())
        .take_while(|(left, right)| left == right)
        .count()
}

fn frappe_workspace_score(workspace: &str, doctype: &str) -> usize {
    let workspace_words = frappe_workspace_words(&workspace.to_lowercase());
    let doctype_words = frappe_workspace_words(&doctype.to_lowercase());
    let mut best = 0usize;
    for doctype_word in &doctype_words {
        for workspace_word in &workspace_words {
            let prefix = frappe_common_prefix_len(doctype_word, workspace_word);
            let score = if doctype_word == workspace_word {
                100 + prefix
            } else if prefix >= 5 {
                prefix
            } else {
                0
            };
            best = best.max(score);
        }
    }
    best
}

pub(crate) fn frappe_workspace_for_doctype(
    boot: Option<&serde_json::Value>,
    shell: &str,
    doctype: &str,
) -> String {
    let candidates = boot
        .and_then(|boot| boot.get("workspaces"))
        .and_then(|workspaces| workspaces.get("pages"))
        .and_then(|pages| pages.as_array())
        .map(|pages| {
            pages
                .iter()
                .filter(|page| {
                    page.get("module")
                        .and_then(|value| value.as_str())
                        .is_some_and(|module| module.eq_ignore_ascii_case(shell))
                })
                .filter_map(|page| {
                    page.get("name")
                        .or_else(|| page.get("title"))
                        .and_then(|value| value.as_str())
                        .map(str::to_owned)
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if let Some((workspace, _)) = candidates
        .iter()
        .map(|workspace| (workspace, frappe_workspace_score(workspace, doctype)))
        .max_by_key(|(_, score)| *score)
        .filter(|(_, score)| *score > 0)
    {
        return workspace.clone();
    }
    if let Some(workspace) = boot
        .and_then(|boot| boot.get("module_sidebars"))
        .and_then(|sidebars| sidebars.get(shell))
        .and_then(|sidebar| sidebar.get("workspaces"))
        .and_then(|workspaces| workspaces.as_array())
        .and_then(|workspaces| workspaces.first())
        .and_then(|value| value.as_str())
        .filter(|value| !value.trim().is_empty())
    {
        return workspace.to_owned();
    }
    candidates.first().cloned().unwrap_or_else(|| shell.to_owned())
}

pub(crate) fn frappe_svg_attr<'a>(tag: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("{key}=\"");
    let start = tag.find(&needle)? + needle.len();
    let end = tag[start..].find('"')? + start;
    Some(&tag[start..end])
}

pub(crate) fn frappe_standalone_icon_svg(sprite: &str, icon_name: &str) -> Option<String> {
    let id = format!("id=\"icon-{icon_name}\"");
    let id_position = sprite.find(&id)?;
    let symbol_start = sprite[..id_position].rfind("<symbol")?;
    let open_end = sprite[symbol_start..].find('>')? + symbol_start;
    let close_start = sprite[open_end..].find("</symbol>")? + open_end;
    let open_tag = &sprite[symbol_start..=open_end];
    let view_box = frappe_svg_attr(open_tag, "viewBox").unwrap_or("0 0 24 24");
    let inner = &sprite[open_end + 1..close_start];
    let inner = inner
        .replace("currentColor", "#4c5a67")
        .replace("class=\"soft-body\"", "fill=\"#4c5a67\" fill-opacity=\"0.1\" stroke=\"none\"")
        .replace("class=\"soft-layer\"", "fill=\"#4c5a67\" fill-opacity=\"0.1\" stroke=\"none\"")
        .replace("class=\"soft-accent\"", "fill=\"#4c5a67\" fill-opacity=\"0.5\" stroke=\"none\"")
        .replace("class=\"soft-accent-line\"", "stroke-opacity=\"0.5\"");
    Some(format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"{view_box}\" fill=\"none\" stroke=\"#4c5a67\" stroke-width=\"1.5\" stroke-linecap=\"round\" stroke-linejoin=\"round\">{inner}</svg>"
    ))
}

// Load sprite text alongside route data. Slint images are created only by the UI thread.
pub(super) fn load_route_sprites(
    client: &ErpClient,
    boot: Option<&serde_json::Value>,
    meta: &serde_json::Value,
    doctype: &str,
    known_paths: &[String],
) -> HashMap<String, String> {
    let module = meta.get("module").and_then(|value| value.as_str()).unwrap_or("Desk");
    let shell = frappe_shell_for_doctype(boot, doctype, module);
    let app = frappe_app_for_shell(boot, &shell);
    let paths = [
        "assets/frappe/icons/lucide/icons.svg".to_owned(),
        "assets/frappe/icons/module-icons.svg".to_owned(),
        format!("assets/{app}/icons/module-icons.svg"),
    ];
    let mut missing = paths.into_iter().filter(|path| !known_paths.contains(path)).collect::<Vec<_>>();
    missing.sort();
    missing.dedup();
    std::thread::scope(|scope| {
        let requests = missing.into_iter().map(|path| scope.spawn(move || {
            let sprite = client.asset_text(&path).or_else(|error| {
                if path == "assets/frappe/icons/lucide/icons.svg" {
                    client.asset_text("assets/frappe/icons/lucide.svg")
                } else {
                    Err(error)
                }
            });
            (path, sprite.unwrap_or_default())
        })).collect::<Vec<_>>();
        requests.into_iter().map(|request| request.join().expect("Desk icon sprite request")).collect()
    })
}

pub(super) fn route_boot(client: &ErpClient, boot: Option<serde_json::Value>) -> Option<serde_json::Value> {
    boot.or_else(|| client.app_html().ok().and_then(|html| frappe_extract_boot(&html)))
}

pub(crate) fn frappe_icon_image(
    state: &mut PilotState,
    app_name: &str,
    icon_name: Option<&str>,
) -> slint::Image {
    let Some(icon_name) = icon_name.map(str::trim).filter(|value| !value.is_empty()) else {
        return slint::Image::default();
    };
    let cache_key = format!("{app_name}:{icon_name}");
    if let Some(image) = state.frappe_icon_cache.get(&cache_key) {
        return image.clone();
    }
    let soft = icon_name.ends_with("-soft");
    let mut paths = if soft {
        vec![
            format!("assets/{app_name}/icons/module-icons.svg"),
            "assets/frappe/icons/module-icons.svg".to_owned(),
        ]
    } else {
        vec![
            "assets/frappe/icons/lucide/icons.svg".to_owned(),
            format!("assets/{app_name}/icons/module-icons.svg"),
            "assets/frappe/icons/module-icons.svg".to_owned(),
        ]
    };
    paths.dedup();
    let mut image = slint::Image::default();
    for path in paths {
        let Some(sprite) = state.frappe_icon_sprites.get(&path) else {
            continue;
        };
        if let Some(svg) = frappe_standalone_icon_svg(sprite, icon_name) {
            if let Ok(loaded) = slint::Image::load_from_svg_data(svg.as_bytes()) {
                image = loaded;
                break;
            }
        }
    }
    state.frappe_icon_cache.insert(cache_key, image.clone());
    image
}

pub(crate) fn frappe_app_for_shell(boot: Option<&serde_json::Value>, module: &str) -> String {
    let Some(dock) = boot
        .and_then(|boot| boot.get("dock"))
        .and_then(|value| value.as_object())
    else {
        return "erpnext".to_owned();
    };
    for (app, items) in dock {
        if items.as_array().is_some_and(|items| {
            items.iter().any(|item| {
                item.get("link_to").and_then(|value| value.as_str()) == Some(module)
                    && item.get("hidden").and_then(|value| value.as_i64()).unwrap_or(0) == 0
            })
        }) {
            return app.clone();
        }
    }
    if dock.contains_key("erpnext") {
        "erpnext".to_owned()
    } else {
        dock.keys().next().cloned().unwrap_or_else(|| "frappe".to_owned())
    }
}

pub(crate) fn frappe_dock_items(
    boot: Option<&serde_json::Value>,
    module: &str,
    state: &mut PilotState,
) -> Vec<FrappeDockItem> {
    let app_name = frappe_app_for_shell(boot, module);
    let mut rows = Vec::new();
    for (slot, label, icon) in [
        (0usize, "Search", "search"),
        (1, "Notifications", "bell"),
        (2, "Flow", "flow"),
    ] {
        rows.push(FrappeDockItem {
            label: label.into(),
            active: false,
            utility: true,
            slot: slot as i32,
            icon: frappe_icon_image(state, "frappe", Some(icon)),
        });
    }
    let items = boot
        .and_then(|boot| boot.get("dock"))
        .and_then(|dock| dock.get(&app_name))
        .and_then(|items| items.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    rows.extend(
        items
            .iter()
            .filter(|item| item.get("hidden").and_then(|value| value.as_i64()).unwrap_or(0) == 0)
            .enumerate()
            .map(|(slot, item)| {
                let label = item
                    .get("title")
                    .and_then(|value| value.as_str())
                    .or_else(|| item.get("link_to").and_then(|value| value.as_str()))
                    .unwrap_or_default();
                let link_to = item.get("link_to").and_then(|value| value.as_str()).unwrap_or_default();
                FrappeDockItem {
                    label: label.into(),
                    active: link_to == module,
                    utility: false,
                    slot: slot as i32,
                    icon: frappe_icon_image(
                        state,
                        &app_name,
                        item.get("icon").and_then(|value| value.as_str()),
                    ),
                }
            }),
    );
    rows
}

pub(crate) fn frappe_sidebar_nav_items<F>(
    boot: Option<&serde_json::Value>,
    module: &str,
    active_doctype: &str,
    mut icon_image: F,
) -> Vec<(FrappeNavItem, Option<String>)>
where
    F: FnMut(Option<&str>) -> slint::Image,
{
    // Frappe renders promotional app-switch banners at the end of CRM/Support
    // sidebars for System Managers (frappe/ui/sidebar/sidebar.js). The label
    // depends on whether the companion app is installed, read from boot apps_data.
    let promo_label = {
        let roles: Vec<&str> = boot
            .and_then(|boot| boot.get("user"))
            .and_then(|user| user.get("roles"))
            .and_then(|roles| roles.as_array())
            .map(|roles| roles.iter().filter_map(|role| role.as_str()).collect())
            .unwrap_or_default();
        let is_system_manager = roles.iter().any(|role| *role == "System Manager") || roles.is_empty();
        let suggestions_disabled = boot
            .and_then(|boot| boot.get("defaults"))
            .and_then(|defaults| defaults.get("disable_product_suggestion"))
            .and_then(|value| value.as_str().map(|text| text == "1").or_else(|| value.as_i64().map(|number| number != 0)))
            .unwrap_or(false);
        let app_installed = |name: &str| boot
            .and_then(|boot| boot.get("apps_data"))
            .and_then(|apps_data| apps_data.get("apps"))
            .and_then(|apps| apps.as_array())
            .is_some_and(|apps| apps.iter().any(|app| app.get("name").and_then(|value| value.as_str()) == Some(name)));
        if !is_system_manager || suggestions_disabled {
            None
        } else if module == "CRM" {
            Some(if app_installed("crm") { "Switch to CRM" } else { "Switch to Frappe CRM" })
        } else if module == "Support" {
            Some("Switch to Helpdesk")
        } else {
            None
        }
    };
    let Some(items) = boot
        .and_then(|boot| boot.get("module_sidebars"))
        .and_then(|sidebars| sidebars.get(module))
        .and_then(|sidebar| sidebar.get("items"))
        .and_then(|items| items.as_array())
    else {
        return Vec::new();
    };
    let boolish = |item: &serde_json::Value, key: &str| {
        item.get(key).and_then(|value| value.as_i64()).unwrap_or(0) != 0
    };
    let mut rows = Vec::new();
    let mut index = 0usize;
    while index < items.len() {
        let item = &items[index];
        let item_type = item.get("type").and_then(|value| value.as_str()).unwrap_or_default();
        let label = item
            .get("label")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .trim()
            .to_owned();
        if label.is_empty() {
            index += 1;
            continue;
        }
        if item_type == "Section Break" {
            let mut child_index = index + 1;
            let mut active_in_section = false;
            while child_index < items.len()
                && items[child_index].get("child").and_then(|value| value.as_i64()).unwrap_or(0) != 0
            {
                let child = &items[child_index];
                if child.get("link_type").and_then(|value| value.as_str()) == Some("DocType")
                    && child.get("link_to").and_then(|value| value.as_str()) == Some(active_doctype)
                {
                    active_in_section = true;
                }
                child_index += 1;
            }
            let expanded = active_in_section || !boolish(item, "keep_closed");
            rows.push((
                FrappeNavItem {
                    label: label.into(),
                    active: false,
                    level: 0,
                    section: true,
                    icon: icon_image(item.get("icon").and_then(|value| value.as_str())),
                },
                None,
            ));
            if expanded {
                for child in &items[index + 1..child_index] {
                    let child_label = child
                        .get("label")
                        .and_then(|value| value.as_str())
                        .unwrap_or_default()
                        .trim()
                        .to_owned();
                    let link_to = child
                        .get("link_to")
                        .and_then(|value| value.as_str())
                        .unwrap_or_default();
                    if child_label.is_empty() {
                        continue;
                    }
                    let is_doctype_link = child.get("link_type").and_then(|value| value.as_str()) == Some("DocType") && !link_to.is_empty();
                    rows.push((
                        FrappeNavItem {
                            label: child_label.into(),
                            active: is_doctype_link && link_to == active_doctype,
                            level: 1,
                            section: false,
                            icon: icon_image(child.get("icon").and_then(|value| value.as_str())),
                        },
                        if is_doctype_link { Some(link_to.to_owned()) } else { None },
                    ));
                }
            }
            index = child_index;
            continue;
        }
        if item_type == "Link" && !boolish(item, "child") {
            let link_to = item
                .get("link_to")
                .and_then(|value| value.as_str())
                .unwrap_or_default();
            let target = if item.get("link_type").and_then(|value| value.as_str()) == Some("DocType")
                && !link_to.is_empty()
            {
                Some(link_to.to_owned())
            } else {
                None
            };
            rows.push((
                FrappeNavItem {
                    label: label.into(),
                    active: link_to == active_doctype,
                    level: 0,
                    section: false,
                    icon: icon_image(item.get("icon").and_then(|value| value.as_str())),
                },
                target,
            ));
        }
        index += 1;
    }
    if let Some(promo) = promo_label {
        rows.push((
            FrappeNavItem {
                label: promo.into(),
                active: false,
                level: 0,
                section: false,
                icon: slint::Image::default(),
            },
            None,
        ));
    }
    rows
}

pub(crate) fn frappe_metadata_for(
    state: &mut PilotState,
    client: &ErpClient,
    doctype: &str,
) -> Option<serde_json::Value> {
    if !state.frappe_metadata.contains_key(doctype) {
        let payload = crate::frappe_fetch_doctype_metadata(client, doctype).ok()?;
        state.frappe_metadata.insert(doctype.to_owned(), payload);
    }
    state.frappe_metadata.get(doctype).cloned()
}

pub(crate) fn frappe_root_meta(payload: &serde_json::Value, doctype: &str) -> Option<serde_json::Value> {
    frappe_root_meta_ref(payload, doctype).cloned()
}

pub(super) fn frappe_root_meta_ref<'a>(payload: &'a serde_json::Value, doctype: &str) -> Option<&'a serde_json::Value> {
    frappe_meta_docs(payload).iter().find(|doc| doc.get("name").and_then(|value| value.as_str()) == Some(doctype))
}

pub(crate) fn frappe_meta_docs(payload: &serde_json::Value) -> &[serde_json::Value] {
    payload
        .get("docs")
        .and_then(|value| value.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

pub(crate) fn frappe_fields(meta: &serde_json::Value) -> &[serde_json::Value] {
    meta.get("fields")
        .and_then(|value| value.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

pub(crate) fn frappe_boolish(value: Option<&serde_json::Value>) -> bool {
    value.and_then(|value| value.as_i64()).unwrap_or(0) != 0
}

pub(crate) fn frappe_grouped_number(number: f64, precision: usize) -> String {
    let normalized = if number == 0.0 { 0.0 } else { number };
    let raw = format!("{normalized:.precision$}");
    let negative = raw.starts_with('-');
    let unsigned = raw.trim_start_matches('-');
    let (integer, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    let mut grouped = String::new();
    for (index, ch) in integer.chars().enumerate() {
        let remaining = integer.len() - index;
        if index > 0 && remaining % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    if negative {
        grouped.insert(0, '-');
    }
    if precision > 0 && !fraction.is_empty() {
        grouped.push('.');
        grouped.push_str(fraction);
    }
    grouped
}



pub(super) fn frappe_company_currency<'a>(
    boot: Option<&'a serde_json::Value>,
    document: &serde_json::Value,
) -> Option<&'a str> {
    let company = document["company"].as_str()?;
    boot?["docs"].as_array()?.iter()
        .find(|doc| doc["doctype"] == ":Company" && doc["name"] == company)?
        ["default_currency"].as_str()
}

pub(super) fn frappe_currency_options<'a>(
    meta: &'a serde_json::Value,
    fieldname: &str,
) -> &'a str {
    frappe_fields(meta)
        .iter()
        .find(|field| field.get("fieldname").and_then(|value| value.as_str()) == Some(fieldname))
        .and_then(|field| field["options"].as_str())
        .unwrap_or_default()
}

pub(super) fn frappe_currency_code<'a>(
    boot: Option<&'a serde_json::Value>,
    row: &'a serde_json::Value,
    parent: &'a serde_json::Value,
    options: &'a str,
    default_code: &'a str,
) -> &'a str {
    let nonempty = |value: &'a serde_json::Value| {
        value.as_str().map(str::trim).filter(|text| !text.is_empty())
    };
    let row_or_parent = |field: &str| nonempty(&row[field]).or_else(|| nonempty(&parent[field]));
    crate::format::currency_from_options(options, |option| {
        let mut parts = option.split(':');
        match (parts.next(), parts.next(), parts.next(), parts.next()) {
            (Some(doctype), Some(link), Some(field), None) => {
                let name = row_or_parent(link).or_else(|| {
                    let default = &boot?["user"]["defaults"][link];
                    if journal_currency_fallback(boot, parent).is_some() {
                        super::transaction_defaults::user_default(default)
                    } else {
                        nonempty(default)
                    }
                })?;
                boot?["docs"].as_array()?.iter()
                    .find(|doc| doc["name"] == name && doc["doctype"].as_str()
                        .is_some_and(|kind| kind.trim_start_matches(':') == doctype))
                    .and_then(|doc| nonempty(&doc[field]))
            }
            (Some(field), None, None, None) => row_or_parent(field),
            _ => None,
        }
    })
    .or_else(|| frappe_company_currency(boot, row))
    .or_else(|| frappe_company_currency(boot, parent))
    .or_else(|| journal_currency_fallback(boot, parent))
    .unwrap_or(default_code)
}

pub(super) fn journal_currency_fallback<'a>(
    boot: Option<&'a serde_json::Value>, doc: &serde_json::Value,
) -> Option<&'a str> {
    (doc["doctype"] == "Journal Entry" && super::list::frappe_js_truthy(&doc["__islocal"])
        && !super::list::frappe_js_truthy(&doc["company"]))
        .then(|| boot.and_then(|boot| boot["sysdefaults"]["currency"].as_str())
            .filter(|code| !code.is_empty()).unwrap_or("USD"))
}

pub(super) fn load_currency_symbol(client: &ErpClient, code: &str) -> String {
    client.get_document("Currency", code).ok()
        .and_then(|currency| currency.get("symbol").and_then(|value| value.as_str()).map(str::to_owned))
        .filter(|symbol| !symbol.is_empty())
        .unwrap_or_else(|| code.to_owned())
}

pub(super) fn frappe_boot_currency_symbol<'a>(boot: Option<&'a serde_json::Value>, code: &str) -> Option<&'a str> {
    boot?["docs"].as_array()?.iter()
        .find(|doc| doc["doctype"] == ":Currency" && doc["name"] == code)
        .and_then(|doc| doc["symbol"].as_str())
        .filter(|symbol| !symbol.is_empty())
}

fn frappe_currency_symbol<'a>(
    boot: Option<&'a serde_json::Value>,
    cached: &'a HashMap<String, String>,
    defaults: &'a crate::SysDefaults,
    code: &'a str,
) -> &'a str {
    frappe_boot_currency_symbol(boot, code)
        .or_else(|| cached.get(code).map(String::as_str))
        .or_else(|| {
            (code == defaults.default_currency && !defaults.currency_symbol.is_empty())
                .then_some(defaults.currency_symbol.as_str())
        })
        .unwrap_or(code)
}

pub(crate) fn frappe_currency_symbol_for_field(
    state: &PilotState,
    boot: Option<&serde_json::Value>,
    row: &serde_json::Value,
    parent: &serde_json::Value,
    options: &str,
    fallback: &str,
) -> String {
    let code = frappe_currency_code(boot, row, parent, options, fallback);
    if journal_currency_fallback(boot, parent).is_some() {
        return frappe_boot_currency_symbol(boot, code).unwrap_or(code).to_owned();
    }
    frappe_currency_symbol(boot, &state.frappe_currency_symbols, &state.sysdefaults, code).to_owned()
}

pub(crate) fn frappe_user_datetime_text(
    value: Option<&serde_json::Value>,
    system_time_zone: &str,
    user_time_zone: &str,
) -> Option<String> {
    use chrono::TimeZone;
    if system_time_zone == user_time_zone {
        return None;
    }
    let raw = value?.as_str()?;
    let naive = chrono::NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S%.f").ok()?;
    let system: chrono_tz::Tz = system_time_zone.parse().ok()?;
    let user: chrono_tz::Tz = user_time_zone.parse().ok()?;
    let local = system.from_local_datetime(&naive).earliest()?;
    Some(local.with_timezone(&user).format("%Y-%m-%d %H:%M:%S").to_string())
}



#[derive(Clone, Debug)]
pub(crate) struct FrappeHtmlDescriptionPart {
    pub(crate) kind: String,
    pub(crate) text: String,
}

pub(crate) fn frappe_decode_html_entities(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
}

pub(crate) fn frappe_normalize_html_inline(text: &str) -> String {
    frappe_decode_html_entities(text).split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn frappe_html_description_parts(raw: &str) -> Vec<FrappeHtmlDescriptionPart> {
    if raw.trim().is_empty() {
        return Vec::new();
    }
    if !raw.contains('<') {
        return vec![FrappeHtmlDescriptionPart { kind: "paragraph".into(), text: frappe_normalize_html_inline(raw) }];
    }
    let mut parts: Vec<FrappeHtmlDescriptionPart> = Vec::new();
    let mut mode = "paragraph";
    let mut buffer = String::new();
    let mut flush = |mode: &str, buffer: &mut String, parts: &mut Vec<FrappeHtmlDescriptionPart>| {
        let text = if mode == "pre" {
            frappe_decode_html_entities(buffer).trim_matches('\n').trim_end().to_owned()
        } else {
            frappe_normalize_html_inline(buffer)
        };
        if !text.is_empty() {
            parts.push(FrappeHtmlDescriptionPart { kind: mode.to_owned(), text });
        }
        buffer.clear();
    };
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '<' {
            buffer.push(ch);
            continue;
        }
        let mut tag = String::new();
        while let Some(next) = chars.next() {
            if next == '>' { break; }
            tag.push(next);
        }
        let closing = tag.trim_start().starts_with('/');
        let normalized = tag.trim().trim_start_matches('/').split_whitespace().next().unwrap_or_default().to_ascii_lowercase();
        if normalized == "br" {
            buffer.push('\n');
        } else if matches!(normalized.as_str(), "h1" | "h2" | "h3" | "h4" | "h5" | "h6") {
            flush(mode, &mut buffer, &mut parts);
            mode = if closing { "paragraph" } else { "heading" };
        } else if normalized == "pre" {
            flush(mode, &mut buffer, &mut parts);
            mode = if closing { "paragraph" } else { "pre" };
        } else if normalized == "p" {
            flush(mode, &mut buffer, &mut parts);
            mode = "paragraph";
        }
    }
    flush(mode, &mut buffer, &mut parts);
    if parts.is_empty() {
        parts.push(FrappeHtmlDescriptionPart { kind: "paragraph".into(), text: frappe_normalize_html_inline(raw) });
    }
    parts
}

pub(crate) fn frappe_html_part_metrics(kind: &str) -> (f32, f32, f32) {
    match kind {
        "heading" => (21.6, 15.0, 9.4),
        "pre" => (18.2, 16.0, 6.9),
        _ => (20.8, 10.0, 6.55),
    }
}

pub(crate) fn frappe_html_description_text(raw: &str) -> String {
    if !raw.contains('<') {
        return raw.to_owned();
    }
    let mut out = String::new();
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '<' {
            out.push(ch);
            continue;
        }
        let mut tag = String::new();
        while let Some(next) = chars.next() {
            if next == '>' { break; }
            tag.push(next);
        }
        let normalized = tag.trim().trim_start_matches('/').split_whitespace().next().unwrap_or_default().to_ascii_lowercase();
        if matches!(normalized.as_str(), "br" | "p" | "pre" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "div") && !out.ends_with('\n') && !out.is_empty() {
            out.push('\n');
        }
    }
    out.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .trim()
        .to_owned()
}

pub(crate) fn frappe_text_line_count(text: &str, chars_per_line: usize) -> f32 {
    if text.trim().is_empty() {
        return 0.0;
    }
    // Oracle-verified: browser word-wrap never packs lines to the theoretical
    // character capacity — words that don't fit move whole to the next line, so
    // real lines average far below capacity (oracle Flow Tool descriptions fit
    // ~30 chars in a width that theoretically holds 41). Simulate greedy word
    // wrapping instead of dividing total length by capacity.
    let limit = chars_per_line.max(1);
    text.lines()
        .map(|line| {
            let mut lines = 1usize;
            let mut current = 0usize;
            for word in line.split_whitespace() {
                let word_len = word.chars().count();
                if current == 0 {
                    current = word_len;
                } else if current + 1 + word_len <= limit {
                    current += 1 + word_len;
                } else {
                    lines += 1;
                    current = word_len;
                }
                // single words longer than the line break across lines
                if word_len > limit {
                    lines += word_len / limit;
                    current = word_len % limit;
                }
            }
            lines as f32
        })
        .sum()
}

pub(crate) fn frappe_scalar_text_with_type(
    value: Option<&serde_json::Value>,
    fieldtype: &str,
    precision: usize,
    currency_symbol: &str,
) -> String {
    let Some(value) = value else {
        return String::new();
    };
    if value.is_null() {
        return String::new();
    }
    if let Some(number) = value.as_f64() {
        let normalized = if number == 0.0 { 0.0 } else { number };
        return match fieldtype {
            "Int" | "Long Int" => frappe_grouped_number(normalized, 0),
            "Currency" => format!("{} {}", currency_symbol, frappe_grouped_number(normalized, precision.max(2))),
            "Float" | "Duration" => {
                // oracle-observed rule: zero-valued floats render at sysdefault precision
                // ("0.000") while nonzero integer-valued floats render without decimals ("500").
                let effective_precision = if normalized == 0.0 {
                    precision.max(3)
                } else if normalized.fract().abs() < f64::EPSILON {
                    0
                } else {
                    precision.max(2)
                };
                frappe_grouped_number(normalized, effective_precision)
            }
            "Percent" => {
                let effective_precision = if normalized.fract().abs() < f64::EPSILON {
                    0
                } else {
                    precision.max(2)
                };
                format!("{}%", frappe_grouped_number(normalized, effective_precision))
            }
            _ => frappe_scalar_text(Some(value), false),
        };
    }
    frappe_scalar_text(Some(value), fieldtype == "Currency")
}

pub(crate) fn frappe_scalar_text(value: Option<&serde_json::Value>, currency: bool) -> String {
    let Some(value) = value else {
        return String::new();
    };
    if value.is_null() {
        return String::new();
    }
    if let Some(text) = value.as_str() {
        return text.to_owned();
    }
    if let Some(number) = value.as_f64() {
        let normalized = if number == 0.0 { 0.0 } else { number };
        return if currency {
            crate::format::format_currency(normalized, None, &crate::format::site_sysdefaults())
        } else if normalized.fract().abs() < f64::EPSILON {
            format!("{normalized:.0}")
        } else {
            format!("{normalized:.2}")
        };
    }
    if let Some(flag) = value.as_bool() {
        return if flag { "1" } else { "0" }.to_owned();
    }
    value.to_string()
}

pub(crate) fn frappe_field_type_and_precision(meta: &serde_json::Value, fieldname: &str) -> (String, usize) {
    let Some(field) = frappe_fields(meta).iter().find(|field| {
        field.get("fieldname").and_then(|value| value.as_str()) == Some(fieldname)
    }) else {
        return (String::new(), 2);
    };
    let fieldtype = field
        .get("fieldtype")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_owned();
    let precision = field
        .get("precision")
        .and_then(|value| value.as_str().and_then(|text| text.parse::<usize>().ok()).or_else(|| value.as_u64().map(|n| n as usize)))
        .unwrap_or(2);
    (fieldtype, precision)
}

pub(crate) fn frappe_filter_definition(meta: &serde_json::Value) -> Vec<(String, String, String)> {
    let mut filters = vec![("name".to_owned(), "ID".to_owned(), "Data".to_owned())];
    let title_field = meta
        .get("title_field")
        .and_then(|value| value.as_str())
        .unwrap_or_default();
    for field in frappe_fields(meta) {
        let Some(fieldname) = field.get("fieldname").and_then(|value| value.as_str()) else {
            continue;
        };
        let is_title = fieldname == title_field;
        if !is_title && !frappe_boolish(field.get("in_standard_filter")) {
            continue;
        }
        if filters.iter().any(|(existing, _, _)| existing == fieldname) {
            continue;
        }
        filters.push((
            fieldname.to_owned(),
            field
                .get("label")
                .and_then(|value| value.as_str())
                .unwrap_or(fieldname)
                .to_owned(),
            field
                .get("fieldtype")
                .and_then(|value| value.as_str())
                .unwrap_or_default()
                .to_owned(),
        ));
    }
    // Frappe sorts standard filters to move checkboxes at the end
    // (base_list.js make_standard_filters), preserving relative order.
    let mut non_check: Vec<_> = filters.iter().filter(|(_, _, fieldtype)| fieldtype != "Check").cloned().collect();
    non_check.extend(filters.iter().filter(|(_, _, fieldtype)| fieldtype == "Check").cloned());
    non_check
}


pub(crate) fn frappe_metadata_width(field: &serde_json::Value) -> f32 {
    field
        .get("width")
        .and_then(|value| value.as_str())
        .and_then(|text| {
            let digits: String = text.chars().take_while(|character| character.is_ascii_digit()).collect();
            digits.parse::<f32>().ok()
        })
        .map(|width| width.clamp(50.0, 400.0))
        .unwrap_or(0.0)
}

pub(crate) fn frappe_month_index(unix_secs: i64) -> i64 {
    let z = unix_secs.div_euclid(86400) + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let _year = y + if m <= 2 { 1 } else { 0 };
    m - 1
}


pub(crate) fn frappe_days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let adjusted_year = year - if month <= 2 { 1 } else { 0 };
    let era = if adjusted_year >= 0 { adjusted_year } else { adjusted_year - 399 } / 400;
    let year_of_era = adjusted_year - era * 400;
    let shifted_month = month + if month > 2 { -3 } else { 9 };
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146097 + day_of_era - 719468
}

pub(crate) fn frappe_tz_offset_secs(zone: &str) -> i64 {
    // oracle prettyDate converts server timestamps with convert_to_user_tz before computing
    // day boundaries; DST is ignored in this bounded table (oracle uses the IANA database).
    match zone {
        "Asia/Rangoon" | "Asia/Yangon" => 23400,
        "Asia/Kolkata" | "Asia/Calcutta" => 19800,
        "Asia/Dhaka" => 21600,
        "Asia/Bangkok" | "Asia/Jakarta" => 25200,
        "Asia/Singapore" | "Asia/Shanghai" | "Asia/Hong_Kong" | "Asia/Taipei" | "Asia/Kuala_Lumpur" => 28800,
        "Asia/Tokyo" | "Asia/Seoul" => 32400,
        "Asia/Dubai" | "Asia/Muscat" => 14400,
        "Asia/Karachi" => 18000,
        "Asia/Kathmandu" => 20700,
        "Europe/Paris" | "Europe/Berlin" | "Europe/Madrid" | "Europe/Rome" | "Europe/Amsterdam" => 3600,
        "Europe/Moscow" => 10800,
        "America/New_York" | "America/Detroit" => -18000,
        "America/Chicago" | "America/Mexico_City" => -21600,
        "America/Denver" => -25200,
        "America/Los_Angeles" => -28800,
        "America/Sao_Paulo" => -10800,
        "Australia/Sydney" => 36000,
        "Pacific/Auckland" => 43200,
        _ => 0,
    }
}

pub(crate) fn frappe_boot_tz_offset(boot: Option<&serde_json::Value>) -> i64 {
    boot.and_then(|boot| boot.get("time_zone"))
        .and_then(|zone| zone.get("user").or_else(|| zone.get("system")))
        .and_then(|zone| zone.as_str())
        .map(frappe_tz_offset_secs)
        .unwrap_or(0)
}

pub(crate) fn frappe_relative_time_short(value: Option<&serde_json::Value>, tz_offset: i64) -> String {
    let Some(text) = value.and_then(|value| value.as_str()) else {
        return String::new();
    };
    let mut parts = text.split_whitespace();
    let date_parts = parts.next().unwrap_or_default()
        .split('-')
        .filter_map(|part| part.parse::<i64>().ok())
        .collect::<Vec<_>>();
    let time_parts = parts.next().unwrap_or_default()
        .split(':')
        .filter_map(|part| part.parse::<i64>().ok())
        .collect::<Vec<_>>();
    if date_parts.len() != 3 || time_parts.len() < 2 {
        return String::new();
    }
    let then_days = frappe_days_from_civil(date_parts[0], date_parts[1], date_parts[2]);
    let user_secs = then_days * 86400 + time_parts[0] * 3600 + time_parts[1] * 60 + time_parts.get(2).copied().unwrap_or(0) + tz_offset;
    let then_days = user_secs.div_euclid(86400);
    let then = user_secs;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    // oracle compares against user-local "now"; the host clock is UTC, so shift now equally
    let user_now = now + tz_offset;
    let diff = (user_now - then).max(0);
    let now_days = user_now.div_euclid(86400);
    let day_diff = (now_days - then_days).max(0);
    if day_diff == 0 {
        if diff < 60 { "now".into() } else if diff < 3600 { format!("{} m", diff / 60) } else { format!("{} h", diff / 3600) }
    } else if day_diff < 7 {
        format!("{} d", day_diff)
    } else if day_diff < 31 {
        format!("{} w", day_diff / 7)
    } else if day_diff < 365 {
        format!("{} M", day_diff / 30)
    } else {
        format!("{} y", day_diff / 365)
    }
}

pub(crate) fn frappe_relative_time(value: Option<&serde_json::Value>, tz_offset: i64) -> String {
    let Some(text) = value.and_then(|value| value.as_str()) else {
        return String::new();
    };
    let mut parts = text.split_whitespace();
    let date_parts = parts.next().unwrap_or_default()
        .split('-')
        .filter_map(|part| part.parse::<i64>().ok())
        .collect::<Vec<_>>();
    let time_parts = parts.next().unwrap_or_default()
        .split(':')
        .filter_map(|part| part.parse::<i64>().ok())
        .collect::<Vec<_>>();
    if date_parts.len() != 3 || time_parts.len() < 2 {
        return text.to_owned();
    }
    let then_days = frappe_days_from_civil(date_parts[0], date_parts[1], date_parts[2]);
    let then = then_days * 86400 + time_parts[0] * 3600 + time_parts[1] * 60 + time_parts.get(2).copied().unwrap_or(0) + tz_offset;
    let then_days = then.div_euclid(86400);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    let user_now = now + tz_offset;
    let diff = (user_now - then).max(0);
    let day_diff = (user_now.div_euclid(86400) - then_days).max(0);
    if day_diff == 0 {
        if diff < 60 {
            "just now".to_owned()
        } else if diff < 120 {
            "1 minute ago".to_owned()
        } else if diff < 3600 {
            format!("{} minutes ago", diff / 60)
        } else if diff < 7200 {
            "1 hour ago".to_owned()
        } else {
            format!("{} hours ago", diff / 3600)
        }
    } else if day_diff == 1 {
        "yesterday".to_owned()
    } else if day_diff < 7 {
        format!("{day_diff} days ago")
    } else if day_diff < 14 {
        "1 week ago".to_owned()
    } else if day_diff < 31 {
        format!("{} weeks ago", day_diff / 7)
    } else if day_diff < 62 {
        "1 month ago".to_owned()
    } else if day_diff < 365 {
        format!("{} months ago", day_diff / 30)
    } else if day_diff < 730 {
        "1 year ago".to_owned()
    } else {
        format!("{} years ago", day_diff / 365)
    }
}





pub(crate) fn frappe_boot_user_can(boot: Option<&serde_json::Value>, permission: &str, doctype: &str) -> bool {
    boot.and_then(|boot| boot.get("user"))
        .and_then(|user| user.get(permission))
        .and_then(|values| values.as_array())
        .is_some_and(|values| values.iter().any(|value| value.as_str() == Some(doctype)))
}



