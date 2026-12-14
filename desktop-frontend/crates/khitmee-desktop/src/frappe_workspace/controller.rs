use super::chart_filters::{apply_chart_data, chart_settings, fetch_filtered_chart};
use crate::frappe_core::boot::{frappe_extract_boot, frappe_html_description_text};
use crate::frappe_views::dashboard::{is_currency_field, merged_filters, DynamicContext};
use khitmee_erp::sysdefaults::SysDefaults;
use serde_json::{json, Value};
use crate::frappe_workspace::state::{
    default_config_path, load_remembered_server, save_remembered_server, AwesomebarState,
    LoginFormState, RememberedServerConfig, WorkspaceNavigationTarget, WorkspaceState,
};
use khitmee_erp::workspace::{
    normalize_awesomebar_query, AwesomebarCatalog, AwesomebarResult, SessionInfo, WorkspaceNumberCard, WorkspacePage,
    WorkspaceChart, WorkspaceSidebarItem,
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
    pub links: Vec<WorkspaceLinkEntryViewModel>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceLinkEntryViewModel {
    pub report_filters: String,
    pub label: String,
    pub link_to: String,
    pub link_type: String,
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
    pub source_label: String,
    pub chart_type: String,
    pub has_filter_dialog: bool,
    pub summary_text: String,
    pub legend_text: String,
    pub ticks: Vec<String>,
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
    pub charts: Vec<WorkspaceChartCardViewModel>,
    pub rows: Vec<Vec<crate::WorkspaceBlock>>,
}

pub(crate) enum WorkspaceWidget {
    NumberCard(usize, WorkspaceNumberCard),
    ShortcutCount(usize, String),
    Chart(usize, WorkspaceChart),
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
        crate::format::set_site_sysdefaults(client.system_defaults());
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
                crate::format::set_site_sysdefaults(client.system_defaults());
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

    pub(crate) fn hydrate_workspace_page(
        client: &ErpClient,
        user: &str,
        page: &mut WorkspacePage,
        publish: Option<&(dyn Fn(WorkspaceWidget) + Sync)>,
    ) {
        let (boot, settings, system_defaults) = std::thread::scope(|scope| {
            let system_defaults = scope.spawn(|| client.system_defaults());
            let settings = (!page.charts.is_empty()).then(|| scope.spawn(|| chart_settings(client, user).ok().flatten().unwrap_or_default()));
            let boot = retry_when_busy(|| client.app_html()).ok()
                .and_then(|html| frappe_extract_boot(&html)).unwrap_or(Value::Null);
            (boot, settings.map(|handle| handle.join().expect("Dashboard Settings request")).unwrap_or(Value::Null),
                system_defaults.join().expect("System Settings request"))
        });
        let today = boot["server_date"].as_str().map(str::to_owned).unwrap_or_else(|| {
            chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now()).date_naive().to_string()
        });
        let context = DynamicContext::from_boot(&boot, today);
        let defaults = workspace_currency(client, system_defaults, &boot, &context.default_company);
        let context = &context;
        let defaults = &defaults;
        let boot = &boot;
        let settings = &settings;
        let metadata = CardMetadata::default();
        let metadata = &metadata;

        let jobs = page.number_cards.iter_mut().enumerate().map(|(index, card)| HydrationJob::Card(index, card))
            .chain(page.shortcuts.iter_mut().enumerate().map(|(index, shortcut)| HydrationJob::Shortcut(index, shortcut)))
            .chain(page.charts.iter_mut().enumerate().map(|(index, chart)| HydrationJob::Chart(index, chart)))
            .collect::<std::collections::VecDeque<_>>();
        let workers = jobs.len().min(WORKSPACE_HYDRATION_CONCURRENCY);
        let jobs = std::sync::Mutex::new(jobs);
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| loop {
                    let Some(job) = jobs.lock().expect("workspace hydration queue").pop_front() else { break };
                    match job {
                        HydrationJob::Card(index, card) => Self::hydrate_number_card(client, card, context, defaults, metadata, index, publish),
                        HydrationJob::Shortcut(index, shortcut) => Self::hydrate_shortcut(client, shortcut, index, publish),
                        HydrationJob::Chart(index, chart) => Self::hydrate_chart(client, chart, boot, context, settings, index, publish),
                    }
                });
            }
        });
    }

    fn hydrate_shortcut(
        client: &ErpClient,
        shortcut: &mut khitmee_erp::workspace::WorkspaceShortcut,
        index: usize,
        publish: Option<&(dyn Fn(WorkspaceWidget) + Sync)>,
    ) {
        if shortcut.count_text.is_empty()
            && shortcut.shortcut_type.eq_ignore_ascii_case("DocType")
            && !shortcut.stats_filter.is_empty()
        {
            if let Ok(count) = retry_when_busy(|| {
                client.workspace_shortcut_count(&shortcut.link_to, &shortcut.stats_filter)
            }) {
                shortcut.count_text = count.to_string();
                if let Some(publish) = publish {
                    publish(WorkspaceWidget::ShortcutCount(index, shortcut.count_text.clone()));
                }
            }
        }
    }

    fn hydrate_chart(
        client: &ErpClient,
        chart: &mut khitmee_erp::workspace::WorkspaceChart,
        boot: &Value,
        context: &DynamicContext,
        settings: &Value,
        index: usize,
        publish: Option<&(dyn Fn(WorkspaceWidget) + Sync)>,
    ) {
        let previous = publish.map(|_| chart.clone());
        let Ok(bundle) = retry_when_busy(|| client.load_doc_with_info("Dashboard Chart", &chart.chart_name)) else { return };
        let doc = &bundle.doc;
        if let Some(chart_type) = doc["type"].as_str() {
            chart.chart_type = chart_type.to_owned();
        }
        if let Some(text) = doc["empty_state_message"].as_str().filter(|text| !text.is_empty()) {
            chart.summary_text = text.to_owned();
        }
        let parse = |key: &str| -> serde_json::Map<String, Value> {
            doc[key].as_str().and_then(|raw| serde_json::from_str(raw).ok()).unwrap_or_default()
        };
        let mut filters = parse("filters_json");
        for (key, expression) in parse("dynamic_filters_json") {
            let Some(expression) = expression.as_str() else { continue };
            let value = if expression == "erpnext.utils.get_fiscal_year()" {
                boot.pointer("/current_fiscal_year/0").cloned()
            } else {
                context.evaluate(expression)
            };
            if let Some(value) = value { filters.insert(key, value); }
        }
        let config = &settings[&chart.chart_name];
        let override_filters = config.get("filters");
        let filters = override_filters.cloned().unwrap_or_else(|| Value::Object(filters));
        chart.source = khitmee_erp::workspace::WorkspaceChartSource::from_doc(doc, &filters);
        chart.effective_filters = filters.clone();
        chart.has_filter_dialog = matches!(doc["chart_type"].as_str(), Some("Report" | "Custom"));
        let data = if override_filters.is_some() {
            fetch_filtered_chart(client, doc, config, &filters, false).ok()
        } else {
            match doc["chart_type"].as_str() {
                Some("Custom") => {
                    doc["source"].as_str().and_then(|source| workspace_chart_source(client, source)).and_then(|method| {
                        retry_when_busy(|| client.post_method(&method, &json!({
                            "chart_name": chart.chart_name,
                            "filters": filters.to_string(),
                            "refresh": 1,
                        }))).ok()
                    })
                }
                Some("Report") if filters["company"].as_str() == Some("") => None,
                _ => retry_when_busy(|| {
                    client.dashboard_chart_get_raw(&chart.chart_name, Some(&filters), false, None, None, None, None)
                }).ok(),
            }
        };
        if let Some(payload) = data {
            apply_chart_data(chart, &payload);
        }
        if let Some(publish) = publish.filter(|_| previous.as_ref() != Some(&*chart)) {
            publish(WorkspaceWidget::Chart(index, chart.clone()));
        }
    }

    fn hydrate_number_card(
        client: &ErpClient,
        card: &mut WorkspaceNumberCard,
        context: &DynamicContext,
        defaults: &SysDefaults,
        metadata: &CardMetadata,
        index: usize,
        publish: Option<&(dyn Fn(WorkspaceWidget) + Sync)>,
    ) {
        {
            let document = retry_when_busy(|| client.load_doc_with_info("Number Card", &card.name))
                .map(|bundle| bundle.doc)
                .or_else(|_| retry_when_busy(|| client.get_document("Number Card", &card.name)));
            let Ok(doc) = document else { return };
            card.function = doc["function"].as_str().unwrap_or(&card.function).to_owned();
            card.document_type = doc["document_type"].as_str().unwrap_or(&card.document_type).to_owned();
            card.color = doc["color"].as_str().unwrap_or(&card.color).to_owned();
            let filters = merged_filters(&doc, context);
            card.filters_json = filters.to_string();
            let result = retry_when_busy(|| client.number_card_get_result(&doc, Some(&filters)));
            let Ok(result) = result else {
                if let Some(publish) = publish {
                    publish(WorkspaceWidget::NumberCard(index, card.clone()));
                }
                return;
            };
            let raw = result.value;
            card.value_text = raw.to_string();
            let is_count = card.function.eq_ignore_ascii_case("Count");
            let field = doc["aggregate_function_based_on"].as_str().unwrap_or("");
            let is_currency = !field.is_empty() && is_currency_field(
                metadata.get(client, &card.document_type).get().unwrap_or(&Value::Null),
                &card.document_type,
                field,
            );
            let full = doc["show_full_number"].as_i64() == Some(1);
            let (value, suffix) = if full || is_count { (raw, "") } else { workspace_short_number(raw) };
            let format = |value: f64| {
                if is_count { format!("{value:.0}") }
                else if is_currency { crate::format::format_currency(value, None, defaults) }
                else { crate::format::format_number(value, defaults.float_precision, defaults) }
            };
            card.display_value = if suffix.is_empty() { format(value) } else { format!("{} {suffix}", format(value)) };
            card.display_tooltip = format(raw);
            if doc["show_percentage_stats"].as_i64() == Some(1) {
                let change = retry_when_busy(|| client.number_card_percentage_difference(&doc, &filters, raw)).ok().flatten();
                if let Some(change) = change {
                    let period = match doc["stats_time_interval"].as_str() {
                        Some("Daily") => "since yesterday",
                        Some("Weekly") => "since last week",
                        Some("Monthly") => "since last month",
                        Some("Yearly") => "since last year",
                        _ => "",
                    };
                    card.comparison = format!("{change:.0}% {period}").trim_end().to_owned();
                }
            }
            if let Some(publish) = publish {
                publish(WorkspaceWidget::NumberCard(index, card.clone()));
            }
        }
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
                Self::hydrate_workspace_page(&client, self.login.logged_user.as_deref().unwrap_or(client.username()), &mut page, None);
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

    pub fn chart_source(&self, chart_name: &str) -> Option<khitmee_erp::workspace::WorkspaceChartSource> {
        self.workspace.current_page.as_ref()?.charts.iter()
            .find(|chart| chart.chart_name == chart_name)?.source.clone()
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

        let (shortcuts, number_cards, link_groups, charts) =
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
                            value_text: if c.display_value.is_empty() { display.compact } else { c.display_value.clone() },
                            full_value_text: if c.display_tooltip.is_empty() { display.full } else { c.display_tooltip.clone() },
                            subtitle: c.comparison.clone(),
                            accent_theme: normalize_theme_color(&c.color),
                            document_type: c.document_type.clone(),
                            icon: display.icon,
                        }
                    })
                    .collect();

                let link_groups = page.link_cards.iter().map(|card| WorkspaceLinkCardGroupViewModel {
                    title: card.label.clone(),
                    links: card.links.iter().map(|link| WorkspaceLinkEntryViewModel {
                        report_filters: link.report_filters.clone(),
                        label: link.label.clone(),
                        link_to: link.link_to.clone(),
                        link_type: link.link_type.clone(),
                    }).collect(),
                }).collect();

                let charts = page
                    .charts
                    .iter()
                    .map(|c| WorkspaceChartCardViewModel {
                        chart_name: c.chart_name.clone(),
                        label: c.label.clone(),
                        source_label: c.source.as_ref().map_or_else(String::new, |source| source.label()),
                        chart_type: c.chart_type.clone(),
                        has_filter_dialog: c.has_filter_dialog,
                        summary_text: c.summary_text.clone(),
                        legend_text: if c.series_name.is_empty() { c.label.clone() } else { c.series_name.clone() },
                        ticks: chart_axis_ticks(&c.series_values),
                        points: build_chart_points(&c.series_values, &c.series_labels),
                    })
                    .collect();

                (shortcuts, number_cards, link_groups, charts)
            } else {
                (Vec::new(), Vec::new(), Vec::new(), Vec::new())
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
            charts,
            rows: self.workspace.current_page.as_ref().map(workspace_rows).unwrap_or_default(),
        }
    }
}



