use super::{frappe_root_meta, integration::with_desk_state, PilotState};
use crate::{runtime::spawn_erp_background, AppWindow};
use khitmee_erp::views::retry_when_busy;
use khitmee_erp::{ErpClient, ErpResult};
use serde_json::Value;
use slint::ComponentHandle;
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;

fn metadata_path(client: &ErpClient, doctype: &str) -> Option<PathBuf> {
    if client.username().is_empty() { return None; }
    let local = std::env::var_os("LOCALAPPDATA")?;
    let mut key = DefaultHasher::new();
    (client.base_url(), client.username(), doctype).hash(&mut key);
    Some(PathBuf::from(local).join("Khitmee").join("doctype-cache-v1").join(format!("{:016x}.json", key.finish())))
}

fn fetch_metadata(client: &ErpClient, doctype: &str) -> ErpResult<Value> {
    let value = retry_when_busy(|| client.doctype_metadata(doctype))?;
    if frappe_root_meta(&value, doctype).is_some() {
        if let Some(path) = metadata_path(client, doctype) {
            // One writer per route or a harmless race over identical schema. Rename
            // keeps a partial write from replacing the last usable metadata.
            let staged = path.with_extension(format!("{}.{}.tmp", std::process::id(), crate::new_client_voucher_id()));
            if let (Some(folder), Ok(bytes)) = (path.parent(), serde_json::to_vec(&value)) {
                if fs::create_dir_all(folder).is_ok() && fs::write(&staged, bytes).is_ok() {
                    let _ = fs::rename(&staged, &path);
                }
                let _ = fs::remove_file(staged);
            }
        }
    }
    Ok(value)
}

/// Returns usable cached metadata and whether it came from an earlier session.
pub(super) fn load_metadata(client: &ErpClient, doctype: &str, memory: Option<Value>) -> ErpResult<(Value, bool)> {
    if let Some(metadata) = memory {
        return Ok((metadata, false));
    }
    if let Some(value) = metadata_path(client, doctype)
        .and_then(|path| fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .filter(|value| frappe_root_meta(value, doctype).is_some())
    {
        return Ok((value, true));
    }
    fetch_metadata(client, doctype).map(|value| (value, false))
}

pub(super) fn revalidate_metadata(app: &AppWindow, state: &PilotState, doctype: String, stale: Value) {
    let Some(client) = state.erp_client.clone() else { return };
    let site = client.base_url().to_owned();
    let user = client.username().to_owned();
    spawn_erp_background(app.as_weak(), move || {
        let result = fetch_metadata(&client, &doctype);
        (doctype, result)
    }, move |_app, (doctype, result)| {
        if let Ok(current) = result {
            with_desk_state(|state, _| {
                if state.erp_client.as_ref().is_some_and(|client| client.base_url() == site && client.username() == user)
                    && state.frappe_metadata.get(&doctype) == Some(&stale)
                    && frappe_root_meta(&current, &doctype).is_some()
                {
                    if current != stale {
                        state.desk_loads.list_pages.clear();
                        state.desk_loads.form_loaded = None;
                    }
                    state.frappe_metadata.insert(doctype, current);
                }
            });
        }
    });
}

pub(crate) fn invalidate_after_write(app: &AppWindow, state: &mut PilotState, doctype: &str, name: &str) {
    state.desk_loads.list_pages.clear();
    state.desk_loads.report_columns.clear();
    state.desk_loads.form_loaded = None;
    state.desk_loads.list.bump();
    if doctype == "DocType" {
        state.frappe_metadata.remove(name);
        if let Some(path) = state.erp_client.as_ref().and_then(|client| metadata_path(client, name)) {
            spawn_erp_background(app.as_weak(), move || { let _ = fs::remove_file(path); }, |_, ()| {});
        }
    }
}
