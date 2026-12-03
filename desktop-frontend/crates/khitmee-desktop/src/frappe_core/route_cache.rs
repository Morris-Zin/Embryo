use super::{frappe_root_meta, integration::with_desk_state, PilotState};
use crate::{runtime::spawn_erp_background, AppWindow};
use khitmee_erp::views::retry_when_busy;
use khitmee_erp::{ErpClient, ErpResult};
use khitmee_erp::workspace::WorkspacePage;
use serde::Serialize;
use serde_json::Value;
use slint::ComponentHandle;
use std::collections::hash_map::DefaultHasher;
use std::{cell::Cell, collections::HashMap, mem::size_of};
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;

const METADATA_BUDGET: usize = 8 * 1024 * 1024;

pub(crate) fn json_heap_bytes(value: &Value) -> usize {
    match value {
        Value::String(text) => text.capacity(),
        Value::Array(items) => items.capacity() * size_of::<Value>()
            + items.iter().map(json_heap_bytes).sum::<usize>(),
        Value::Object(items) => items.iter().map(|(name, value)| {
            // Include the map node overhead along with the decoded payload.
            2 * size_of::<(String, Value)>() + name.capacity() + json_heap_bytes(value)
        }).sum(),
        _ => 0,
    }
}

struct MetadataEntry {
    value: Value,
    bytes: usize,
    used: Cell<u64>,
}

#[derive(Default)]
pub(crate) struct MetadataCache {
    entries: HashMap<String, MetadataEntry>,
    clock: Cell<u64>,
    bytes: usize,
}

impl MetadataCache {
    fn tick(&self) -> u64 {
        let next = self.clock.get() + 1;
        self.clock.set(next);
        next
    }

    pub(crate) fn get(&self, doctype: &str) -> Option<&Value> {
        let entry = self.entries.get(doctype)?;
        entry.used.set(self.tick());
        Some(&entry.value)
    }

    pub(crate) fn insert(&mut self, doctype: String, value: Value) {
        self.remove(&doctype);
        let bytes = size_of::<MetadataEntry>() + doctype.capacity() + json_heap_bytes(&value);
        // A single oversized schema is still needed by the current route.
        // In that case it is the only retained schema.
        while self.bytes + bytes > METADATA_BUDGET {
            let Some(oldest) = self.entries.iter().min_by_key(|(_, entry)| entry.used.get())
                .map(|(name, _)| name.clone()) else { break };
            self.remove(&oldest);
        }
        self.bytes += bytes;
        self.entries.insert(doctype, MetadataEntry { value, bytes, used: Cell::new(self.tick()) });
    }

    pub(crate) fn remove(&mut self, doctype: &str) {
        if let Some(entry) = self.entries.remove(doctype) {
            self.bytes -= entry.bytes;
        }
    }

    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }
}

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

fn metadata_path(client: &ErpClient, doctype: &str) -> Option<PathBuf> {
    cache_path(client, "doctype-cache-v1", doctype)
}

fn write_cache(path: PathBuf, data: &impl Serialize) {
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