fn workspace_rows(page: &WorkspacePage) -> Vec<Vec<crate::WorkspaceBlock>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut column = 0;
    let mut push = |kind: &str, index: usize, span: i32, height: f32, text: &str| {
        if column + span > 12 {
            rows.push(std::mem::take(&mut row));
            column = 0;
        }
        row.push(crate::WorkspaceBlock {
            kind: kind.into(),
            index: index as i32,
            span,
            height,
            text: text.into(),
        });
        column += span;
    };
    let chart_height = |chart: &khitmee_erp::workspace::WorkspaceChart| {
        if chart.series_values.is_empty() { 299.0 } else { 312.0 }
    };
    let number_height = if page.number_cards.iter().any(|card| !card.comparison.is_empty()) { 105.0 } else { 82.0 };
    for block in &page.content {
        let span = block.data["col"].as_i64().unwrap_or(12).clamp(1, 12) as i32;
        let name = |key: &str| block.data[key].as_str().unwrap_or_default();
        match block.kind.as_str() {
            "shortcut" => {
                if let Some(index) = page.shortcuts.iter().position(|item| item.label == name("shortcut_name")) {
                    push("shortcut", index, span, 32.0, "");
                }
            }
            "chart" => {
                if let Some(index) = page.charts.iter().position(|item| item.chart_name == name("chart_name") || item.label == name("chart_name")) {
                    push("chart", index, span, chart_height(&page.charts[index]), "");
                }
            }
            "number_card" => {
                if let Some(index) = page.number_cards.iter().position(|item| item.name == name("number_card_name") || item.label == name("number_card_name")) {
                    push("number_card", index, span, number_height, "");
                }
            }
            "card" => {
                if let Some(index) = page.link_cards.iter().position(|item| item.label == name("card_name")) {
                    push("card", index, span, 0.0, "");
                }
            }
            "header" | "paragraph" => {
                let text = frappe_html_description_text(name("text"));
                if !text.trim().is_empty() {
                    push(&block.kind, 0, span, 26.0, &text);
                }
            }
            "spacer" => push("spacer", 0, span, 0.0, ""),
            _ => {}
        }
    }
    if page.content.is_empty() {
        for (index, _) in page.shortcuts.iter().enumerate() { push("shortcut", index, 4, 32.0, ""); }
        for (index, chart) in page.charts.iter().enumerate() { push("chart", index, 12, chart_height(chart), ""); }
        for (index, _) in page.number_cards.iter().enumerate() { push("number_card", index, 4, number_height, ""); }
        for (index, _) in page.link_cards.iter().enumerate() { push("card", index, 4, 0.0, ""); }
    }
    if !row.is_empty() {
        rows.push(row);
    }
    rows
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
    let max_value = 5.0 * chart_axis_step(values);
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
                show_label: true,
            }
        })
        .collect()
}

