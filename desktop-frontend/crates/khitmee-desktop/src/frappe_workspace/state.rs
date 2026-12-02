use khitmee_erp::workspace::{
    merge_awesomebar_results, normalize_server_url, AwesomebarCatalog, AwesomebarResult,
    AwesomebarResultKind, SessionInfo, WorkspaceLink, WorkspacePage, WorkspaceShortcut,
    WorkspaceSidebarItem,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const DEFAULT_SERVER_URL: &str = "http://127.0.0.1:18087";
pub const AWESOMEBAR_MAX_RESULTS: usize = 99;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RememberedServerConfig {
    pub server_url: String,
    pub last_username: String,
    pub remember_server: bool,
    #[serde(default)]
    pub dark_mode: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoginFormState {
    pub server_url: String,
    pub username: String,
    pub password: String,
    pub remember_server: bool,
    pub busy: bool,
    pub error_message: String,
    pub logged_user: Option<String>,
    pub full_name: Option<String>,
    pub authenticated: bool,
}

impl LoginFormState {
    pub fn new(default_server_url: impl Into<String>) -> Self {
        let server_url = default_server_url.into();
        Self {
            server_url: if server_url.trim().is_empty() {
                DEFAULT_SERVER_URL.to_owned()
            } else {
                server_url
            },
            username: String::new(),
            password: String::new(),
            remember_server: true,
            busy: false,
            error_message: String::new(),
            logged_user: None,
            full_name: None,
            authenticated: false,
        }
    }

    pub fn validate(&self) -> Result<(String, String), String> {
        let url = normalize_server_url(&self.server_url)?;
        let user = self.username.trim();
        if user.is_empty() {
            return Err("Username is required".to_owned());
        }
        if self.password.is_empty() {
            return Err("Password is required".to_owned());
        }
        Ok((url, user.to_owned()))
    }

    pub fn mark_authenticated(&mut self, session: &SessionInfo) {
        self.server_url = session.base_url.clone();
        self.logged_user = Some(session.user.clone());
        self.full_name = session.full_name.clone();
        self.authenticated = session.authenticated;
        self.password.clear();
        self.error_message.clear();
        self.busy = false;
    }

    pub fn mark_logged_out(&mut self) {
        self.authenticated = false;
        self.logged_user = None;
        self.full_name = None;
        self.password.clear();
        self.busy = false;
    }

    pub fn user_display_name(&self) -> String {
        self.full_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or(self.logged_user.as_deref())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("Guest")
            .to_owned()
    }
}

pub fn default_config_path() -> PathBuf {
    if let Some(appdata) = std::env::var_os("APPDATA") {
        return PathBuf::from(appdata)
            .join("KhitmeeDesktop")
            .join("server_config.json");
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home)
            .join(".config")
            .join("khitmee-desktop")
            .join("server_config.json");
    }
    PathBuf::from("khitmee_server_config.json")
}

pub fn load_remembered_server(path: &Path) -> Option<RememberedServerConfig> {
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn save_remembered_server(path: &Path, config: &RememberedServerConfig) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| format!("failed to create config dir: {err}"))?;
    }
    let serialized = serde_json::to_string_pretty(config)
        .map_err(|err| format!("failed to serialize server config: {err}"))?;
    std::fs::write(path, serialized).map_err(|err| format!("failed to write server config: {err}"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkspaceNavigationTarget {
    Workspace {
        name: String,
    },
    DocTypeList {
        doctype: String,
        view: Option<String>,
    },
    DocTypeTree {
        doctype: String,
    },
    DocumentForm {
        doctype: String,
        name: String,
    },
    Report {
        report_name: String,
    },
    Dashboard {
        dashboard_name: String,
    },
    Page {
        page_name: String,
    },
    ExternalUrl {
        url: String,
    },
}

pub enum AwesomebarActivation {
    Navigate(WorkspaceNavigationTarget),
    GlobalSearch(String),
}

#[derive(Clone, Debug, Default)]
pub struct WorkspaceState {
    pub sidebar_items: Vec<WorkspaceSidebarItem>,
    pub active_workspace: String,
    pub current_page: Option<WorkspacePage>,
    pub loading: bool,
    pub error_message: String,
}

impl WorkspaceState {
    pub fn set_sidebar_items(&mut self, items: Vec<WorkspaceSidebarItem>) {
        self.sidebar_items = items;
        if self.active_workspace.is_empty() {
            let preferred = self
                .sidebar_items
                .iter()
                .find(|item| item.name.eq_ignore_ascii_case("Home"))
                .or_else(|| self.sidebar_items.first());
            if let Some(first) = preferred {
                self.active_workspace = first.name.clone();
            }
        }
    }

    pub fn set_current_page(&mut self, page: WorkspacePage) {
        self.active_workspace = page.name.clone();
        self.current_page = Some(page);
        self.loading = false;
        self.error_message.clear();
    }

    pub fn resolve_shortcut_target(
        shortcut_type: &str,
        link_to: &str,
        doc_view: &str,
    ) -> WorkspaceNavigationTarget {
        let target = link_to.trim().to_owned();
        match shortcut_type.trim().to_ascii_lowercase().as_str() {
            "report" => WorkspaceNavigationTarget::Report {
                report_name: target,
            },
            "dashboard" => WorkspaceNavigationTarget::Dashboard {
                dashboard_name: target,
            },
            "page" => WorkspaceNavigationTarget::Page { page_name: target },
            "url" => WorkspaceNavigationTarget::ExternalUrl { url: target },
            _ => {
                if doc_view.trim().eq_ignore_ascii_case("tree") {
                    WorkspaceNavigationTarget::DocTypeTree { doctype: target }
                } else {
                    let view = {
                        let v = doc_view.trim();
                        if v.is_empty() {
                            None
                        } else {
                            Some(v.to_owned())
                        }
                    };
                    WorkspaceNavigationTarget::DocTypeList {
                        doctype: target,
                        view,
                    }
                }
            }
        }
    }

    pub fn resolve_link_target(link_type: &str, link_to: &str) -> WorkspaceNavigationTarget {
        let target = link_to.trim().to_owned();
        match link_type.trim().to_ascii_lowercase().as_str() {
            "report" => WorkspaceNavigationTarget::Report {
                report_name: target,
            },
            "page" => WorkspaceNavigationTarget::Page { page_name: target },
            "dashboard" => WorkspaceNavigationTarget::Dashboard {
                dashboard_name: target,
            },
            "workspace" => WorkspaceNavigationTarget::Workspace { name: target },
            _ => WorkspaceNavigationTarget::DocTypeList {
                doctype: target,
                view: None,
            },
        }
    }

    pub fn resolve_shortcut(&self, shortcut: &WorkspaceShortcut) -> WorkspaceNavigationTarget {
        Self::resolve_shortcut_target(&shortcut.shortcut_type, &shortcut.link_to, &shortcut.doc_view)
    }

    pub fn resolve_link(&self, link: &WorkspaceLink) -> WorkspaceNavigationTarget {
        Self::resolve_link_target(&link.link_type, &link.link_to)
    }
}

#[derive(Clone, Debug, Default)]
pub struct AwesomebarState {
    pub open: bool,
    pub global_mode: bool,
    pub query: String,
    pub searching: bool,
    pub selected_index: usize,
    pub local_catalog: Vec<AwesomebarResult>,
    pub remote_results: Vec<AwesomebarResult>,
    pub visible_results: Vec<AwesomebarResult>,
    pub(super) catalog: Option<AwesomebarCatalog>,
    pub(super) revision: u64,
}

impl AwesomebarState {
    pub(super) fn clear_session(&mut self) {
        *self = Self {
            revision: self.revision + 1,
            ..Self::default()
        };
    }

    pub fn open_palette(&mut self) {
        self.open = true;
        self.global_mode = false;
        self.searching = false;
        self.revision += 1;
        self.query.clear();
        self.remote_results.clear();
        self.selected_index = 0;
        self.recompute_visible();
    }

    pub fn close_palette(&mut self) {
        self.open = false;
        self.searching = false;
        self.revision += 1;
    }

    pub fn set_query(&mut self, query: &str) {
        self.query = query.to_owned();
        self.revision += 1;
        self.searching = false;
        self.remote_results.clear();
        self.selected_index = 0;
        self.recompute_visible();
    }

    pub fn set_remote_results(&mut self, results: Vec<AwesomebarResult>) {
        self.remote_results = results;
        self.searching = false;
        self.recompute_visible();
        if !self.visible_results.is_empty() && self.selected_index >= self.visible_results.len() {
            self.selected_index = 0;
        }
    }

    pub fn move_selection(&mut self, delta: i32) {
        let len = self.visible_results.len();
        if len == 0 {
            self.selected_index = 0;
            return;
        }
        let next = (self.selected_index as isize + delta as isize).rem_euclid(len as isize);
        self.selected_index = next as usize;
    }

    pub fn activate_selected(&mut self) -> Option<WorkspaceNavigationTarget> {
        self.activate_index(self.selected_index)
    }

    pub fn activate_index(&mut self, index: usize) -> Option<WorkspaceNavigationTarget> {
        match self.activate_action(Some(index))? {
            AwesomebarActivation::Navigate(target) => Some(target),
            AwesomebarActivation::GlobalSearch(_) => None,
        }
    }

    pub fn activate_action(&mut self, index: Option<usize>) -> Option<AwesomebarActivation> {
        let index = index.unwrap_or(self.selected_index);
        let item = self.visible_results.get(index)?.clone();
        if item.route_type == "Global Search" {
            return Some(AwesomebarActivation::GlobalSearch(item.target));
        }
        self.close_palette();
        Some(AwesomebarActivation::Navigate(awesomebar_result_to_target(
            &item,
        )))
    }

    pub fn rebuild_catalog_from_workspace(
        &mut self,
        sidebar: &[WorkspaceSidebarItem],
        page: Option<&WorkspacePage>,
    ) {
        if let Some(catalog) = &mut self.catalog {
            catalog.set_workspaces(sidebar);
            for screen in 0..=4 {
                let page = crate::Route::Counter(screen);
                catalog.add_page(&page.page_title(), &page.format());
            }
            self.recompute_visible();
            return;
        }
        let mut catalog = Vec::new();
        for ws in sidebar {
            catalog.push(AwesomebarResult {
                title: ws.label.clone(),
                subtitle: if ws.module.is_empty() {
                    "Workspace".to_owned()
                } else {
                    format!("Workspace · {}", ws.module)
                },
                kind: AwesomebarResultKind::Workspace,
                route_type: AwesomebarResultKind::Workspace.as_route_type().to_owned(),
                doctype: "Workspace".to_owned(),
                target: ws.name.clone(),
                score: 12,
            });
        }

        if let Some(page) = page {
            for shortcut in &page.shortcuts {
                let kind = shortcut_kind(&shortcut.shortcut_type);
                catalog.push(AwesomebarResult {
                    title: shortcut.label.clone(),
                    subtitle: format!("{} · {}", shortcut.shortcut_type, page.title),
                    kind,
                    route_type: kind.as_route_type().to_owned(),
                    doctype: shortcut.link_to.clone(),
                    target: shortcut.link_to.clone(),
                    score: 15,
                });
            }
            for card in &page.link_cards {
                for link in &card.links {
                    let kind = shortcut_kind(&link.link_type);
                    catalog.push(AwesomebarResult {
                        title: link.label.clone(),
                        subtitle: format!("{} · {}", card.label, page.title),
                        kind,
                        route_type: kind.as_route_type().to_owned(),
                        doctype: link.link_to.clone(),
                        target: link.link_to.clone(),
                        score: 10,
                    });
                }
            }
        }

        for screen in 0..=4 {
            let page = crate::Route::Counter(screen);
            catalog.push(AwesomebarResult {
                title: format!("Open {}", page.page_title()),
                subtitle: "Page".into(),
                kind: AwesomebarResultKind::Page,
                route_type: "Page".into(),
                doctype: String::new(),
                target: page.format(),
                score: 10,
            });
        }
        self.local_catalog = catalog;
        self.recompute_visible();
    }

    pub(super) fn recompute_visible(&mut self) {
        self.visible_results = if self.global_mode {
            self.remote_results.clone()
        } else if let Some(catalog) = &self.catalog {
            catalog.search(&self.query, &self.remote_results)
        } else {
            let suggestions;
            let local_catalog = if self.query.trim().is_empty() {
                suggestions = self.local_catalog.iter()
                    .filter(|item| {
                        item.kind != AwesomebarResultKind::Page
                            || !matches!(crate::Route::parse(&item.target), Ok(crate::Route::Counter(_)))
                    })
                    .cloned()
                    .collect::<Vec<_>>();
                &suggestions
            } else {
                &self.local_catalog
            };
            merge_awesomebar_results(
                &self.query,
                local_catalog,
                &self.remote_results,
                AWESOMEBAR_MAX_RESULTS,
            )
        };
        if self.selected_index >= self.visible_results.len() {
            self.selected_index = 0;
        }
    }
}

fn shortcut_kind(raw_type: &str) -> AwesomebarResultKind {
    match raw_type.trim().to_ascii_lowercase().as_str() {
        "report" => AwesomebarResultKind::Report,
        "workspace" => AwesomebarResultKind::Workspace,
        "page" => AwesomebarResultKind::Page,
        "dashboard" => AwesomebarResultKind::Action,
        _ => AwesomebarResultKind::DocType,
    }
}

pub fn awesomebar_result_to_target(item: &AwesomebarResult) -> WorkspaceNavigationTarget {
    match item.route_type.as_str() {
        "New" | "Report Builder" => {
            return WorkspaceNavigationTarget::DocTypeList {
                doctype: item.doctype.clone(),
                view: Some(
                    if item.route_type == "New" {
                        "new"
                    } else {
                        "report"
                    }
                    .to_owned(),
                ),
            };
        }
        "Tree" => {
            return WorkspaceNavigationTarget::DocTypeTree {
                doctype: item.doctype.clone(),
            }
        }
        "URL" => {
            return WorkspaceNavigationTarget::ExternalUrl {
                url: item.target.clone(),
            }
        }
        _ => {}
    }
    match item.kind {
        AwesomebarResultKind::Workspace => WorkspaceNavigationTarget::Workspace {
            name: item.target.clone(),
        },
        AwesomebarResultKind::Report => WorkspaceNavigationTarget::Report {
            report_name: item.target.clone(),
        },
        AwesomebarResultKind::Document => WorkspaceNavigationTarget::DocumentForm {
            doctype: item.doctype.clone(),
            name: item.target.clone(),
        },
        AwesomebarResultKind::Page => WorkspaceNavigationTarget::Page {
            page_name: item.target.clone(),
        },
        AwesomebarResultKind::Action => WorkspaceNavigationTarget::Dashboard {
            dashboard_name: item.target.clone(),
        },
        AwesomebarResultKind::DocType => WorkspaceNavigationTarget::DocTypeList {
            doctype: if item.doctype.is_empty() {
                item.target.clone()
            } else {
                item.doctype.clone()
            },
            view: None,
        },
    }
}
