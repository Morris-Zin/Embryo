use super::{frappe_root_meta, integration::with_desk_state, PilotState};
use crate::{runtime::spawn_erp_background, AppWindow};
use khitmee_erp::views::retry_when_busy;
use khitmee_erp::{ErpClient, ErpResult};
use khitmee_erp::workspace::WorkspacePage;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use slint::ComponentHandle;
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;

fn cache_path(client: &ErpClient, category: &str, name: &str) -> Option<PathBuf> {
    if client.username().is_empty() { return None; }
    let local = if let Some(path) = std::env::var_os("KHITMEE_STATE_DIR") {
        PathBuf::from(path).join("cache")
    } else {
        let automation = std::env::var_os("SLINT_MCP_PORT").is_some()
            || std::env::var_os("KHITMEE_ALLOW_MULTIPLE_INSTANCES").is_some();
        if automation { return None; }
        PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Khitmee")
    };
    let mut key = DefaultHasher::new();
    (client.base_url(), client.username(), name).hash(&mut key);
    Some(local.join(category).join(format!("{:016x}.json", key.finish())))
}

pub(super) fn boot_path(client: &ErpClient) -> Option<PathBuf> {
    cache_path(client, "boot-cache-v1", "boot")
}

#[derive(Serialize, Deserialize)]
struct CachedBoot {
    session: String,
    csrf_token: String,
    boot: Value,
}

fn session_key(client: &ErpClient) -> Option<String> {
    let mut key = DefaultHasher::new();
    client.session_sid()?.hash(&mut key);
    Some(format!("{:016x}", key.finish()))
}

/// Returns the boot cached for this site, user and session, restoring its CSRF token.
pub(super) fn cached_boot(client: &ErpClient, path: Option<PathBuf>) -> Option<Value> {
    let entry: CachedBoot = serde_json::from_slice(&fs::read(path?).ok()?).ok()?;
    let user = entry.boot.pointer("/user/name").and_then(Value::as_str);
    if entry.session != session_key(client)? || entry.csrf_token.is_empty() || !entry.boot.is_object()
        || user.is_some_and(|user| user != client.username())
    {
        return None;
    }
    client.set_csrf_token(entry.csrf_token);
    Some(entry.boot)
}

pub(super) fn fetch_boot(client: &ErpClient, path: Option<PathBuf>) -> Option<Value> {
    let html = retry_when_busy(|| client.app_html()).ok()?;
    let boot = super::boot::frappe_extract_boot(&html)?;
    if let (Some(path), Some(session), Some(csrf_token)) = (path, session_key(client), client.csrf_token()) {
        write_cache(path, &CachedBoot { session, csrf_token, boot: boot.clone() });
    }
    Some(boot)
}

pub(super) fn forget_boot(client: &ErpClient) {
    if let Some(path) = boot_path(client) {
        let _ = fs::remove_file(path);
    }
}

fn metadata_path(client: &ErpClient, doctype: &str) -> Option<PathBuf> {
    cache_path(client, "doctype-cache-v1", doctype)
}

pub(super) fn write_cache(path: PathBuf, data: &impl Serialize) {
    let Some(folder) = path.parent() else { return };
    let Ok(bytes) = serde_json::to_vec(data) else { return };
    let staged = path.with_extension(format!("{}.{}.tmp", std::process::id(), crate::new_client_voucher_id()));
    if fs::create_dir_all(folder).is_ok() && fs::write(&staged, bytes).is_ok() {
        let _ = fs::rename(&staged, &path);
    }
    let _ = fs::remove_file(staged);
}

pub(super) fn cached_home(client: &ErpClient, name: &str) -> Option<WorkspacePage> {
    if !name.eq_ignore_ascii_case("Home") { return None; }
    let path = cache_path(client, "home-cache-v1", name)?;
    let page: WorkspacePage = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    page.name.eq_ignore_ascii_case(name).then_some(page)
}

pub(super) fn save_home(client: &ErpClient, page: &WorkspacePage) {
    if page.name.eq_ignore_ascii_case("Home") {
        if let Some(path) = cache_path(client, "home-cache-v1", &page.name) {
            write_cache(path, page);
        }
    }
}

fn fetch_metadata(client: &ErpClient, doctype: &str) -> ErpResult<Value> {
    let value = retry_when_busy(|| client.doctype_metadata(doctype))?;
    if frappe_root_meta(&value, doctype).is_some() {
        if let Some(path) = metadata_path(client, doctype) {
            write_cache(path, &value);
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
    state.desk_loads.invalidate_write();
    if doctype == "DocType" {
        state.frappe_metadata.remove(name);
        if let Some(path) = state.erp_client.as_ref().and_then(|client| metadata_path(client, name)) {
            spawn_erp_background(app.as_weak(), move || { let _ = fs::remove_file(path); }, |_, ()| {});
        }
    }
}
