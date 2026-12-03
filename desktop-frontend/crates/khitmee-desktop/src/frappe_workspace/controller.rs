use crate::frappe_workspace::state::{
    default_config_path, load_remembered_server, save_remembered_server, AwesomebarState,
    LoginFormState, RememberedServerConfig, WorkspaceNavigationTarget, WorkspaceState,
};
use khitmee_erp::workspace::{
    normalize_awesomebar_query, AwesomebarCatalog, AwesomebarResult, SessionInfo,
    WorkspaceChart, WorkspaceNumberCard, WorkspacePage, WorkspaceShortcut, WorkspaceSidebarItem,
};
use khitmee_erp::views::retry_when_busy;
use khitmee_erp::ErpClient;
use std::path::PathBuf;

/// View-model structs aligned 1-to-1 with `ui/frappe_workspace.slint` structs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceSidebarViewModel {
    pub name: String,
    pub label: String,
    pub module: String,
    pub icon: String,
    pub active: bool,
    pub indent: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceShortcutViewModel {
    pub label: String,
    pub link_to: String,
    pub shortcut_type: String,
    pub count_text: String,
    pub badge_theme: String,
    pub doc_view: String,
    pub icon: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceNumberCardViewModel {
    pub name: String,
    pub label: String,
    pub value_text: String,
    pub full_value_text: String,
    pub subtitle: String,
    pub accent_theme: String,
    pub document_type: String,
    pub icon: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceLinkCardGroupViewModel {
    pub title: String,
    pub item_count: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceLinkEntryViewModel {
    pub report_filters: String,
    pub group_index: i32,
    pub row_index: i32,
    pub label: String,
    pub link_to: String,
    pub link_type: String,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorkspaceChartPointViewModel {
    pub label: String,
    pub value_text: String,
    pub ratio: f32,
    pub show_label: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorkspaceChartCardViewModel {
    pub chart_name: String,
    pub label: String,
    pub chart_type: String,
    pub summary_text: String,
    pub legend_text: String,
    pub max_text: String,
    pub mid_text: String,
    pub points: Vec<WorkspaceChartPointViewModel>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AwesomebarItemViewModel {
    pub title: String,
    pub subtitle: String,
    pub kind_label: String,
    pub route_type: String,
    pub doctype: String,
    pub target: String,
    pub selected: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorkspaceViewSnapshot {
    pub workspace_title: String,
    pub user_display: String,
    pub server_display: String,
    pub loading: bool,
    pub error_message: String,
    pub sidebar_items: Vec<WorkspaceSidebarViewModel>,
    pub shortcuts: Vec<WorkspaceShortcutViewModel>,
    pub number_cards: Vec<WorkspaceNumberCardViewModel>,
    pub link_groups: Vec<WorkspaceLinkCardGroupViewModel>,
    pub links: Vec<WorkspaceLinkEntryViewModel>,
    pub charts: Vec<WorkspaceChartCardViewModel>,
}

enum WorkspaceWidget {
    Card(usize, WorkspaceNumberCard),
    Chart(usize, WorkspaceChart),
    Shortcut(usize, WorkspaceShortcut),
}

impl WorkspaceWidget {
    fn load(mut self, client: &ErpClient, documents: &std::collections::HashMap<String, serde_json::Value>) -> Option<Self> {
        match &mut self {
            Self::Card(_, card) => {
                let individual;
                let doc = if let Some(doc) = documents.get(&card.name) {
                    doc
                } else {
                    individual = retry_when_busy(|| client.get_document("Number Card", &card.name)).ok()?;
                    &individual
                };
                for (field, target) in [
                    ("function", &mut card.function),
                    ("document_type", &mut card.document_type),
                    ("filters_json", &mut card.filters_json),
                    ("color", &mut card.color),
                ] {
                    if target.is_empty() {
                        *target = doc[field].as_str().unwrap_or_default().to_owned();
                    }
                }
                if matches!(card.value_text.as_str(), "" | "—" | "â€”") {
                    if let Ok(value) = retry_when_busy(|| client.workspace_number_card_value(
                        doc, Some(&card.document_type), Some(&card.filters_json),
                    )) {
                        card.value_text = value;
                    }
                }
            }
            Self::Chart(_, chart) => {
                let data = retry_when_busy(|| {
                    client.dashboard_chart_get(&chart.chart_name, &chart.chart_type, None, false)
                }).ok()?;
                let series = data.datasets.into_iter().next()?;
                chart.series_values = series.values;
                chart.series_labels = data.labels;
                chart.series_name = series.name;
                chart.chart_type = data.chart_type;
            }
            Self::Shortcut(_, shortcut) => {
                shortcut.count_text = retry_when_busy(|| {
                    client.workspace_shortcut_count(&shortcut.link_to, &shortcut.stats_filter)
                }).ok()?.to_string();
            }
        }
        Some(self)
    }

    fn apply(self, page: &mut WorkspacePage) -> &'static str {
        match self {
            Self::Card(index, card) => {
                page.number_cards[index] = card;
                "home_number_card"
            }
            Self::Chart(index, chart) => {
                page.charts[index] = chart;
                "home_chart"
            }
            Self::Shortcut(index, shortcut) => {
                page.shortcuts[index] = shortcut;
                "home_shortcut"
            }
        }
    }
}

pub struct WorkspaceController {
    pub login: LoginFormState,
    pub workspace: WorkspaceState,
    pub awesomebar: AwesomebarState,
    client: Option<ErpClient>,
    config_path: PathBuf,
    dark_mode: bool,
}

impl WorkspaceController {
    pub fn new(default_server_url: impl Into<String>) -> Self {
        Self::with_config_path(default_server_url, default_config_path())
    }

    pub fn with_config_path(default_server_url: impl Into<String>, config_path: PathBuf) -> Self {
        let mut login = LoginFormState::new(default_server_url);
        let saved = load_remembered_server(&config_path);
        let dark_mode = saved.as_ref().map(|config| config.dark_mode).unwrap_or(false);
        if let Some(saved) = saved {
            if saved.remember_server && !saved.server_url.trim().is_empty() {
                login.server_url = saved.server_url;
                login.username = saved.last_username;
                login.remember_server = true;
            }
        }
        Self {
            login,
            workspace: WorkspaceState::default(),
            awesomebar: AwesomebarState::default(),
            client: None,
            config_path,
            dark_mode,
        }
    }

    pub fn dark_mode(&self) -> bool {
        self.dark_mode
    }

    pub fn restore_dark_mode(&mut self, dark: bool) {
        self.dark_mode = dark;
    }

    pub fn toggle_dark_mode(&mut self) -> Result<bool, String> {
        let dark_mode = !self.dark_mode;
        let mut config = load_remembered_server(&self.config_path).unwrap_or(RememberedServerConfig {
            server_url: self.login.server_url.clone(),
            last_username: self.login.username.clone(),
            remember_server: self.login.remember_server,
            dark_mode: false,
        });
        config.dark_mode = dark_mode;
        save_remembered_server(&self.config_path, &config)?;
        self.dark_mode = dark_mode;
        Ok(dark_mode)
    }

    pub fn client(&self) -> Option<&ErpClient> {
        self.client.as_ref()
    }

    pub fn attach_authenticated_client(&mut self, client: ErpClient, session: SessionInfo) {
        self.awesomebar.clear_session();
        self.login.mark_authenticated(&session);
        crate::format::set_site_sysdefaults(client.cached_system_defaults().unwrap_or_default());
        self.client = Some(client);
    }

    /// Validates the form and marks it busy, returning the owned values needed by a worker.
    pub fn begin_login(&mut self) -> Result<(String, String, String), String> {
        let (server_url, username) = match self.login.validate() {
            Ok(valid) => valid,
            Err(err) => {
                self.login.error_message = err.clone();
                return Err(err);
            }
        };
        self.login.busy = true;
        self.login.error_message.clear();
        Ok((server_url, username, self.login.password.clone()))
    }

    /// Applies the outcome of a blocking login attempt on the UI thread.
    pub fn finish_login(
        &mut self,
        result: Result<(ErpClient, SessionInfo), String>,
        username: &str,
        remember_server: bool,
    ) -> Result<SessionInfo, String> {
        match result {
            Ok((client, session)) => {
                self.awesomebar.clear_session();
                self.login.mark_authenticated(&session);
                crate::format::set_site_sysdefaults(client.cached_system_defaults().unwrap_or_default());
                self.client = Some(client);
                if remember_server {
                    let _ = save_remembered_server(
                        &self.config_path,
                        &RememberedServerConfig {
                            server_url: session.base_url.clone(),
                            last_username: username.to_owned(),
                            remember_server: true,
                            dark_mode: self.dark_mode,
                        },
                    );
                }
                Ok(session)
            }
            Err(message) => {
                self.login.busy = false;
                self.login.error_message = message.clone();
                Err(message)
            }
        }
    }

    pub fn submit_login(&mut self) -> Result<SessionInfo, String> {
        let (server_url, username, password) = self.begin_login()?;
        let remember_server = self.login.remember_server;
        let result = ErpClient::login_with_session(&server_url, &username, &password)
            .inspect(|(client, _)| { client.system_defaults(); })
            .map_err(|err| err.to_string());
        self.finish_login(result, &username, remember_server)
    }

    pub fn check_session(&mut self) -> Result<String, String> {
        let Some(client) = self.client.as_ref() else {
            self.login.authenticated = false;
            return Err("Not signed in".to_owned());
        };
        match client.get_logged_user() {
            Ok(user) if !user.eq_ignore_ascii_case("Guest") => {
                self.login.logged_user = Some(user.clone());
                self.login.authenticated = true;
                Ok(user)
            }
            Ok(_) => {
                self.login.mark_logged_out();
                self.client = None;
                Err("Session expired (Guest)".to_owned())
            }
            Err(err) => {
                let msg = err.to_string();
                self.login.error_message = msg.clone();
                Err(msg)
            }
        }
    }

    pub fn logout(&mut self) -> Result<(), String> {
        let result = if let Some(client) = self.client.take() {
            client.logout().map_err(|err| err.to_string())
        } else {
            Ok(())
        };
        self.login.mark_logged_out();
        self.workspace = WorkspaceState::default();
        self.awesomebar.clear_session();
        result
    }

    pub fn expire_local_session(&mut self, message: &str) {
        self.client = None;
        self.login.mark_logged_out();
        self.login.error_message = message.to_owned();
        self.workspace = WorkspaceState::default();
        self.workspace.error_message = message.to_owned();
        self.awesomebar.clear_session();
    }

    pub fn begin_load_sidebar(&mut self) -> Result<ErpClient, String> {
        let Some(client) = self.client.as_ref() else {
            let message = "Cannot load workspaces before login".to_owned();
            self.workspace.error_message = message.clone();
            return Err(message);
        };
        self.workspace.loading = true;
        self.workspace.error_message.clear();
        Ok(client.clone())
    }

    pub fn finish_load_sidebar(
        &mut self,
        result: Result<Vec<WorkspaceSidebarItem>, String>,
    ) -> Result<(), String> {
        match result {
            Ok(items) => {
                self.workspace.set_sidebar_items(items);
                self.workspace.loading = false;
                self.awesomebar.rebuild_catalog_from_workspace(
                    &self.workspace.sidebar_items,
                    self.workspace.current_page.as_ref(),
                );
                Ok(())
            }
            Err(message) => {
                self.workspace.loading = false;
                self.workspace.error_message = message.clone();
                Err(message)
            }
        }
    }

    pub fn load_sidebar(&mut self) -> Result<(), String> {
        let client = self.begin_load_sidebar()?;
        let result = client
            .workspace_sidebar_items()
            .map_err(|err| err.to_string());
        self.finish_load_sidebar(result)
    }

    pub fn begin_select_workspace(&mut self) -> Result<ErpClient, String> {
        let Some(client) = self.client.as_ref() else {
            let message = "Cannot load workspace page before login".to_owned();
            self.workspace.error_message = message.clone();
            return Err(message);
        };
        self.workspace.loading = true;
        self.workspace.error_message.clear();
        Ok(client.clone())
    }

    pub fn hydrate_workspace_page(
        client: &ErpClient,
        page: &mut WorkspacePage,
        mut publish: impl FnMut(&WorkspacePage, &'static str),
    ) {
        let names = page.number_cards.iter().map(|card| card.name.as_str())
            .collect::<std::collections::BTreeSet<_>>().into_iter().collect::<Vec<_>>();
        let mut documents = std::collections::HashMap::new();
        if names.len() > 1 {
            for chunk in names.chunks(100) {
                if let Ok(batch) = retry_when_busy(|| client.workspace_number_card_documents(chunk)) {
                    for doc in batch {
                        if let Some(name) = doc["name"].as_str() {
                            documents.insert(name.to_owned(), doc);
                        }
                    }
                }
            }
            publish(page, "home_card_metadata");
        }

        let mut jobs = Vec::new();
        for (index, chart) in page.charts.iter().cloned().enumerate() {
            jobs.push((index, WorkspaceWidget::Chart(index, chart)));
        }
        for (index, card) in page.number_cards.iter().cloned().enumerate() {
            jobs.push((index, WorkspaceWidget::Card(index, card)));
        }
        // Interleave cards and charts so a slow request in one section does
        // not keep the other section blank.
        jobs.sort_by_key(|(index, _)| *index);
        for (index, shortcut) in page.shortcuts.iter().cloned().enumerate() {
            if shortcut.count_text.is_empty()
                && shortcut.shortcut_type.eq_ignore_ascii_case("DocType")
                && !shortcut.stats_filter.is_empty()
            {
                jobs.push((index, WorkspaceWidget::Shortcut(index, shortcut)));
            }
        }
        let jobs = std::sync::Mutex::new(jobs.into_iter().map(|(_, job)| job));
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            for _ in 0..2 {
                let jobs = &jobs;
                let documents = &documents;
                let send = send.clone();
                scope.spawn(move || loop {
                    let Some(job) = jobs.lock().expect("workspace widget queue").next() else { break };
                    if let Some(updated) = job.load(client, documents) {
                        if send.send(updated).is_err() {
                            break;
                        }
                    }
                });
            }
            drop(send);
            for widget in receive {
                let event = widget.apply(page);
                publish(page, event);
            }
        });
    }

    pub fn finish_select_workspace(&mut self, result: Result<WorkspacePage, String>) -> Result<(), String> {
        match result {
            Ok(page) => {
                self.workspace.set_current_page(page);
                self.workspace.loading = false;
                self.awesomebar.rebuild_catalog_from_workspace(
                    &self.workspace.sidebar_items,
                    self.workspace.current_page.as_ref(),
                );
                Ok(())
            }
            Err(message) => {
                self.workspace.loading = false;
                self.workspace.error_message = message.clone();
                Err(message)
            }
        }
    }

    pub fn select_workspace(&mut self, workspace_name: &str) -> Result<(), String> {
        let client = self.begin_select_workspace()?;
        let result = client
            .workspace_desktop_page(workspace_name)
            .map(|mut page| {
                Self::hydrate_workspace_page(&client, &mut page, |_, _| {});
                page
            })
            .map_err(|err| err.to_string());
        self.finish_select_workspace(result)
    }

    pub fn refresh_current_workspace(&mut self) -> Result<(), String> {
        let target = if self.workspace.active_workspace.is_empty() {
            self.workspace
                .sidebar_items
                .first()
                .map(|ws| ws.name.clone())
                .unwrap_or_else(|| "Home".to_owned())
        } else {
            self.workspace.active_workspace.clone()
        };
        self.select_workspace(&target)
    }

    pub fn open_awesomebar(&mut self) {
        self.awesomebar.rebuild_catalog_from_workspace(
            &self.workspace.sidebar_items,
            self.workspace.current_page.as_ref(),
        );
        self.awesomebar.open_palette();
    }

    pub fn close_awesomebar(&mut self) {
        self.awesomebar.close_palette();
    }

    pub fn query_awesomebar(&mut self, query: &str) -> Vec<AwesomebarResult> {
        self.awesomebar.set_query(query);
        self.awesomebar.visible_results.clone()
    }

    pub fn install_awesomebar_catalog(&mut self, catalog: AwesomebarCatalog) {
        self.awesomebar.catalog = Some(catalog);
        self.awesomebar.rebuild_catalog_from_workspace(
            &self.workspace.sidebar_items,
            self.workspace.current_page.as_ref(),
        );
    }

    pub fn record_awesomebar_recent_route(&mut self, route: &serde_json::Value) {
        if let Some(catalog) = &mut self.awesomebar.catalog {
            catalog.record_recent(route);
        }
    }

    /// Returns a hook job only on sites that advertise the optional search hook.
    /// Start this after the same short debounce as Desk.
    pub fn begin_awesomebar_hook(&mut self) -> Option<(ErpClient, u64, String)> {
        let search = &mut self.awesomebar;
        let query = normalize_awesomebar_query(&search.query);
        if !search.open
            || search.global_mode
            || query.chars().count() < 2
            || !search
                .catalog
                .as_ref()
                .is_some_and(|catalog| catalog.has_search_hook)
        {
            return None;
        }
        let client = self.client.clone()?;
        search.searching = true;
        Some((client, search.revision, query))
    }

    /// Enters the Global Search view. Typing alone only edits the field.
    pub fn begin_global_search(&mut self, query: &str) -> Option<(ErpClient, u64, String)> {
        let search = &mut self.awesomebar;
        search.open = true;
        search.global_mode = true;
        search.set_query(query);
        let query = normalize_awesomebar_query(query);
        if query.is_empty() {
            return None;
        }
        let client = self.client.clone()?;
        search.searching = true;
        Some((client, search.revision, query))
    }

    /// Applies hook or Global Search results only to the request that owns the view.
    pub fn finish_awesomebar_results(&mut self, revision: u64, results: Vec<AwesomebarResult>) {
        if self.is_current_awesomebar_request(revision) {
            self.awesomebar.set_remote_results(results);
        }
    }

    pub fn is_current_awesomebar_request(&self, revision: u64) -> bool {
        self.awesomebar.open && self.awesomebar.revision == revision
    }

    pub fn move_awesomebar_selection(&mut self, delta: i32) {
        self.awesomebar.move_selection(delta);
    }

    pub fn activate_awesomebar(&mut self, index: Option<usize>) -> Option<WorkspaceNavigationTarget> {
        match index {
            Some(idx) => self.awesomebar.activate_index(idx),
            None => self.awesomebar.activate_selected(),
        }
    }

    pub fn handle_shortcut_click(
        &self,
        shortcut_type: &str,
        link_to: &str,
        doc_view: &str,
    ) -> WorkspaceNavigationTarget {
        WorkspaceState::resolve_shortcut_target(shortcut_type, link_to, doc_view)
    }

    pub fn handle_link_click(&self, link_type: &str, link_to: &str) -> WorkspaceNavigationTarget {
        WorkspaceState::resolve_link_target(link_type, link_to)
    }

    pub fn handle_number_card_click(
        &self,
        card_name: &str,
        document_type: &str,
    ) -> WorkspaceNavigationTarget {
        if !document_type.trim().is_empty() {
            WorkspaceNavigationTarget::DocTypeList {
                doctype: document_type.trim().to_owned(),
                view: None,
            }
        } else {
            WorkspaceNavigationTarget::Dashboard {
                dashboard_name: card_name.trim().to_owned(),
            }
        }
    }

    pub fn handle_chart_click(&self, chart_name: &str) -> WorkspaceNavigationTarget {
        WorkspaceNavigationTarget::Dashboard {
            dashboard_name: chart_name.trim().to_owned(),
        }
    }

    pub fn awesomebar_view_models(&self) -> Vec<AwesomebarItemViewModel> {
        self.awesomebar
            .visible_results
            .iter()
            .enumerate()
            .map(|(idx, item)| AwesomebarItemViewModel {
                title: item.title.clone(),
                subtitle: item.subtitle.clone(),
                kind_label: item.kind.as_label().to_owned(),
                route_type: item.route_type.clone(),
                doctype: item.doctype.clone(),
                target: item.target.clone(),
                selected: idx == self.awesomebar.selected_index,
            })
            .collect()
    }

    pub fn snapshot(&self) -> WorkspaceViewSnapshot {
        let workspace_title = self
            .workspace
            .current_page
            .as_ref()
            .map(|p| p.title.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if self.workspace.active_workspace.is_empty() {
                    "Home".to_owned()
                } else {
                    self.workspace.active_workspace.clone()
                }
            });

        let sidebar_items = self
            .workspace
            .sidebar_items
            .iter()
            .map(|item| WorkspaceSidebarViewModel {
                name: item.name.clone(),
                label: item.label.clone(),
                module: item.module.clone(),
                icon: workspace_icon_key(&item.icon, &item.label, &item.module),
                active: item.name == self.workspace.active_workspace,
                indent: if item.parent_page.is_empty() { 0 } else { 1 },
            })
            .collect();

        let (shortcuts, number_cards, link_groups, links, charts) =
            if let Some(page) = self.workspace.current_page.as_ref() {
                let shortcuts = page
                    .shortcuts
                    .iter()
                    .map(|s| WorkspaceShortcutViewModel {
                        label: s.label.clone(),
                        link_to: s.link_to.clone(),
                        shortcut_type: s.shortcut_type.clone(),
                        count_text: s.count_text.clone(),
                        badge_theme: normalize_theme_color(&s.color),
                        doc_view: s.doc_view.clone(),
                        icon: shortcut_icon_key(&s.shortcut_type, &s.doc_view, &s.link_to, &s.label),
                    })
                    .collect();

                let defaults = crate::format::site_sysdefaults();
                let number_cards = page
                    .number_cards
                    .iter()
                    .map(|c| {
                        let display = format_number_card_value_display(
                            &c.value_text,
                            &c.function,
                            &defaults,
                        );
                        WorkspaceNumberCardViewModel {
                            name: c.name.clone(),
                            label: c.label.clone(),
                            value_text: display.compact,
                            full_value_text: display.full,
                            subtitle: if c.document_type.is_empty() {
                                c.function.clone()
                            } else {
                                c.document_type.clone()
                            },
                            accent_theme: normalize_theme_color(&c.color),
                            document_type: c.document_type.clone(),
                            icon: display.icon,
                        }
                    })
                    .collect();

            let mut link_groups = Vec::with_capacity(page.link_cards.len());
            let mut links = Vec::new();
            for (group_idx, card) in page.link_cards.iter().enumerate() {
                link_groups.push(WorkspaceLinkCardGroupViewModel {
                    title: card.label.clone(),
                    item_count: card.links.len() as i32,
                });
                for (row_idx, link) in card.links.iter().enumerate() {
                    links.push(WorkspaceLinkEntryViewModel {
                        report_filters: link.report_filters.clone(),
                        group_index: group_idx as i32,
                        row_index: row_idx as i32,
                        label: link.label.clone(),
                        link_to: link.link_to.clone(),
                        link_type: link.link_type.clone(),
                        description: link.description.clone(),
                    });
                }
            }

                let charts = page
                    .charts
                    .iter()
                    .map(|c| WorkspaceChartCardViewModel {
                        chart_name: c.chart_name.clone(),
                        label: c.label.clone(),
                        chart_type: c.chart_type.clone(),
                        summary_text: chart_summary_text(c),
                        legend_text: if c.series_name.is_empty() { c.label.clone() } else { c.series_name.clone() },
                        max_text: chart_axis_texts(&c.series_values).0,
                        mid_text: chart_axis_texts(&c.series_values).1,
                        points: build_chart_points(&c.series_values, &c.series_labels),
                    })
                    .collect();

                (shortcuts, number_cards, link_groups, links, charts)
            } else {
                (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new())
            };

        WorkspaceViewSnapshot {
            workspace_title,
            user_display: self.login.user_display_name(),
            server_display: self.login.server_url.clone(),
            loading: self.workspace.loading,
            error_message: self.workspace.error_message.clone(),
            sidebar_items,
            shortcuts,
            number_cards,
            link_groups,
            links,
            charts,
        }
    }
}



pub fn workspace_icon_key(icon: &str, label: &str, module: &str) -> String {
    let haystack = format!("{} {} {}", icon, label, module).to_ascii_lowercase();
    let normalized = haystack.replace('_', "-");
    let has = |needle: &str| normalized.contains(needle);
    if has("home") || has("dashboard") {
        "home"
    } else if has("account") || has("finance") || has("ledger") {
        "chart-column"
    } else if has("selling") || has("sales") || has("crm") || has("pos") {
        "shopping-cart"
    } else if has("buying") || has("purchase") || has("invoice") || has("billing") {
        "receipt"
    } else if has("warehouse") {
        "warehouse"
    } else if has("stock") || has("inventory") {
        "boxes"
    } else if has("item") || has("product") {
        "package"
    } else if has("project") || has("task") {
        "clipboard-list"
    } else if has("hr") || has("human-resource") || has("payroll") || has("employee") || has("user") {
        "users"
    } else if has("quality") || has("check") {
        "check"
    } else if has("calendar") {
        "calendar"
    } else if has("setup") || has("setting") || has("tool") || has("customize") {
        "settings"
    } else if has("support") || has("help") || has("issue") {
        "info"
    } else if has("report") || has("analytics") {
        "bar-chart"
    } else if has("manufacturing") || has("production") || has("asset") {
        "boxes"
    } else {
        "file-text"
    }
    .to_owned()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NumberCardValueDisplay {
    pub compact: String,
    pub full: String,
    pub icon: String,
}

pub fn format_number_card_value_display(
    raw: &str,
    function: &str,
    defaults: &khitmee_erp::sysdefaults::SysDefaults,
) -> NumberCardValueDisplay {
    let trimmed = raw.trim();
    let Some(value) = parse_number_card_numeric(trimmed) else {
        let fallback = if trimmed.is_empty() { "—" } else { trimmed };
        return NumberCardValueDisplay {
            compact: fallback.to_owned(),
            full: fallback.to_owned(),
            icon: "chart-column".to_owned(),
        };
    };

    let function_key = function.trim().to_ascii_lowercase();
    let is_count = function_key.is_empty() || function_key.contains("count");
    let is_currency_like = !is_count
        && matches!(function_key.as_str(), "sum" | "average" | "avg" | "min" | "max");
    let precision = if (value.fract()).abs() < f64::EPSILON {
        0
    } else if is_currency_like {
        defaults.currency_precision
    } else {
        defaults.float_precision
    };
    let full = if is_currency_like {
        crate::format::format_currency(value, None, defaults)
    } else {
        crate::format::format_number(value, precision, defaults)
    };
    let compact = if is_currency_like {
        if value.abs() >= 1_000.0 {
            format!(
                "{} {}",
                crate::format::format_compact(value),
                defaults.default_currency
            )
        } else {
            full.clone()
        }
    } else if value.abs() >= 1_000.0 {
        crate::format::format_compact(value)
    } else {
        full.clone()
    };
    NumberCardValueDisplay {
        compact,
        full,
        icon: if is_count {
            "clipboard-list".to_owned()
        } else {
            "chart-column".to_owned()
        },
    }
}

fn parse_number_card_numeric(raw: &str) -> Option<f64> {
    if raw.is_empty() || raw == "—" || raw == "â€”" {
        return None;
    }
    let mut cleaned = String::with_capacity(raw.len());
    let mut seen_digit = false;
    for ch in raw.chars() {
        match ch {
            '0'..='9' => {
                seen_digit = true;
                cleaned.push(ch);
            }
            '.' | '-' | '+' => cleaned.push(ch),
            ',' | ' ' | '\u{00a0}' => {}
            _ => {}
        }
    }
    if !seen_digit {
        return None;
    }
    cleaned.parse::<f64>().ok().filter(|value| value.is_finite())
}

fn normalize_theme_color(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "green" | "emerald" | "teal" => "green".to_owned(),
        "red" | "rose" | "pink" => "red".to_owned(),
        "orange" | "yellow" | "amber" => "amber".to_owned(),
        "blue" | "cyan" | "indigo" => "blue".to_owned(),
        _ => "blue".to_owned(),
    }
}

fn shortcut_icon_key(shortcut_type: &str, doc_view: &str, link_to: &str, label: &str) -> String {
    let kind = shortcut_type.trim().to_ascii_lowercase();
    if kind == "report" {
        "bar-chart".to_owned()
    } else if kind == "page" {
        "file-text".to_owned()
    } else if doc_view.trim().eq_ignore_ascii_case("tree") {
        "boxes".to_owned()
    } else {
        workspace_icon_key("", label, link_to)
    }
}

fn build_chart_points(values: &[f64], labels: &[String]) -> Vec<WorkspaceChartPointViewModel> {
    let count = values.len().min(10);
    if count == 0 {
        return Vec::new();
    }
    let start = values.len() - count;
    let max_value = values[start..]
        .iter()
        .copied()
        .map(f64::abs)
        .fold(0.0_f64, f64::max);
    let mid_index = count / 2;
    (0..count)
        .map(|index| {
            let value = values[start + index];
            WorkspaceChartPointViewModel {
                label: labels
                    .get(start + index)
                    .cloned()
                    .filter(|label| !label.trim().is_empty())
                    .unwrap_or_else(|| format!("#{}", index + 1)),
                value_text: crate::format::format_compact(value),
                ratio: if max_value > 0.0 {
                    (value.abs() / max_value) as f32
                } else {
                    0.0
                },
                show_label: index == 0 || index == mid_index || index + 1 == count,
            }
        })
        .collect()
}

fn chart_axis_texts(values: &[f64]) -> (String, String) {
    let max_value = values
        .iter()
        .copied()
        .map(f64::abs)
        .fold(0.0_f64, f64::max);
    (
        crate::format::format_compact(max_value),
        crate::format::format_compact(max_value / 2.0),
    )
}

fn chart_summary_text(chart: &khitmee_erp::workspace::WorkspaceChart) -> String {
    if chart.series_values.is_empty() {
        return "No chart data".to_owned();
    }
    let total: f64 = chart.series_values.iter().sum();
    format!(
        "Total {} across {} points",
        crate::format::format_compact(total),
        chart.series_values.len()
    )
}
