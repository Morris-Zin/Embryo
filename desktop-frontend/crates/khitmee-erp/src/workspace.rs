use crate::{compact_error, ErpClient, ErpError, ErpResult};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::{Arc, RwLock};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub user: String,
    pub full_name: Option<String>,
    pub base_url: String,
    pub authenticated: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceSidebarItem {
    pub name: String,
    pub title: String,
    pub label: String,
    pub icon: String,
    pub module: String,
    pub parent_page: String,
    pub public: bool,
    pub is_hidden: bool,
    pub sequence_id: f64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceShortcut {
    pub label: String,
    pub link_to: String,
    pub shortcut_type: String,
    pub color: String,
    pub stats_filter: String,
    pub format: String,
    pub count_text: String,
    pub doc_view: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceNumberCard {
    pub name: String,
    pub label: String,
    pub document_type: String,
    pub function: String,
    pub value_text: String,
    pub color: String,
    pub filters_json: String,
    #[serde(default)]
    pub display_value: String,
    #[serde(default)]
    pub display_tooltip: String,
    #[serde(default)]
    pub comparison: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceLink {
    pub label: String,
    pub link_to: String,
    pub link_type: String,
    pub description: String,
    pub onboard: bool,
    pub is_query_report: bool,
    #[serde(default)]
    pub report_filters: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceLinkCard {
    pub label: String,
    pub icon: String,
    pub links: Vec<WorkspaceLink>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceChart {
    pub chart_name: String,
    pub label: String,
    pub chart_type: String,
    pub summary_text: String,
    pub series_values: Vec<f64>,
    pub series_labels: Vec<String>,
    pub series_name: String,
    #[serde(default)]
    pub source: Option<WorkspaceChartSource>,
    #[serde(default)]
    pub effective_filters: Value,
    #[serde(default)]
    pub has_filter_dialog: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum WorkspaceChartSource {
    List { doctype: String },
    Report { name: String, filters: serde_json::Map<String, Value> },
}

impl WorkspaceChartSource {
    pub fn from_doc(doc: &Value, filters: &Value) -> Option<Self> {
        if let Some(doctype) = doc["document_type"].as_str().filter(|doctype| !doctype.is_empty()) {
            return Some(Self::List { doctype: doctype.into() });
        }
        if doc["chart_type"] == "Report" {
            let name = doc["report_name"].as_str().filter(|name| !name.is_empty())?;
            return Some(Self::Report {
                name: name.into(),
                filters: filters.as_object().cloned().unwrap_or_default(),
            });
        }
        None
    }

    pub fn label(&self) -> String {
        match self {
            Self::List { doctype } => format!("{doctype} List"),
            Self::Report { name, .. } => format!("{name} Report"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkspacePage {
    pub name: String,
    pub title: String,
    pub shortcuts: Vec<WorkspaceShortcut>,
    pub number_cards: Vec<WorkspaceNumberCard>,
    pub link_cards: Vec<WorkspaceLinkCard>,
    pub charts: Vec<WorkspaceChart>,
    #[serde(default)]
    pub content: Vec<WorkspaceContentBlock>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceContentBlock {
    #[serde(rename = "type")]
    pub kind: String,
    pub data: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AwesomebarResultKind {
    DocType,
    Document,
    Report,
    Workspace,
    Page,
    Action,
}

impl AwesomebarResultKind {
    pub fn as_label(self) -> &'static str {
        match self {
            Self::DocType => "DocType",
            Self::Document => "Form",
            Self::Report => "Report",
            Self::Workspace => "Workspace",
            Self::Page => "Page",
            Self::Action => "Action",
        }
    }

    pub fn as_route_type(self) -> &'static str {
        match self {
            Self::DocType => "List",
            Self::Document => "Form",
            Self::Report => "Report",
            Self::Workspace => "Workspace",
            Self::Page => "Page",
            Self::Action => "Action",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AwesomebarResult {
    pub title: String,
    pub subtitle: String,
    pub kind: AwesomebarResultKind,
    pub route_type: String,
    pub doctype: String,
    pub target: String,
    pub score: i32,
}

/// The permission-aware search catalog embedded in the authenticated Desk page.
#[derive(Clone, Debug, Default)]
pub struct AwesomebarCatalog {
    entries: Vec<(String, AwesomebarResult)>,
    recent: Vec<(String, AwesomebarResult)>,
    frequent: Vec<AwesomebarResult>,
    pub has_search_hook: bool,
}

impl AwesomebarCatalog {
    pub fn from_boot(boot: &Value) -> Self {
        let mut catalog = Self {
            has_search_hook: boot["has_awesomebar_search"].as_bool().unwrap_or(false),
            ..Self::default()
        };
        let user = &boot["user"];
        let can_search = string_set(&user["can_search"]);
        let can_report = string_set(&user["can_get_report"]);
        let can_create = string_set(&user["can_create"]);
        let singles = string_set(&boot["single_types"]);
        let trees = string_set(&boot["tree_view_doctypes"]);
        for name in strings(&user["can_read"]) {
            if singles.contains(name) {
                catalog.add(
                    name,
                    route_result(name, AwesomebarResultKind::Document, "Form", name, name, 5),
                );
                continue;
            }
            if !can_search.contains(name) {
                continue;
            }
            if can_create.contains(name) {
                catalog.add(
                    name,
                    route_result(
                        format!("New {name}"),
                        AwesomebarResultKind::DocType,
                        "New",
                        name,
                        name,
                        2,
                    ),
                );
            }
            let view = if trees.contains(name) { "Tree" } else { "List" };
            let title = if view == "List" && name.ends_with("List") {
                name.to_owned()
            } else {
                format!("{name} {view}")
            };
            catalog.add(
                name,
                route_result(title, AwesomebarResultKind::DocType, view, name, name, 5),
            );
            if can_report.contains(name) {
                catalog.add(
                    name,
                    route_result(
                        format!("{name} Report"),
                        AwesomebarResultKind::DocType,
                        "Report Builder",
                        name,
                        name,
                        4,
                    ),
                );
            }
        }
        if let Some(reports) = boot["allowed_reports"].as_object() {
            for (name, report) in reports {
                let doctype = report["ref_doctype"].as_str().unwrap_or_default();
                let (kind, route) = if report["report_type"] == "Report Builder" {
                    (AwesomebarResultKind::DocType, "Report Builder")
                } else {
                    (AwesomebarResultKind::Report, "Report")
                };
                catalog.add(
                    name,
                    route_result(format!("Report {name}"), kind, route, doctype, name, 0),
                );
            }
        }
        if let Some(pages) = boot["page_info"].as_object() {
            for (name, page) in pages {
                if page["system_page"] == true || page["system_page"] == 1 {
                    continue;
                }
                let title = page["title"].as_str().unwrap_or(name);
                let route = page["route"]
                    .as_str()
                    .filter(|r| !r.is_empty())
                    .unwrap_or(name);
                catalog.add(
                    title,
                    route_result(
                        format!("Open {title}"),
                        AwesomebarResultKind::Page,
                        "Page",
                        "",
                        route,
                        0,
                    ),
                );
            }
        }
        for dashboard in boot["dashboards"].as_array().into_iter().flatten() {
            if let Some(name) = dashboard["name"].as_str() {
                catalog.add(
                    name,
                    route_result(
                        format!("{name} Dashboard"),
                        AwesomebarResultKind::Action,
                        "Dashboard",
                        "",
                        name,
                        0,
                    ),
                );
            }
        }
        if let Some(raw) = user["recent"].as_str() {
            if let Ok(forms) = serde_json::from_str::<Vec<[String; 2]>>(raw) {
                for [doctype, name] in forms {
                    catalog.recent.push((
                        name.replace('-', " ").to_lowercase(),
                        route_result(
                            format!("{doctype} {name}"),
                            AwesomebarResultKind::Document,
                            "Form",
                            &doctype,
                            &name,
                            8_000,
                        ),
                    ));
                }
            }
        }
        for link in boot["frequently_visited_links"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if let Some(mut result) = result_from_desk_route(&link["route"]) {
                result.score = link["count"]
                    .as_i64()
                    .unwrap_or_default()
                    .clamp(0, i32::MAX as i64) as i32;
                catalog.frequent.push(result);
            }
        }
        catalog
    }

    pub fn set_workspaces(&mut self, workspaces: &[WorkspaceSidebarItem]) {
        self.entries
            .retain(|(_, row)| row.kind != AwesomebarResultKind::Workspace);
        for workspace in workspaces {
            let label = &workspace.label;
            self.add(
                label,
                route_result(
                    format!("Open {label} Workspace"),
                    AwesomebarResultKind::Workspace,
                    "Workspace",
                    "",
                    &workspace.name,
                    0,
                ),
            );
        }
    }

    pub fn add_page(&mut self, title: &str, target: &str) {
        if self.entries.iter().any(|(_, item)| {
            item.kind == AwesomebarResultKind::Page && item.target == target
        }) {
            return;
        }
        self.add(
            title,
            route_result(format!("Open {title}"), AwesomebarResultKind::Page, "Page", "", target, 10),
        );
    }

    pub fn record_recent(&mut self, route: &Value) {
        if let Some(mut row) = result_from_desk_route(route) {
            let key = row.target.replace('-', " ").to_lowercase();
            row.score = 8_000;
            self.recent
                .retain(|(_, previous)| !same_search_route(previous, &row));
            self.recent.insert(0, (key, row));
            self.recent.truncate(100);
        }
    }

    pub fn search(&self, query: &str, hook_results: &[AwesomebarResult]) -> Vec<AwesomebarResult> {
        let query = normalize_awesomebar_query(query);
        let mut rows = Vec::new();
        let lowercase = query.to_lowercase();
        if query.chars().count() > 1 {
            if let Some((prefix, suffix)) = query.rsplit_once(' ') {
                self.add_matching(&mut rows, prefix, Some(suffix));
            }
            if !query.starts_with('#') {
                rows.push(route_result(
                    format!("Search for {query}"),
                    AwesomebarResultKind::Action,
                    "Global Search",
                    "",
                    &query,
                    10_000,
                ));
                if lowercase.starts_with("new ") {
                    self.add_matching(&mut rows, &query[4..], Some("New"));
                }
                self.add_matching(&mut rows, &query, None);
                self.add_recent(&mut rows, &lowercase);
            }
            rows.extend(hook_results.iter().cloned());
        } else {
            self.add_recent(&mut rows, &lowercase);
            rows.extend(self.frequent.iter().cloned());
        }
        rows.sort_by_key(|row| std::cmp::Reverse(row.score));
        let mut seen = HashSet::new();
        rows.retain(|row| {
            seen.insert((
                row.route_type.clone(),
                row.doctype.clone(),
                row.target.clone(),
            ))
        });
        rows.truncate(99);
        rows
    }

    fn add(&mut self, name: &str, row: AwesomebarResult) {
        self.entries.push((name.to_owned(), row));
    }

    fn add_recent(&self, rows: &mut Vec<AwesomebarResult>, query: &str) {
        rows.extend(
            self.recent
                .iter()
                .filter(|(key, _)| key.contains(query))
                .map(|(_, row)| row.clone()),
        );
    }

    fn add_matching(
        &self,
        rows: &mut Vec<AwesomebarResult>,
        query: &str,
        type_prefix: Option<&str>,
    ) {
        let needle: Vec<char> = query.to_lowercase().chars().collect();
        for (name, row) in &self.entries {
            let group = if row.route_type == "Report Builder" {
                "Report"
            } else {
                &row.route_type
            };
            if type_prefix
                .is_some_and(|prefix| !group.to_lowercase().starts_with(&prefix.to_lowercase()))
            {
                continue;
            }
            let score = desk_match_score(&needle, name);
            if score > 0 {
                let mut matching = row.clone();
                matching.score += score * 100;
                rows.push(matching);
            }
        }
    }
}

pub fn normalize_awesomebar_query(query: &str) -> String {
    query.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn strings(value: &Value) -> impl Iterator<Item = &str> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

fn string_set(value: &Value) -> HashSet<&str> {
    strings(value).collect()
}

fn same_search_route(a: &AwesomebarResult, b: &AwesomebarResult) -> bool {
    a.route_type == b.route_type && a.doctype == b.doctype && a.target == b.target
}

fn route_result(
    title: impl Into<String>,
    kind: AwesomebarResultKind,
    view: &str,
    doctype: &str,
    target: &str,
    score: i32,
) -> AwesomebarResult {
    AwesomebarResult {
        title: title.into(),
        subtitle: String::new(),
        kind,
        route_type: view.to_owned(),
        doctype: doctype.to_owned(),
        target: target.to_owned(),
        score,
    }
}

fn result_from_desk_route(route: &Value) -> Option<AwesomebarResult> {
    use AwesomebarResultKind::{Action, DocType, Document, Page, Report, Workspace};
    let parts: Vec<_> = strings(route).collect();
    let first = parts.first().copied().or_else(|| route.as_str())?;
    let name = parts.get(1).copied().unwrap_or_default();
    let detail = parts.get(2).copied().unwrap_or_default();
    let row = match first {
        "List" if detail == "Report" => route_result(
            format!("{name} Report"),
            DocType,
            "Report Builder",
            name,
            parts.get(3).copied().unwrap_or(name),
            0,
        ),
        "List" | "Tree" if !name.is_empty() => {
            route_result(format!("{name} {first}"), DocType, first, name, name, 0)
        }
        "Form" if !name.is_empty() => {
            let target = if detail.is_empty() { name } else { detail };
            let title = if name == target {
                name.to_owned()
            } else {
                format!("{name} {target}")
            };
            route_result(title, Document, "Form", name, target, 0)
        }
        "Workspaces" | "Workspace" => route_result(
            format!("{name} Workspace"),
            Workspace,
            "Workspace",
            "",
            name,
            0,
        ),
        "query-report" => route_result(format!("{name} Report"), Report, "Report", "", name, 0),
        "dashboard-view" => route_result(
            format!("{name} Dashboard"),
            Action,
            "Dashboard",
            "",
            name,
            0,
        ),
        path if path.starts_with('/')
            || path.starts_with("https://")
            || path.starts_with("http://") =>
        {
            route_result(path, Page, "URL", "", path, 0)
        }
        page if !page.is_empty() => route_result(page, Page, "Page", "", page, 0),
        _ => return None,
    };
    Some(row)
}

// Frappe's fuzzy matcher scores ordered character matches. The rolling rows
// retain the best adjacent and non-adjacent predecessor for each position.
fn desk_match_score(needle: &[char], title: &str) -> i32 {
    let letters: Vec<_> = title.chars().collect();
    if needle.is_empty() || needle.len() > letters.len() {
        return 0;
    }
    let missing = i32::MIN / 2;
    let mut prev = vec![missing; letters.len()];
    let mut curr = prev.clone();
    for (offset, &letter) in needle.iter().enumerate() {
        let mut non_adjacent = missing;
        for (i, &candidate) in letters.iter().enumerate() {
            if i >= 2 {
                non_adjacent = non_adjacent.max(prev[i - 2]);
            }
            curr[i] = missing;
            if candidate.to_lowercase().next() != Some(letter) {
                continue;
            }
            let bonus = match i.checked_sub(1).map(|p| letters[p]) {
                None => 15,
                Some(' ' | '_') => 30,
                Some(previous) if previous.is_lowercase() && candidate.is_uppercase() => 30,
                _ => 0,
            };
            let predecessor = if offset == 0 {
                -(i.min(3) as i32 * 5)
            } else if i == 0 {
                missing
            } else {
                (prev[i - 1] + 25).max(non_adjacent)
            };
            if predecessor > missing / 2 {
                curr[i] = predecessor + bonus;
            }
        }
        std::mem::swap(&mut curr, &mut prev);
    }
    (100 - (letters.len() - needle.len()) as i32 + prev.into_iter().max().unwrap_or(missing)).max(0)
}

pub fn normalize_server_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("Server URL is required".to_owned());
    }
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err("Server URL must start with http:// or https://".to_owned());
    }
    let after_scheme = trimmed
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or_default();
    if after_scheme.is_empty() || after_scheme.starts_with('/') {
        return Err("Server URL must include a hostname".to_owned());
    }
    Ok(trimmed.to_owned())
}

impl ErpClient {
    pub fn login_with_session(
        base_url: &str,
        username: &str,
        password: &str,
    ) -> ErpResult<(Self, SessionInfo)> {
        let normalized_url =
            normalize_server_url(base_url).map_err(|msg| Box::new(ErpError(msg)))?;
        let trimmed_user = username.trim();
        if trimmed_user.is_empty() {
            return Err(Box::new(ErpError("Username is required".to_owned())));
        }
        if password.is_empty() {
            return Err(Box::new(ErpError("Password is required".to_owned())));
        }

        let jar = Arc::new(reqwest::cookie::Jar::default());
        let client = crate::default_http_client_builder()
            .cookie_provider(jar.clone())
            .build()?;
        let response = client
            .post(format!("{normalized_url}/api/method/login"))
            .json(&json!({ "usr": trimmed_user, "pwd": password }))
            .send()?;
        let status = response.status();
        let body = response
            .json::<Value>()
            .unwrap_or_else(|_| json!({ "error": "non-json login response" }));
        if !status.is_success() {
            return Err(Box::new(ErpError(format!("HTTP {status}: {}", compact_error(&body)))));
        }

        let full_name = body
            .get("full_name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned);

        let erp_client = Self {
            base_url: normalized_url.clone(),
            username: username.to_owned(),
            client,
            session_cookies: Some(jar),
            csrf_token: Arc::new(RwLock::new(None)),
            sysdefaults_cache: Arc::new(RwLock::new(None)),
        };

        let verified_user = erp_client.get_logged_user()?;
        let authenticated =
            !verified_user.is_empty() && !verified_user.eq_ignore_ascii_case("Guest");
        if !authenticated {
            return Err(Box::new(ErpError(
                "Login succeeded without an authenticated user session".to_owned(),
            )));
        }

        let session = SessionInfo {
            user: verified_user,
            full_name,
            base_url: normalized_url,
            authenticated: true,
        };
        Ok((erp_client.with_verified_username(&session.user), session))
    }

    pub fn get_logged_user(&self) -> ErpResult<String> {
        let mut request = self
            .client
            .get(format!("{}/api/method/frappe.auth.get_logged_user", self.base_url));
        if let Some(token) = self.csrf_token.read().ok().and_then(|token| token.clone()) {
            request = request.header("X-Frappe-CSRF-Token", token);
        }
        let response = request.send()?;
        let status = response.status();
        let body = response
            .json::<Value>()
            .unwrap_or_else(|_| json!({ "error": "non-json ERP response" }));
        if !status.is_success() {
            return Err(Box::new(ErpError(format!("HTTP {status}: {}", compact_error(&body)))));
        }
        let user = body
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned();
        if user.is_empty() {
            return Err(Box::new(ErpError(
                "Empty user returned by frappe.auth.get_logged_user".to_owned(),
            )));
        }
        Ok(user)
    }

    pub fn logout(&self) -> ErpResult<()> {
        let mut request = self
            .client
            .post(format!("{}/api/method/logout", self.base_url));
        if let Some(token) = self.csrf_token.read().ok().and_then(|token| token.clone()) {
            request = request.header("X-Frappe-CSRF-Token", token);
        }
        let response = request.send()?;
        let status = response.status();
        if let Ok(mut slot) = self.csrf_token.write() {
            *slot = None;
        }
        if !status.is_success() {
            let body = response
                .json::<Value>()
                .unwrap_or_else(|_| json!({ "error": format!("HTTP {status}") }));
            return Err(Box::new(ErpError(format!("HTTP {status}: {}", compact_error(&body)))));
        }
        Ok(())
    }

    pub fn workspace_sidebar_items(&self) -> ErpResult<Vec<WorkspaceSidebarItem>> {
        // Frappe <= v15 exposes `get_workspace_sidebar_items`; v16 removed it and builds the
        // sidebar from boot. Fall back to listing Workspace records directly.
        let payload = match self.post_method(
            "frappe.desk.desktop.get_workspace_sidebar_items",
            &json!({}),
        ) {
            Ok(payload) => payload,
            Err(_) => self.post_method(
                "frappe.client.get_list",
                &json!({
                    "doctype": "Workspace",
                    "fields": [
                        "name", "title", "icon", "module", "parent_page",
                        "public", "is_hidden", "sequence_id"
                    ],
                    "filters": { "public": 1 },
                    "order_by": "sequence_id asc",
                    "limit_page_length": 0,
                }),
            )?,
        };
        Ok(parse_workspace_sidebar_items(&payload))
    }

    pub fn workspace_desktop_page(&self, page_name: &str) -> ErpResult<WorkspacePage> {
        self.workspace_desktop_page_with_visibility(page_name, None).or_else(|error| {
            if error.to_string().starts_with("HTTP 404 ") {
                self.workspace_desktop_page_with_visibility(page_name, Some(true))
            } else {
                Err(error)
            }
        })
    }

    pub fn workspace_desktop_page_with_visibility(
        &self,
        page_name: &str,
        public: Option<bool>,
    ) -> ErpResult<WorkspacePage> {
        let mut page = json!({ "name": page_name, "title": page_name });
        if let Some(public) = public {
            page["public"] = json!(u8::from(public));
        }
        let page_arg = page.to_string();
        let payload = self.post_method(
            "frappe.desk.desktop.get_desktop_page",
            &json!({ "page": page_arg }),
        )?;
        let mut workspace = parse_workspace_page(page_name, &payload);
        if let Ok(doc) = self.get_document("Workspace", page_name) {
            workspace.content = doc["content"].as_str()
                .and_then(|content| serde_json::from_str(content).ok())
                .unwrap_or_default();
        }
        Ok(workspace)
    }

    pub fn workspace_number_card_value(
        &self,
        doc: &Value,
        document_type: Option<&str>,
        filters_json: Option<&str>,
    ) -> ErpResult<String> {
        let filters = filters_json
            .filter(|raw| !raw.trim().is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| {
                doc.get("filters_json")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
            })
            .unwrap_or_else(|| "[]".to_owned());
        let payload = self.post_method(
            "frappe.desk.doctype.number_card.number_card.get_result",
            &json!({
                "doc": doc.to_string(),
                "filters": filters,
                "to_date": Value::Null,
            }),
        );
        match payload {
            Ok(value) => Ok(parse_number_card_value(&value)),
            Err(error) if error.to_string().contains("429 Too Many Requests") => Err(error),
            Err(_) => {
                if let Some(doctype) = document_type.filter(|dt| !dt.trim().is_empty()) {
                    let parsed_filters =
                        serde_json::from_str::<Value>(&filters).unwrap_or_else(|_| json!([]));
                    let count = self.document_count_raw(doctype, parsed_filters)?;
                    Ok(format_integer_with_commas(count))
                } else {
                    Ok("0".to_owned())
                }
            }
        }
    }

    pub fn workspace_shortcut_count(&self, doctype: &str, stats_filter: &str) -> ErpResult<i64> {
        let parsed_filters = if stats_filter.trim().is_empty() {
            json!([])
        } else {
            serde_json::from_str::<Value>(stats_filter).unwrap_or_else(|_| json!([]))
        };
        self.document_count_raw(doctype, parsed_filters)
    }

    pub fn awesomebar_search_link(
        &self,
        doctype: &str,
        txt: &str,
        page_length: usize,
    ) -> ErpResult<Vec<AwesomebarResult>> {
        let payload = self.post_method(
            "frappe.desk.search.search_link",
            &json!({
                "doctype": doctype,
                "txt": txt,
                "page_length": page_length.clamp(1, 50),
            }),
        )?;
        Ok(parse_search_link_results(doctype, &payload))
    }

    pub fn awesomebar_catalog(&self) -> ErpResult<AwesomebarCatalog> {
        Ok(AwesomebarCatalog::from_boot(&self.desk_boot()?))
    }

    pub(crate) fn desk_boot(&self) -> ErpResult<Value> {
        let html = self.app_html()?;
        let assignment = html
            .split_once("frappe.boot =")
            .map(|(_, value)| value)
            .ok_or_else(|| ErpError("Desk boot data unavailable".to_owned()))?;
        serde_json::Deserializer::from_str(assignment.trim_start())
            .into_iter::<Value>()
            .next()
            .transpose()?
            .ok_or_else(|| ErpError("Desk boot data was empty".to_owned()).into())
    }

    pub fn awesomebar_hook_results(&self, query: &str) -> ErpResult<Vec<AwesomebarResult>> {
        let payload = self.post_method(
            "frappe.desk.search.awesomebar_search",
            &json!({ "txt": query }),
        )?;
        Ok(payload
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| {
                let title = item["label"].as_str().or_else(|| item["value"].as_str())?;
                let mut row = result_from_desk_route(&item["route"])?;
                row.title = title.to_owned();
                row.subtitle = json_str(item, "description");
                row.score = (item["index"].as_f64().unwrap_or_default() * 100.0) as i32;
                Some(row)
            })
            .collect())
    }

    pub fn global_search(
        &self,
        text: &str,
        start: usize,
        limit: usize,
    ) -> ErpResult<Vec<AwesomebarResult>> {
        let args = if start == 0 {
            json!({ "text": text })
        } else {
            json!({ "text": text, "start": start, "limit": limit.clamp(1, 50) })
        };
        let payload = self.post_method("frappe.utils.global_search.search", &args)?;
        Ok(group_global_search_results(parse_global_search_results(
            &payload,
        )))
    }
}

fn group_global_search_results(rows: Vec<AwesomebarResult>) -> Vec<AwesomebarResult> {
    let mut groups: Vec<Vec<AwesomebarResult>> = Vec::new();
    for mut row in rows {
        // Global Search links to each record as a Form, including configuration DocTypes.
        row.kind = AwesomebarResultKind::Document;
        row.route_type = "Form".into();
        if let Some(group) = groups
            .iter_mut()
            .find(|group| group[0].doctype == row.doctype)
        {
            group.push(row);
        } else {
            groups.push(vec![row]);
        }
    }
    groups.into_iter().flatten().collect()
}

pub fn parse_workspace_sidebar_items(payload: &Value) -> Vec<WorkspaceSidebarItem> {
    let raw_pages = payload
        .get("pages")
        .and_then(Value::as_array)
        .or_else(|| payload.as_array());
    let Some(pages) = raw_pages else {
        return Vec::new();
    };

    let mut items: Vec<WorkspaceSidebarItem> = pages
        .iter()
        .filter_map(|entry| {
            let name = json_str(entry, "name");
            let title = json_str(entry, "title");
            let label = json_str(entry, "label");
            let resolved_name = if !name.is_empty() {
                name
            } else if !title.is_empty() {
                title.clone()
            } else {
                label.clone()
            };
            if resolved_name.is_empty() {
                return None;
            }
            let resolved_title = if !title.is_empty() {
                title
            } else if !label.is_empty() {
                label.clone()
            } else {
                resolved_name.clone()
            };
            let resolved_label = if !label.is_empty() {
                label
            } else {
                resolved_title.clone()
            };
            Some(WorkspaceSidebarItem {
                name: resolved_name,
                title: resolved_title,
                label: resolved_label,
                icon: json_str(entry, "icon"),
                module: json_str(entry, "module"),
                parent_page: json_str(entry, "parent_page"),
                public: json_bool(entry, "public", true),
                is_hidden: json_bool(entry, "is_hidden", false),
                sequence_id: entry
                    .get("sequence_id")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0),
            })
        })
        .filter(|item| !item.is_hidden)
        .collect();

    items.sort_by(|left, right| {
        left.sequence_id
            .partial_cmp(&right.sequence_id)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.label.cmp(&right.label))
    });
    items
}

pub fn parse_workspace_page(page_name: &str, payload: &Value) -> WorkspacePage {
    let shortcuts = extract_section_items(payload, "shortcuts")
        .into_iter()
        .filter_map(|item| {
            let label = json_str(item, "label");
            let link_to = json_str(item, "link_to");
            if label.is_empty() && link_to.is_empty() {
                return None;
            }
            let shortcut_type = {
                let raw = json_str(item, "type");
                if raw.is_empty() {
                    "DocType".to_owned()
                } else {
                    raw
                }
            };
            let count_text = item
                .get("count")
                .and_then(|v| {
                    v.as_i64()
                        .map(format_integer_with_commas)
                        .or_else(|| v.as_str().map(ToOwned::to_owned))
                })
                .unwrap_or_default();
            Some(WorkspaceShortcut {
                label: if label.is_empty() {
                    link_to.clone()
                } else {
                    label
                },
                link_to: if link_to.is_empty() {
                    json_str(item, "url")
                } else {
                    link_to
                },
                shortcut_type,
                color: json_str(item, "color"),
                stats_filter: json_str(item, "stats_filter"),
                format: json_str(item, "format"),
                count_text,
                doc_view: json_str(item, "doc_view"),
            })
        })
        .collect();

    let number_cards = extract_section_items(payload, "number_cards")
        .into_iter()
        .filter_map(|item| {
            let name = json_str(item, "number_card_name");
            let fallback_name = json_str(item, "name");
            let label = json_str(item, "label");
            let resolved_name = if !name.is_empty() {
                name
            } else if !fallback_name.is_empty() {
                fallback_name
            } else {
                label.clone()
            };
            if resolved_name.is_empty() {
                return None;
            }
            let value_text = item
                .get("value")
                .map(parse_number_card_value)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "—".to_owned());
            Some(WorkspaceNumberCard {
                name: resolved_name.clone(),
                label: if label.is_empty() {
                    resolved_name
                } else {
                    label
                },
                document_type: json_str(item, "document_type"),
                function: json_str(item, "function"),
                value_text,
                color: json_str(item, "color"),
                filters_json: json_str(item, "filters_json"),
                display_value: String::new(),
                display_tooltip: String::new(),
                comparison: String::new(),
            })
        })
        .collect();

    let link_cards = extract_section_items(payload, "cards")
        .into_iter()
        .filter_map(|card| {
            let label = json_str(card, "label");
            let links: Vec<WorkspaceLink> = card
                .get("links")
                .and_then(Value::as_array)
                .map(|entries| {
                    entries
                        .iter()
                        .filter_map(|entry| {
                            let link_label = json_str(entry, "label");
                            let link_to = json_str(entry, "link_to");
                            if link_label.is_empty() && link_to.is_empty() {
                                return None;
                            }
                            let link_type = {
                                let raw = json_str(entry, "link_type");
                                if raw.is_empty() {
                                    let alt = json_str(entry, "type");
                                    if alt.is_empty() {
                                        "DocType".to_owned()
                                    } else {
                                        alt
                                    }
                                } else {
                                    raw
                                }
                            };
                            Some(WorkspaceLink {
                                label: if link_label.is_empty() {
                                    link_to.clone()
                                } else {
                                    link_label.clone()
                                },
                                link_to: if link_to.is_empty() {
                                    link_label
                                } else {
                                    link_to
                                },
                                link_type,
                                description: json_str(entry, "description"),
                                onboard: json_bool(entry, "onboard", false),
                                is_query_report: json_bool(entry, "is_query_report", false),
                                report_filters: entry.get("report_filters").or_else(|| entry.get("filters"))
                                    .map(|value| value.as_str().map(str::to_owned).unwrap_or_else(|| value.to_string()))
                                    .unwrap_or_default(),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            if label.is_empty() && links.is_empty() {
                return None;
            }
            Some(WorkspaceLinkCard {
                label: if label.is_empty() {
                    "Links".to_owned()
                } else {
                    label
                },
                icon: json_str(card, "icon"),
                links,
            })
        })
        .collect();

    let charts = extract_section_items(payload, "charts")
        .into_iter()
        .filter_map(|chart| {
            let chart_name = json_str(chart, "chart_name");
            let label = json_str(chart, "label");
            let resolved_name = if !chart_name.is_empty() {
                chart_name
            } else {
                label.clone()
            };
            if resolved_name.is_empty() {
                return None;
            }
            let chart_type = {
                let raw = json_str(chart, "type");
                if raw.is_empty() {
                    "Bar".to_owned()
                } else {
                    raw
                }
            };
            let series_values = chart
                .get("values")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(Value::as_f64).collect::<Vec<_>>())
                .unwrap_or_default();
            let summary_text = {
                let explicit = json_str(chart, "summary");
                if !explicit.is_empty() {
                    explicit
                } else if !series_values.is_empty() {
                    let total: f64 = series_values.iter().sum();
                    format!("Total {:.0} across {} pts", total, series_values.len())
                } else {
                    format!("{chart_type} chart")
                }
            };
            let series_labels = chart
                .get("labels")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(ToOwned::to_owned)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let series_name = {
                let explicit = json_str(chart, "series_name");
                if explicit.is_empty() {
                    json_str(chart, "dataset_name")
                } else {
                    explicit
                }
            };
            Some(WorkspaceChart {
                chart_name: resolved_name.clone(),
                label: if label.is_empty() {
                    resolved_name
                } else {
                    label
                },
                chart_type,
                summary_text,
                series_values,
                series_labels,
                series_name,
                source: None,
                effective_filters: Value::Null,
                has_filter_dialog: false,
            })
        })
        .collect();

    let title = {
        let explicit = json_str(payload, "title");
        if explicit.is_empty() {
            page_name.to_owned()
        } else {
            explicit
        }
    };

    WorkspacePage {
        name: page_name.to_owned(),
        title,
        shortcuts,
        number_cards,
        link_cards,
        charts,
        content: Vec::new(),
    }
}

pub fn parse_number_card_value(payload: &Value) -> String {
    if let Some(num) = payload.as_i64() {
        return format_integer_with_commas(num);
    }
    if let Some(num) = payload.as_f64() {
        if (num.fract()).abs() < f64::EPSILON {
            return format_integer_with_commas(num as i64);
        }
        return format!("{num:.2}");
    }
    if let Some(text) = payload.as_str() {
        return text.trim().to_owned();
    }
    if let Some(obj) = payload.as_object() {
        if let Some(inner) = obj.get("value") {
            return parse_number_card_value(inner);
        }
    }
    "0".to_owned()
}

pub fn parse_search_link_results(doctype: &str, payload: &Value) -> Vec<AwesomebarResult> {
    let Some(items) = payload.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|entry| {
            let value = json_str(entry, "value");
            if value.is_empty() {
                return None;
            }
            let description = json_str(entry, "description");
            let is_doctype_search = doctype.eq_ignore_ascii_case("DocType");
            let is_report_search = doctype.eq_ignore_ascii_case("Report");
            let is_workspace_search = doctype.eq_ignore_ascii_case("Workspace");
            let kind = if is_doctype_search {
                AwesomebarResultKind::DocType
            } else if is_report_search {
                AwesomebarResultKind::Report
            } else if is_workspace_search {
                AwesomebarResultKind::Workspace
            } else {
                AwesomebarResultKind::Document
            };
            let subtitle = if description.is_empty() {
                doctype.to_owned()
            } else {
                description
            };
            Some(AwesomebarResult {
                title: value.clone(),
                subtitle,
                kind,
                route_type: kind.as_route_type().to_owned(),
                doctype: if is_doctype_search {
                    value.clone()
                } else {
                    doctype.to_owned()
                },
                target: value,
                score: 60,
            })
        })
        .collect()
}

pub fn parse_global_search_results(payload: &Value) -> Vec<AwesomebarResult> {
    let Some(items) = payload.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|entry| {
            let doctype = json_str(entry, "doctype");
            let name = json_str(entry, "name");
            let title = {
                let raw = json_str(entry, "title");
                if raw.is_empty() {
                    name.clone()
                } else {
                    raw
                }
            };
            if title.is_empty() && name.is_empty() {
                return None;
            }
            let content = json_str(entry, "content");
            let kind = if doctype.eq_ignore_ascii_case("Report") {
                AwesomebarResultKind::Report
            } else if doctype.eq_ignore_ascii_case("Workspace") {
                AwesomebarResultKind::Workspace
            } else if doctype.eq_ignore_ascii_case("Page") {
                AwesomebarResultKind::Page
            } else {
                AwesomebarResultKind::Document
            };
            let subtitle = if content.is_empty() {
                doctype.clone()
            } else {
                let snippet: String = content.chars().take(72).collect();
                format!("{doctype} Â· {snippet}")
            };
            let rank = entry.get("rank").and_then(Value::as_f64).unwrap_or(0.0);
            Some(AwesomebarResult {
                title,
                subtitle,
                kind,
                route_type: kind.as_route_type().to_owned(),
                doctype,
                target: name,
                score: 50 + (rank * 10.0) as i32,
            })
        })
        .collect()
}

pub fn fuzzy_score(query: &str, candidate: &str) -> Option<i32> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return Some(1);
    }
    let c = candidate.to_ascii_lowercase();
    if c == q {
        return Some(200);
    }
    if c.starts_with(&q) {
        return Some(160 - (c.len().saturating_sub(q.len()) as i32).min(40));
    }
    if let Some(idx) = c.find(&q) {
        let word_boundary = idx == 0
            || matches!(
                c.as_bytes().get(idx.saturating_sub(1)),
                Some(b' ' | b'-' | b'_' | b'/')
            );
        return Some(if word_boundary { 130 } else { 105 } - (idx as i32).min(35));
    }

    // Subsequence fuzzy match (e.g. "si" -> "Sales Invoice", "glr" -> "General Ledger Report").
    let mut score = 40;
    let mut prev_match: Option<usize> = None;
    let mut cursor = 0usize;
    let c_chars: Vec<char> = c.chars().collect();
    for qc in q.chars() {
        let mut found = None;
        for (idx, &cc) in c_chars.iter().enumerate().skip(cursor) {
            if cc == qc {
                found = Some(idx);
                break;
            }
        }
        let idx = found?;
        if idx == 0 || matches!(c_chars.get(idx.saturating_sub(1)), Some(' ' | '-' | '_' | '/')) {
            score += 18;
        }
        if let Some(prev) = prev_match {
            if idx == prev + 1 {
                score += 12;
            }
        }
        prev_match = Some(idx);
        cursor = idx + 1;
    }
    Some(score - (c_chars.len() as i32 / 4).min(25))
}

pub fn merge_awesomebar_results(
    query: &str,
    local_nav: &[AwesomebarResult],
    remote: &[AwesomebarResult],
    limit: usize,
) -> Vec<AwesomebarResult> {
    let trimmed = query.trim();
    let mut ranked: Vec<AwesomebarResult> = Vec::new();

    for item in local_nav {
        let title_score = fuzzy_score(trimmed, &item.title);
        let subtitle_score = fuzzy_score(trimmed, &item.subtitle).map(|s| s - 15);
        let best = match (title_score, subtitle_score) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        if let Some(score) = best {
            let mut copy = item.clone();
            copy.score = score + item.score.min(20);
            ranked.push(copy);
        }
    }

    for item in remote {
        let bonus = fuzzy_score(trimmed, &item.title).unwrap_or(20);
        let mut copy = item.clone();
        copy.score = item.score.max(bonus);
        ranked.push(copy);
    }

    ranked.sort_by(|left, right| {
        right
            .score
            .cmp(&left.score)
            .then_with(|| left.title.cmp(&right.title))
    });

    let mut seen: HashSet<(String, String, String)> = HashSet::new();
    let mut deduped = Vec::new();
    for item in ranked {
        let key = (
            item.route_type.to_ascii_lowercase(),
            item.doctype.to_ascii_lowercase(),
            item.target.to_ascii_lowercase(),
        );
        if seen.insert(key) {
            deduped.push(item);
            if deduped.len() >= limit {
                break;
            }
        }
    }
    deduped
}

fn extract_section_items<'a>(payload: &'a Value, section: &str) -> Vec<&'a Value> {
    payload
        .get(section)
        .and_then(|sec| sec.get("items").or(Some(sec)))
        .and_then(Value::as_array)
        .map(|arr| arr.iter().collect())
        .unwrap_or_default()
}

fn json_str(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned()
}

fn json_bool(value: &Value, key: &str, default: bool) -> bool {
    match value.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
        _ => default,
    }
}

fn format_integer_with_commas(value: i64) -> String {
    let negative = value < 0;
    let digits = value.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 1);
    if negative {
        out.push('-');
    }
    for (idx, ch) in digits.chars().enumerate() {
        if idx > 0 && (digits.len() - idx) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desk_catalog_orders_commands_like_the_web_oracle() {
        let catalog = AwesomebarCatalog::from_boot(&json!({
            "user": {
                "can_read": ["Sales Invoice", "Item", "Item Price", "Item Group", "Private Item"],
                "can_search": ["Sales Invoice", "Item", "Item Price", "Item Group"],
                "can_create": ["Sales Invoice", "Item", "Item Price", "Item Group"],
                "can_get_report": ["Sales Invoice", "Item", "Item Price", "Item Group"],
                "recent": "[[\"Sales Invoice\",\"NEWEST\"],[\"Item\",\"OLDER\"]]"
            },
            "tree_view_doctypes": ["Item Group"],
            "allowed_reports": {
                "Sales Invoice Trends": {"ref_doctype": "Sales Invoice"},
                "General Ledger": {},
                "General and Payment Ledger Comparison": {},
                "Item Prices": {}
            }
        }));
        let titles = |query: &str| {
            catalog
                .search(query, &[])
                .into_iter()
                .map(|row| row.title)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            titles(" sales   inv "),
            [
                "Sales Invoice List",
                "Sales Invoice Report",
                "New Sales Invoice",
                "Report Sales Invoice Trends",
                "Search for sales inv",
            ]
        );
        assert_eq!(
            &titles("item")[..10],
            [
                "Item List",
                "Item Report",
                "New Item",
                "Item Price List",
                "Item Group Tree",
                "Item Price Report",
                "Item Group Report",
                "New Item Price",
                "New Item Group",
                "Report Item Prices",
            ]
        );
        assert_eq!(
            titles("general ledger"),
            [
                "Report General Ledger",
                "Report General and Payment Ledger Comparison",
                "Search for general ledger",
            ]
        );
        assert_eq!(titles("KM-BUNDLE"), ["Search for KM-BUNDLE"]);
        assert_eq!(titles(""), ["Sales Invoice NEWEST", "Item OLDER"]);
        assert!(!titles("item").iter().any(|row| row.contains("Private")));
    }

    #[test]
    fn global_search_preserves_first_seen_doctype_order_and_uses_forms() {
        let rows = group_global_search_results(parse_global_search_results(&json!([
            {"doctype": "Item", "name": "one"},
            {"doctype": "Report", "name": "two"},
            {"doctype": "Item", "name": "three"}
        ])));
        assert_eq!(
            rows.iter()
                .map(|row| row.target.as_str())
                .collect::<Vec<_>>(),
            ["one", "three", "two"]
        );
        assert!(rows
            .iter()
            .all(|row| row.kind == AwesomebarResultKind::Document));
    }

    #[test]
    fn normalize_server_url_trims_slashes_and_rejects_invalid_schemes() {
        assert_eq!(
            normalize_server_url("  http://127.0.0.1:18087/// ").unwrap(),
            "http://127.0.0.1:18087"
        );
        assert_eq!(
            normalize_server_url("https://erp.example.com/").unwrap(),
            "https://erp.example.com"
        );
        assert!(normalize_server_url("").is_err());
        assert!(normalize_server_url("erp.example.com").is_err());
        assert!(normalize_server_url("http://").is_err());
    }

    #[test]
    fn login_with_session_validates_inputs_before_network() {
        assert!(ErpClient::login_with_session("", "Administrator", "admin").is_err());
        assert!(
            ErpClient::login_with_session("http://127.0.0.1:18087", "   ", "admin").is_err()
        );
        assert!(
            ErpClient::login_with_session("http://127.0.0.1:18087", "Administrator", "").is_err()
        );
    }

    #[test]
    fn parse_workspace_sidebar_filters_hidden_and_sorts_by_sequence() {
        let payload = json!({
            "pages": [
                { "name": "Stock", "title": "Stock", "label": "Stock", "module": "Stock", "sequence_id": 3.0, "is_hidden": 0, "public": 1 },
                { "name": "Hidden", "title": "Hidden", "label": "Hidden", "sequence_id": 1.0, "is_hidden": 1 },
                { "name": "Accounting", "title": "Accounting", "label": "Accounting", "module": "Accounts", "sequence_id": 2.0, "is_hidden": false, "public": true }
            ]
        });
        let items = parse_workspace_sidebar_items(&payload);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].name, "Accounting");
        assert_eq!(items[1].name, "Stock");
    }

    #[test]
    fn parse_workspace_page_extracts_shortcuts_number_cards_link_cards_and_charts() {
        let payload = json!({
            "title": "Accounting",
            "shortcuts": {
                "items": [
                    { "label": "Chart of Accounts", "link_to": "Account", "type": "DocType", "doc_view": "Tree", "count": 42 },
                    { "label": "General Ledger", "link_to": "General Ledger", "type": "Report" }
                ]
            },
            "number_cards": {
                "items": [
                    { "number_card_name": "Total Outgoing Bills", "label": "Total Outgoing Bills", "document_type": "Sales Invoice", "value": 12450 }
                ]
            },
            "cards": {
                "items": [
                    {
                        "label": "Accounting Masters",
                        "links": [
                            { "label": "Company", "link_to": "Company", "link_type": "DocType" },
                            { "label": "Trial Balance", "link_to": "Trial Balance", "link_type": "Report", "is_query_report": 1 }
                        ]
                    }
                ]
            },
            "charts": {
                "items": [
                    { "chart_name": "Profit and Loss", "label": "Profit and Loss", "type": "Bar", "values": [10.0, 25.0, 40.0] }
                ]
            }
        });

        let page = parse_workspace_page("Accounting", &payload);
        assert_eq!(page.title, "Accounting");
        assert_eq!(page.shortcuts.len(), 2);
        assert_eq!(page.shortcuts[0].doc_view, "Tree");
        assert_eq!(page.shortcuts[0].count_text, "42");
        assert_eq!(page.number_cards.len(), 1);
        assert_eq!(page.number_cards[0].value_text, "12,450");
        assert_eq!(page.link_cards.len(), 1);
        assert_eq!(page.link_cards[0].links.len(), 2);
        assert!(page.link_cards[0].links[1].is_query_report);
        assert_eq!(page.charts.len(), 1);
        assert_eq!(page.charts[0].series_values, vec![10.0, 25.0, 40.0]);
    }

    #[test]
    fn parse_search_link_and_global_search_build_routable_results() {
        let link_payload = json!([
            { "value": "Sales Invoice", "description": "Accounts" }
        ]);
        let link_results = parse_search_link_results("DocType", &link_payload);
        assert_eq!(link_results.len(), 1);
        assert_eq!(link_results[0].kind, AwesomebarResultKind::DocType);
        assert_eq!(link_results[0].route_type, "List");

        let global_payload = json!([
            { "doctype": "Sales Invoice", "name": "ACC-SINV-2026-0001", "content": "Customer ACME Corp", "rank": 2.5 }
        ]);
        let global_results = parse_global_search_results(&global_payload);
        assert_eq!(global_results.len(), 1);
        assert_eq!(global_results[0].kind, AwesomebarResultKind::Document);
        assert_eq!(global_results[0].target, "ACC-SINV-2026-0001");
    }

    #[test]
    fn fuzzy_score_and_merge_rank_exact_prefix_and_subsequence_matches() {
        let exact = fuzzy_score("Stock", "Stock").unwrap();
        let prefix = fuzzy_score("Sto", "Stock Entry").unwrap();
        let subseq = fuzzy_score("se", "Stock Entry").unwrap();
        assert!(exact > prefix);
        assert!(prefix > subseq);
        assert!(fuzzy_score("zzz", "Stock Entry").is_none());

        let local = vec![
            AwesomebarResult {
                title: "Stock Entry".to_owned(),
                subtitle: "DocType Â· Stock".to_owned(),
                kind: AwesomebarResultKind::DocType,
                route_type: "List".to_owned(),
                doctype: "Stock Entry".to_owned(),
                target: "Stock Entry".to_owned(),
                score: 10,
            },
            AwesomebarResult {
                title: "Sales Invoice".to_owned(),
                subtitle: "DocType Â· Accounts".to_owned(),
                kind: AwesomebarResultKind::DocType,
                route_type: "List".to_owned(),
                doctype: "Sales Invoice".to_owned(),
                target: "Sales Invoice".to_owned(),
                score: 10,
            },
        ];
        let merged = merge_awesomebar_results("si", &local, &[], 10);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].title, "Sales Invoice");
    }
}
