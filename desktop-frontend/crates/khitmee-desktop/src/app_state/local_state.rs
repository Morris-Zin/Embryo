use crate::frappe_core::router::{Route, RouteTables};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

pub const DESKTOP_STATE_SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowState {
    pub width: u32,
    pub height: u32,
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub maximized: bool,
}

impl Default for WindowState {
    fn default() -> Self {
        Self {
            width: 1180,
            height: 760,
            x: None,
            y: None,
            maximized: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopState {
    pub schema_version: u32,
    pub last_route: String,
    pub window: WindowState,
    pub sidebar_collapsed: bool,
    #[serde(default)]
    pub sidebar_sections: std::collections::BTreeMap<String, bool>,
    pub theme: String,
    #[serde(default)]
    pub workspace_slugs: Vec<String>,
    #[serde(default)]
    pub workspace_names: Vec<String>,
    #[serde(default)]
    pub doctype_names: Vec<String>,
    #[serde(default)]
    pub last_page: Option<String>,
}

impl Default for DesktopState {
    fn default() -> Self {
        Self {
            schema_version: DESKTOP_STATE_SCHEMA_VERSION,
            last_route: "/app".to_owned(),
            window: WindowState::default(),
            sidebar_collapsed: false,
            sidebar_sections: Default::default(),
            theme: "system".to_owned(),
            workspace_slugs: Vec::new(),
            workspace_names: Vec::new(),
            doctype_names: Vec::new(),
            last_page: None,
        }
    }
}

impl DesktopState {
    pub fn route_tables(&self) -> RouteTables {
        let mut tables = RouteTables::new();
        // Old snapshots saved only workspace slugs.
        for slug in &self.workspace_slugs {
            if let Ok(Route::List { doctype: name }) = Route::parse(&format!("/app/{slug}")) {
                tables.workspaces_by_slug.insert(slug.clone(), name);
            }
        }
        for name in &self.workspace_names {
            tables.insert_workspace(name.clone());
        }
        for name in &self.doctype_names {
            tables.insert_doctype(name.clone());
        }
        if let Some(page) = &self.last_page {
            tables.insert_page(page.clone());
        }
        tables
    }

    pub fn normalized(mut self) -> Self {
        if self.schema_version != DESKTOP_STATE_SCHEMA_VERSION {
            return Self::default();
        }
        if self.last_route.trim().is_empty() {
            self.last_route = "/app".to_owned();
        }
        self.theme = match self.theme.as_str() {
            "light" | "dark" => self.theme,
            _ => "system".to_owned(),
        };
        self.window.width = self.window.width.clamp(1024, 7680);
        self.window.height = self.window.height.clamp(680, 4320);
        self
    }
}

pub fn default_state_path() -> PathBuf {
    if let Some(appdata) = std::env::var_os("APPDATA") {
        return PathBuf::from(appdata)
            .join("Khitmee")
            .join("desktop-state.json");
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home)
            .join(".config")
            .join("khitmee")
            .join("desktop-state.json");
    }
    PathBuf::from("desktop-state.json")
}

/// Isolate credentials and route forwarding alongside the desktop snapshot.
pub(super) fn profile_id(path: &Path) -> String {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    let path = path.to_string_lossy();
    #[cfg(windows)]
    let path = path.replace('/', "\\").to_lowercase();
    // Keep the identifier stable between builds and short enough for a named pipe.
    let hash = path.bytes().fold(0xcbf29ce484222325u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    });
    format!("{hash:016x}")
}

pub fn load_state(path: &Path) -> Result<DesktopState, String> {
    let raw = fs::read_to_string(path)
        .map_err(|err| format!("failed to read {}: {err}", path.display()))?;
    let state: DesktopState = serde_json::from_str(&raw)
        .map_err(|err| format!("failed to parse {}: {err}", path.display()))?;
    if state.schema_version != DESKTOP_STATE_SCHEMA_VERSION {
        return Err(format!(
            "unsupported desktop state schema version {} in {}",
            state.schema_version,
            path.display()
        ));
    }
    Ok(state.normalized())
}

pub fn load_state_or_default(path: &Path) -> DesktopState {
    load_state(path).unwrap_or_default()
}

pub fn save_state_atomic(path: &Path, state: &DesktopState) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("failed to create state directory {}: {err}", parent.display()))?;
    }
    let serialized = serde_json::to_string_pretty(&state.clone().normalized())
        .map_err(|err| format!("failed to serialize desktop state: {err}"))?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("desktop-state.json");
    let temp_path = path.with_file_name(format!(
        ".{file_name}.tmp-{}",
        std::process::id()
    ));
    fs::write(&temp_path, serialized)
        .map_err(|err| format!("failed to write temporary state {}: {err}", temp_path.display()))?;
    fs::rename(&temp_path, path).map_err(|err| {
        let _ = fs::remove_file(&temp_path);
        format!(
            "failed to replace {} with {}: {err}",
            path.display(),
            temp_path.display()
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp_path(name: &str) -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir()
            .join(format!("khitmee-desktop-state-test-{}-{id}", std::process::id()))
            .join(name)
    }

    #[test]
    fn desktop_state_round_trips_through_atomic_save() {
        let path = temp_path("state.json");
        let state = DesktopState {
            last_route: "/app/sales-invoice/ACC-SINV-2026-00001".to_owned(),
            window: WindowState {
                width: 1366,
                height: 768,
                x: Some(24),
                y: Some(18),
                maximized: false,
            },
            sidebar_collapsed: true,
            theme: "dark".to_owned(),
            ..DesktopState::default()
        };
        save_state_atomic(&path, &state).unwrap();
        assert_eq!(load_state(&path).unwrap(), state);
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn save_replaces_an_existing_state_file() {
        let path = temp_path("state.json");
        save_state_atomic(&path, &DesktopState::default()).unwrap();
        let replacement = DesktopState {
            last_route: "/app/query-report/General Ledger".to_owned(),
            ..DesktopState::default()
        };
        save_state_atomic(&path, &replacement).unwrap();
        assert_eq!(load_state(&path).unwrap().last_route, replacement.last_route);
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn corrupt_state_falls_back_to_default() {
        let path = temp_path("state.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "not json").unwrap();
        assert_eq!(load_state_or_default(&path), DesktopState::default());
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn unsupported_schema_is_rejected() {
        let path = temp_path("state.json");
        let mut state = DesktopState::default();
        state.schema_version = DESKTOP_STATE_SCHEMA_VERSION + 1;
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, serde_json::to_string(&state).unwrap()).unwrap();
        assert!(load_state(&path).is_err());
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn normalization_clamps_window_and_theme() {
        let state = DesktopState {
            window: WindowState {
                width: 10,
                height: 10,
                x: None,
                y: None,
                maximized: false,
            },
            theme: "surprise".to_owned(),
            last_route: String::new(),
            ..DesktopState::default()
        }
        .normalized();
        assert_eq!(state.window.width, 1024);
        assert_eq!(state.window.height, 680);
        assert_eq!(state.theme, "system");
        assert_eq!(state.last_route, "/app");
    }
}