fn chart_axis_step(values: &[f64]) -> f64 {
    let raw = values.iter().copied().map(f64::abs).fold(0.0_f64, f64::max) / 5.0;
    if raw <= 0.0 || !raw.is_finite() {
        return 1.0;
    }
    let magnitude = 10.0_f64.powf(raw.log10().floor());
    (raw / magnitude).ceil() * magnitude
}

fn chart_axis_ticks(values: &[f64]) -> Vec<String> {
    let step = chart_axis_step(values);
    (0..=5).rev().map(|index| {
        let (value, suffix) = workspace_short_number(f64::from(index) * step);
        format!("{value} {suffix}").trim_end().to_owned()
    }).collect()
}

fn workspace_chart_source(client: &ErpClient, source: &str) -> Option<String> {
    let config = retry_when_busy(|| client.post_method(
        "frappe.desk.doctype.dashboard_chart_source.dashboard_chart_source.get_config",
        &json!({"name": source}),
    )).ok()?;
    let method = regex::Regex::new(r#"\bmethod\s*:\s*["']([a-zA-Z_][a-zA-Z0-9_.]+)["']"#).ok()?;
    method.captures(config.as_str()?).and_then(|parts| parts.get(1)).map(|value| value.as_str().to_owned())
}

fn workspace_currency(client: &ErpClient, mut defaults: SysDefaults, boot: &Value, company: &str) -> SysDefaults {
    let mut currency = boot["sysdefaults"]["currency"].as_str().unwrap_or("").to_owned();
    if !company.is_empty() {
        if let Ok(doc) = retry_when_busy(|| client.get_document("Company", company)) {
            if let Some(code) = doc["default_currency"].as_str() {
                currency = code.to_owned();
            }
        }
    }
    if !currency.is_empty() && currency != defaults.default_currency {
        defaults.currency_symbol = currency.clone();
        defaults.default_currency = currency.clone();
        defaults.currency_number_format = defaults.number_format.clone();
        defaults.currency_symbol_on_right = false;
        if let Ok(doc) = retry_when_busy(|| client.get_document("Currency", &currency)) {
            if let Some(symbol) = doc["symbol"].as_str().filter(|symbol| !symbol.is_empty()) {
                defaults.currency_symbol = symbol.to_owned();
            }
            if let Some(format) = doc["number_format"].as_str().filter(|format| !format.is_empty()) {
                defaults.currency_number_format = format.to_owned();
            }
            defaults.currency_symbol_on_right = doc["symbol_on_right"].as_i64() == Some(1);
        }
    }
    defaults
}

fn workspace_short_number(value: f64) -> (f64, &'static str) {
    let abs = value.abs();
    let (divisor, suffix) = if abs >= 1e12 { (1e12, "T") }
        else if abs >= 1e9 { (1e9, "B") }
        else if abs >= 1e6 { (1e6, "M") }
        else if abs >= 1e4 { (1e3, "K") }
        else { (1.0, "") };
    // Desk rounds the shortened mantissa before applying the field's precision.
    if suffix.is_empty() { (value, suffix) } else { ((value / divisor * 100.0).round() / 100.0, suffix) }
}

const WORKSPACE_HYDRATION_CONCURRENCY: usize = 6;

enum HydrationJob<'a> {
    Card(usize, &'a mut WorkspaceNumberCard),
    Shortcut(usize, &'a mut khitmee_erp::workspace::WorkspaceShortcut),
    Chart(usize, &'a mut khitmee_erp::workspace::WorkspaceChart),
}

#[derive(Default)]
struct CardMetadata(std::sync::Mutex<std::collections::HashMap<String, std::sync::Arc<std::sync::OnceLock<Value>>>>);

impl CardMetadata {
    fn get(&self, client: &ErpClient, doctype: &str) -> std::sync::Arc<std::sync::OnceLock<Value>> {
        let slot = self.0.lock().expect("number card metadata").entry(doctype.to_owned()).or_default().clone();
        slot.get_or_init(|| retry_when_busy(|| client.doctype_metadata(doctype)).unwrap_or_default());
        slot
    }
}
