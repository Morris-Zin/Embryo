// Khitmee Desktop native Frappe rendering engine.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::{Display, Formatter};

/// Canonical route mapping for `AppWindow.current-screen`.
///
/// Screen IDs are shared across all shards:
/// - `0` / `4`: Counter Sales
/// - `1`: Counter Stock Transfer
/// - `2`: Legacy Invoice List
/// - `3`: Legacy Invoice Detail
/// - `5`: `FrappeListView`
/// - `6`: `FrappeFormView`
/// - `7`: `FrappeTreeView`
/// - `8`: `FrappeLoginView`
/// - `9`: `FrappeWorkspaceView`
/// - `10`: `FrappeReportView`
/// - `11`: `FrappeDashboardView`
/// - `12`: `FrappeKanbanView`
/// - `13`: `FrappeCalendarView`
/// - `14`: `FrappePrintPreviewView`
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    Home {
        workspace: String,
    },
    List {
        doctype: String,
    },
    /// The report-builder view of a doctype (`/app/<doctype>/view/report`).
    /// `Report` below is the named query-report page (`/app/query-report/<name>`).
    ListReport {
        doctype: String,
        options: Vec<(String, String)>,
    },
    Form {
        doctype: String,
        name: String,
    },
    NewForm {
        doctype: String,
    },
    Tree {
        doctype: String,
    },
    Report {
        name: String,
    },
    Dashboard {
        doctype: String,
    },
    NamedDashboard {
        name: String,
    },
    Kanban {
        doctype: String,
        board: String,
    },
    Calendar {
        doctype: String,
    },
    Print {
        doctype: String,
        name: String,
        format: String,
    },
    Page {
        page: String,
    },
    Counter(i32),
    Login,
}

const COUNTER_PAGE_PATHS: [&str; 5] = [
    "khitmee-sales",
    "khitmee-stock-transfer",
    "khitmee-sales/invoices",
    "khitmee-sales/invoice-detail",
    "khitmee-sales/item-search",
];

fn counter_page_screen(path: &str) -> Option<i32> {
    match path {
        "khitmee_sales" => Some(0),
        "khitmee_transfer" => Some(1),
        _ => COUNTER_PAGE_PATHS
            .iter()
            .position(|page| page.eq_ignore_ascii_case(path))
            .map(|screen| screen as i32),
    }
}

/// Exact inverse tables for Desk slugs. `frappe.router.slug` is deliberately
/// lossy (`Sales Invoice` and `sales invoice` have the same slug), so the web
/// router also resolves segments through boot registries rather than by trying
/// to reverse the slug transformation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RouteTables {
    pub doctypes_by_slug: BTreeMap<String, String>,
    pub workspaces_by_slug: BTreeMap<String, String>,
    pub pages_by_slug: BTreeMap<String, String>,
    shell_slugs: BTreeSet<String>,
}

impl RouteTables {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert_doctype(&mut self, doctype: impl Into<String>) {
        let doctype = doctype.into();
        self.doctypes_by_slug
            .insert(frappe_router_slug(&doctype), doctype);
    }

    pub fn insert_workspace(&mut self, workspace: impl Into<String>) {
        let workspace = workspace.into();
        self.workspaces_by_slug
            .insert(frappe_router_slug(&workspace), workspace);
    }

    pub fn insert_page(&mut self, page: impl Into<String>) {
        let page = page.into();
        self.pages_by_slug
            .insert(frappe_router_slug(&page), page);
    }

    pub fn extend_from_boot(&mut self, boot: &serde_json::Value) {
        if let Some(sidebars) = boot["module_sidebars"].as_object() {
            self.shell_slugs.extend(sidebars.keys().map(|name| frappe_shell_slug(name)));
        }
        if let Some(modules) = boot["module_app"].as_object() {
            self.shell_slugs.extend(modules.keys().map(|module| frappe_shell_slug(&module.replace('_', " "))));
        }
        for name in boot["user"]["can_read"].as_array().into_iter().flatten() {
            if let Some(name) = name.as_str() {
                self.insert_doctype(name);
            }
        }
        for page in boot["workspaces"]["pages"].as_array().into_iter().flatten() {
            if let Some(name) = page["name"].as_str().or_else(|| page["title"].as_str()) {
                self.insert_workspace(name);
            }
        }
        if let Some(pages) = boot["page_info"].as_object() {
            for (name, page) in pages {
                self.insert_page(page["route"].as_str().filter(|route| !route.is_empty()).unwrap_or(name));
            }
        }
    }

    #[cfg(test)]
    pub fn from_routes(routes: &[Route]) -> Self {
        let mut tables = Self::new();
        for route in routes {
            match route {
                Route::Home { workspace } if !workspace.is_empty() => {
                    tables.insert_workspace(workspace.clone())
                }
                Route::List { doctype }
                | Route::ListReport { doctype, .. }
                | Route::Form { doctype, .. }
                | Route::NewForm { doctype }
                | Route::Tree { doctype }
                | Route::Dashboard { doctype }
                | Route::Kanban { doctype, .. }
                | Route::Calendar { doctype }
                | Route::Print { doctype, .. } => tables.insert_doctype(doctype.clone()),
                Route::Page { page } => tables.insert_page(page.clone()),
                Route::Home { .. }
                | Route::Report { .. }
                | Route::NamedDashboard { .. }
                | Route::Counter(_)
                | Route::Login => {}
            }
        }
        tables
    }

    fn resolve_doctype(&self, slug: &str) -> String {
        self.doctypes_by_slug
            .get(slug)
            .cloned()
            .unwrap_or_else(|| humanize_slug_fallback(slug))
    }

    fn resolve_workspace(&self, slug: &str) -> Option<String> {
        self.workspaces_by_slug.get(slug).cloned()
    }

    fn resolve_page(&self, slug: &str) -> Option<String> {
        self.pages_by_slug.get(slug).cloned()
    }

    fn knows_doctype(&self, slug: &str) -> bool {
        self.doctypes_by_slug.contains_key(slug)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteParseError {
    pub path: String,
    pub reason: String,
}

impl Display for RouteParseError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "invalid Desk route `{}`: {}", self.path, self.reason)
    }
}

impl std::error::Error for RouteParseError {}

/// `frappe.router.slug` in Frappe: lowercase and replace literal spaces with
/// hyphens. It intentionally does not strip punctuation or underscores.
pub fn frappe_router_slug(name: &str) -> String {
    name.to_lowercase().replace(' ', "-")
}

pub(super) fn frappe_shell_slug(name: &str) -> String {
    name.to_lowercase()
        .replace('&', " and ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("-")
}

fn humanize_slug_fallback(slug: &str) -> String {
    slug.split('-')
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn encode_path_segment(segment: &str) -> String {
    let mut encoded = String::new();
    for byte in segment.as_bytes() {
        let byte = *byte;
        let unreserved = byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')');
        if unreserved {
            encoded.push(byte as char);
        } else {
            encoded.push('%');
            encoded.push_str(&format!("{byte:02X}"));
        }
    }
    encoded
}

fn decode_path_segment(segment: &str) -> Result<String, RouteParseError> {
    fn decode(input: &str) -> Option<String> {
        let bytes = input.as_bytes();
        let mut output = Vec::with_capacity(bytes.len());
        let mut index = 0;
        while index < bytes.len() {
            if bytes[index] == b'%' {
                if index + 2 >= bytes.len() {
                    return None;
                }
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).ok()?;
                let value = u8::from_str_radix(hex, 16).ok()?;
                output.push(value);
                index += 3;
            } else {
                output.push(bytes[index]);
                index += 1;
            }
        }
        String::from_utf8(output).ok()
    }

    // Frappe keeps the original spelling when decodeURIComponent throws on a
    // malformed legacy URL. Mirror that leniency; well-formed routes still decode exactly.
    Ok(decode(segment).unwrap_or_else(|| segment.to_owned()))
}

fn encode_query_value(value: &str) -> String {
    encode_path_segment(value)
}

fn decode_query_value(value: &str) -> String {
    let value = value.replace('+', " ");
    decode_path_segment(&value).unwrap_or(value)
}

fn split_desk_path(path: &str) -> Result<(Vec<String>, Vec<(String, String)>), RouteParseError> {
    let original = path.trim();
    let without_hash = original.split('#').next().unwrap_or(original);
    let (path_only, query) = without_hash
        .split_once('?')
        .map(|(path, query)| (path, query))
        .unwrap_or((without_hash, ""));
    let trimmed = path_only.trim_matches('/');
    if trimmed.is_empty() || trimmed == "app" || trimmed == "desk" {
        return Ok((Vec::new(), parse_query(query)));
    }
    let mut segments = trimmed
        .split('/')
        .filter(|segment| !segment.is_empty())
        .map(decode_path_segment)
        .collect::<Result<Vec<_>, _>>()?;
    if segments.is_empty() {
        return Ok((segments, parse_query(query)));
    }
    if segments[0] == "app" || segments[0] == "desk" {
        segments.remove(0);
    } else {
        return Err(RouteParseError {
            path: path.to_owned(),
            reason: "path does not start with /app".to_owned(),
        });
    }
    Ok((segments, parse_query(query)))
}

fn parse_query(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let (key, value) = part.split_once('=').unwrap_or((part, ""));
            (decode_query_value(key), decode_query_value(value))
        })
        .collect()
}

fn query_value<'a>(query: &'a [(String, String)], keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|wanted| {
        query
            .iter()
            .find(|(key, _)| key == wanted)
            .map(|(_, value)| value.as_str())
    })
}

impl Route {
    pub(crate) fn canonicalize(self) -> Self {
        match self {
            Self::Page { ref page } => counter_page_screen(page).map(Self::Counter).unwrap_or(self),
            _ => self,
        }
    }

    pub(crate) fn list_report(doctype: String) -> Self {
        Self::ListReport { doctype, options: Vec::new() }
    }

    pub fn screen_id(&self) -> i32 {
        match self {
            Self::Home { .. } => 9,
            Self::Page { page } => counter_page_screen(page).unwrap_or(9),
            Self::List { .. } => 5,
            Self::Form { .. } | Self::NewForm { .. } => 6,
            Self::Tree { .. } => 7,
            Self::Report { .. } | Self::ListReport { .. } => 10,
            Self::Dashboard { .. } | Self::NamedDashboard { .. } => 11,
            Self::Kanban { .. } => 12,
            Self::Calendar { .. } => 13,
            Self::Print { .. } => 14,
            Self::Counter(screen) => *screen,
            Self::Login => 8,
        }
    }

    pub fn is_frappe_screen(screen_id: i32) -> bool {
        matches!(screen_id, 5..=14)
    }

    pub fn uses_shell(&self) -> bool {
        matches!(self.screen_id(), 0..=7 | 9..=14)
    }

    pub fn from_screen_id(screen_id: i32) -> Option<Self> {
        match screen_id {
            0..=4 => Some(Self::Counter(screen_id)),
            5 => Some(Self::List {
                doctype: String::new(),
            }),
            6 => Some(Self::Form {
                doctype: String::new(),
                name: String::new(),
            }),
            7 => Some(Self::Tree {
                doctype: String::new(),
            }),
            8 => Some(Self::Login),
            9 => Some(Self::Home {
                workspace: String::new(),
            }),
            10 => Some(Self::Report {
                name: String::new(),
            }),
            11 => Some(Self::Dashboard {
                doctype: String::new(),
            }),
            12 => Some(Self::Kanban {
                doctype: String::new(),
                board: String::new(),
            }),
            13 => Some(Self::Calendar {
                doctype: String::new(),
            }),
            14 => Some(Self::Print {
                doctype: String::new(),
                name: String::new(),
                format: String::new(),
            }),
            _ => None,
        }
    }

    /// The canonical `/app` spelling for Desk routes, including native pages.
    pub fn desk_path(&self) -> Option<String> {
        match self {
            Self::Home { workspace } if workspace.trim().is_empty() => Some("/app".to_owned()),
            Self::Home { workspace } => Some(format!(
                "/app/{}",
                encode_path_segment(&frappe_router_slug(workspace))
            )),
            Self::List { doctype } => Some(format!(
                "/app/{}",
                encode_path_segment(&frappe_router_slug(doctype))
            )),
            Self::ListReport { doctype, options } => {
                let mut path = format!("/app/{}/view/report", encode_path_segment(&frappe_router_slug(doctype)));
                for (index, (key, value)) in options.iter().enumerate() {
                    path.push(if index == 0 { '?' } else { '&' });
                    path.push_str(&encode_query_value(key));
                    path.push('=');
                    path.push_str(&encode_query_value(value));
                }
                Some(path)
            }
            Self::Form { doctype, name } if name.is_empty() => Some(format!(
                "/app/{}",
                encode_path_segment(&frappe_router_slug(doctype))
            )),
            Self::Form { doctype, name } => Some(format!(
                "/app/{}/{}",
                encode_path_segment(&frappe_router_slug(doctype)),
                encode_path_segment(name)
            )),
            Self::NewForm { doctype } => Some(format!(
                "/app/{}/new",
                encode_path_segment(&frappe_router_slug(doctype))
            )),
            Self::Tree { doctype } => Some(format!(
                "/app/{}/view/tree",
                encode_path_segment(&frappe_router_slug(doctype))
            )),
            Self::Report { name } => Some(format!(
                "/app/query-report/{}",
                encode_path_segment(name)
            )),
            Self::Dashboard { doctype } => Some(format!(
                "/app/{}/view/dashboard",
                encode_path_segment(&frappe_router_slug(doctype))
            )),
            Self::NamedDashboard { name } => Some(format!(
                "/app/dashboard-view/{}",
                encode_path_segment(name)
            )),
            Self::Kanban { doctype, board } if board.is_empty() => Some(format!(
                "/app/{}/view/kanban",
                encode_path_segment(&frappe_router_slug(doctype))
            )),
            Self::Kanban { doctype, board } => Some(format!(
                "/app/{}/view/kanban/{}",
                encode_path_segment(&frappe_router_slug(doctype)),
                encode_path_segment(board)
            )),
            Self::Calendar { doctype } => Some(format!(
                "/app/{}/view/calendar",
                encode_path_segment(&frappe_router_slug(doctype))
            )),
            Self::Print {
                doctype,
                name,
                format,
            } => {
                let mut path = format!(
                    "/app/print/{}/{}",
                    encode_path_segment(&frappe_router_slug(doctype)),
                    encode_path_segment(name)
                );
                if !format.trim().is_empty() {
                    path.push_str("?print-format=");
                    path.push_str(&encode_query_value(format));
                }
                Some(path)
            }
            Self::Page { page } => match counter_page_screen(page) {
                Some(screen) => Self::Counter(screen).desk_path(),
                None => Some(format!(
                    "/app/{}",
                    encode_path_segment(&frappe_router_slug(page))
                )),
            },
            Self::Counter(screen) => COUNTER_PAGE_PATHS
                .get(*screen as usize)
                .map(|page| format!("/app/{page}")),
            Self::Login => None,
        }
    }

    pub fn format(&self) -> String {
        self.desk_path().unwrap_or_else(|| "/app".to_owned())
    }

    /// Parse a Desk path using the same registry disambiguation as the web
    /// router: workspace first, then doctype, then page for a lone segment.
    pub fn parse_with_tables(path: &str, tables: &RouteTables) -> Result<Self, RouteParseError> {
        let path_only = path.trim().split(['?', '#']).next().unwrap_or_default();
        match path_only.trim_matches('/') {
            "khitmee_sales" => return Ok(Self::Counter(0)),
            "khitmee_transfer" => return Ok(Self::Counter(1)),
            _ => {}
        }
        let (mut segments, query) = split_desk_path(path)?;
        if segments.is_empty() {
            return Ok(Self::Home {
                workspace: String::new(),
            });
        }

        if let Some(screen) = counter_page_screen(&segments.join("/")) {
            return Ok(Self::Counter(screen));
        }

        if segments[0] == "query-report" && segments.len() >= 2 {
            return Ok(Self::Report {
                name: segments[1..].join("/"),
            });
        }

        if segments[0] == "dashboard-view" {
            if segments.len() >= 2 {
                return Ok(Self::NamedDashboard {
                    name: segments[1..].join("/"),
                });
            }
            return Ok(Self::List {
                doctype: "Dashboard".to_owned(),
            });
        }

        if segments[0] == "print" && segments.len() >= 3 {
            let doctype = tables.resolve_doctype(&segments[1].to_lowercase());
            return Ok(Self::Print {
                doctype,
                name: segments[2..].join("/"),
                format: query_value(&query, &["print-format", "format"])
                    .unwrap_or_default()
                    .to_owned(),
            });
        }

        // Frappe 16 prefixes Desk routes with the sidebar's module or workspace slug
        // (/app/geo/translation/new, /app/build/todo/...). When the first segment is not a
        // DocType but the second is, the first is that prefix.
        if segments.len() >= 2
            && !tables.knows_doctype(&segments[0].to_lowercase())
            && tables.knows_doctype(&segments[1].to_lowercase())
        {
            segments.remove(0);
        }
        let first_slug = segments[0].to_lowercase();
        if segments.len() >= 3
            && !tables.knows_doctype(&first_slug)
            && tables.shell_slugs.contains(&first_slug)
            && segments[1] == "dashboard-view"
        {
            return Ok(Self::NamedDashboard {
                name: segments[2..].join("/"),
            });
        }
        // Desk may prefix a tree or report-builder route with its sidebar shell.
        // A DocType slug in that position still opens a document.
        if let [_, doctype, view, mode] = segments.as_slice() {
            let doctype_slug = doctype.to_lowercase();
            if view == "view"
                && !tables.knows_doctype(&first_slug)
                && tables.shell_slugs.contains(&first_slug)
                && tables.knows_doctype(&doctype_slug)
            {
                let doctype = tables.resolve_doctype(&doctype_slug);
                match mode.to_ascii_lowercase().as_str() {
                    "tree" => return Ok(Self::Tree { doctype }),
                    "report" => return Ok(Self::ListReport { doctype, options: query }),
                    _ => {}
                }
            }
        }
        if segments.len() >= 3 && segments[1] == "view" {
            let doctype = tables.resolve_doctype(&first_slug);
            let view = segments[2].to_ascii_lowercase();
            return match view.as_str() {
                "list" => Ok(Self::List { doctype }),
                "report" => Ok(Self::ListReport { doctype, options: query }),
                "kanban" => Ok(Self::Kanban {
                    doctype,
                    board: if segments.len() > 3 {
                        segments[3..].join("/")
                    } else {
                        String::new()
                    },
                }),
                "calendar" => Ok(Self::Calendar { doctype }),
                "dashboard" => Ok(Self::Dashboard { doctype }),
                "tree" => Ok(Self::Tree { doctype }),
                _ => Err(RouteParseError {
                    path: path.to_owned(),
                    reason: format!("unsupported list view `{}`", segments[2]),
                }),
            };
        }

        if segments.len() == 2 && segments[1] == "new" {
            return Ok(Self::NewForm {
                doctype: tables.resolve_doctype(&first_slug),
            });
        }

        if segments.len() == 1 {
            if let Some(workspace) = tables.resolve_workspace(&first_slug) {
                return Ok(Self::Home { workspace });
            }
            if tables.knows_doctype(&first_slug) {
                return Ok(Self::List {
                    doctype: tables.resolve_doctype(&first_slug),
                });
            }
            if let Some(page) = tables.resolve_page(&first_slug) {
                return Ok(Self::Page { page });
            }
            return Ok(Self::List {
                doctype: tables.resolve_doctype(&first_slug),
            });
        }

        Ok(Self::Form {
            doctype: tables.resolve_doctype(&first_slug),
            name: segments[1..].join("/"),
        })
    }

    /// Parse without a boot registry. This is useful as a fallback before boot
    /// arrives; exact case/space recovery uses `parse_with_tables` once the
    /// registry is known, just like Desk.
    pub fn parse(path: &str) -> Result<Self, RouteParseError> {
        Self::parse_with_tables(path, &RouteTables::default())
    }

    pub fn page_title(&self) -> String {
        match self {
            Self::Home { workspace } if workspace.is_empty() => "Home".to_string(),
            Self::Home { workspace } => workspace.clone(),
            Self::List { doctype } => format!("{doctype} List"),
            Self::ListReport { doctype, .. } => format!("Report: {doctype}"),
            Self::Form { doctype, name } if name.is_empty() => doctype.clone(),
            Self::Form { doctype, name } => format!("{doctype} / {name}"),
            Self::NewForm { doctype } => format!("New {doctype}"),
            Self::Tree { doctype } => format!("{doctype} Tree"),
            Self::Report { name } => name.clone(),
            Self::Dashboard { doctype } => format!("{doctype} Dashboard"),
            Self::NamedDashboard { name } => {
                if name.to_ascii_lowercase().contains("dashboard") {
                    name.clone()
                } else {
                    format!("{name} Dashboard")
                }
            }
            Self::Kanban { doctype, board } if board.is_empty() => format!("{doctype} Kanban"),
            Self::Kanban { doctype, board } => format!("{doctype} / {board}"),
            Self::Calendar { doctype } => format!("{doctype} Calendar"),
            Self::Print { doctype, name, .. } if name.is_empty() => format!("Print {doctype}"),
            Self::Print { doctype, name, .. } => format!("Print {doctype} / {name}"),
            Self::Page { page } => page.clone(),
            Self::Counter(1) => "Stock Transfer".to_string(),
            Self::Counter(2) => "Sales Invoices".to_string(),
            Self::Counter(3) => "Invoice Detail".to_string(),
            Self::Counter(4) => "Item Search".to_string(),
            Self::Counter(_) => "Sales Counter".to_string(),
            Self::Login => "Login".to_string(),
        }
    }

    pub fn window_title(&self) -> String {
        format!("Khitmee ERPNext — {}", self.page_title())
    }

    pub fn breadcrumb(&self) -> String {
        match self {
            Self::List { doctype } => doctype.clone(),
            Self::Form { name, doctype } if name.is_empty() => doctype.clone(),
            Self::Form { name, .. } => name.clone(),
            Self::Dashboard { doctype } => format!("{doctype} / Dashboard"),
            Self::NamedDashboard { name } => format!("Dashboard / {name}"),
            Self::Tree { .. } | Self::Report { .. } | Self::ListReport { .. } => String::new(),
            Self::Kanban { board, .. } if !board.is_empty() => board.clone(),
            Self::Print { name, .. } if !name.is_empty() => format!("{name} / Print"),
            Self::Print { .. } => "Print".into(),
            _ => self.page_title(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ListViewState {
    pub search: String,
    pub filters: HashMap<String, String>,
    pub route_filters: Option<Vec<serde_json::Value>>,
    pub saved_filters: Option<Vec<serde_json::Value>>,
    pub layout_columns: Option<Vec<serde_json::Value>>,
    pub sort_field: String,
    pub sort_ascending: bool,
    pub page_size: usize,
    pub limit: usize,
    pub scroll_y: i32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum RouteViewState {
    #[default]
    None,
    List(ListViewState),
    Form { tab: usize },
    InvoiceList {
        filter: String,
        limit: usize,
        ascending: bool,
    },
    InvoiceDetail { name: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HistoryEntry {
    route: Route,
    view: RouteViewState,
    shell: Option<String>,
}

impl HistoryEntry {
    fn new(route: Route) -> Self {
        Self { route, view: RouteViewState::None, shell: None }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Router {
    history: Vec<HistoryEntry>,
    cursor: usize,
}

impl Router {
    pub fn new(initial: Route) -> Self {
        Self {
            history: vec![HistoryEntry::new(initial)],
            cursor: 0,
        }
    }

    pub fn current(&self) -> &Route {
        &self.history[self.cursor].route
    }

    pub(crate) fn current_view(&self) -> &RouteViewState {
        &self.history[self.cursor].view
    }

    pub(crate) fn snapshot_current(&mut self, view: RouteViewState) {
        self.history[self.cursor].view = view;
    }

    pub(crate) fn replace_current(&mut self, route: Route) {
        let entry = &mut self.history[self.cursor];
        entry.route = route;
        entry.view = RouteViewState::None;
    }

    pub fn navigate(&mut self, route: Route) -> &Route {
        self.navigate_in_shell(route, self.current_shell().map(str::to_owned))
    }

    pub(crate) fn current_shell(&self) -> Option<&str> {
        self.history[self.cursor].shell.as_deref()
    }

    pub(crate) fn navigate_in_shell(&mut self, route: Route, shell: Option<String>) -> &Route {
        if self.current() == &route && self.current_shell() == shell.as_deref() {
            return self.current();
        }
        self.history.truncate(self.cursor + 1);
        self.history.push(HistoryEntry { shell, ..HistoryEntry::new(route) });
        self.cursor += 1;
        self.current()
    }

    pub fn back(&mut self) -> Option<&Route> {
        if self.can_go_back() {
            self.cursor -= 1;
            Some(self.current())
        } else {
            None
        }
    }

    pub fn forward(&mut self) -> Option<&Route> {
        if self.can_go_forward() {
            self.cursor += 1;
            Some(self.current())
        } else {
            None
        }
    }

    pub fn can_go_back(&self) -> bool {
        self.cursor > 0
    }

    pub(crate) fn previous(&self) -> Option<&Route> {
        self.cursor.checked_sub(1).map(|index| &self.history[index].route)
    }

    pub(crate) fn previous_view(&self) -> Option<&RouteViewState> {
        self.cursor.checked_sub(1).map(|index| &self.history[index].view)
    }

    pub fn can_go_forward(&self) -> bool {
        self.cursor + 1 < self.history.len()
    }

    pub fn history(&self) -> impl ExactSizeIterator<Item = &Route> {
        self.history.iter().map(|entry| &entry.route)
    }

    #[cfg(test)]
    pub fn alt_arrow(&mut self, alt: bool, right: bool) -> Option<&Route> {
        if !alt {
            return None;
        }
        if right {
            self.forward()
        } else {
            self.back()
        }
    }
}

impl Default for Router {
    fn default() -> Self {
        Self::new(Route::Home {
            workspace: String::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{frappe_router_slug, ListViewState, Route, RouteTables, RouteViewState, Router};
    use std::collections::HashMap;

    fn list(doctype: &str) -> Route {
        Route::List {
            doctype: doctype.to_string(),
        }
    }

    #[test]
    fn frappe16_module_prefix_is_dropped_before_a_doctype_slug() {
        let mut tables = RouteTables::new();
        tables.insert_doctype("Translation");
        tables.insert_doctype("ToDo");
        assert_eq!(
            Route::parse_with_tables("/app/geo/translation/new", &tables).unwrap(),
            Route::NewForm { doctype: "Translation".into() }
        );
        assert_eq!(
            Route::parse_with_tables("/app/build/todo/view/calendar", &tables).unwrap(),
            Route::Calendar { doctype: "ToDo".into() }
        );
        // A real DocType first segment is untouched, even if the name looks like a slug.
        assert_eq!(
            Route::parse_with_tables("/app/todo/translation", &tables).unwrap(),
            Route::Form { doctype: "ToDo".into(), name: "translation".into() }
        );
    }

    #[test]
    fn tree_routes_use_the_doctype_slug_and_have_no_breadcrumb() {
        let mut tables = RouteTables::new();
        let doctypes = [
            ("Account", "account"),
            ("Warehouse", "warehouse"),
            ("Cost Center", "cost-center"),
            ("Item Group", "item-group"),
            ("Customer Group", "customer-group"),
            ("Territory", "territory"),
            ("Department", "department"),
            ("BOM", "bom"),
        ];
        tables.extend_from_boot(&serde_json::json!({
            "module_sidebars": {"Selling": {}, "Shift & Attendance": {}},
            "module_app": {"quality_management": "erpnext"},
        }));
        for (doctype, slug) in doctypes {
            tables.insert_doctype(doctype);
            let route = Route::Tree { doctype: doctype.into() };
            let path = format!("/app/{slug}/view/tree");
            assert_eq!(route.format(), path);
            assert_eq!(route.breadcrumb(), "");
            for input in [
                path,
                format!("/desk/selling/{slug}/view/tree"),
                format!("/desk/shift-and-attendance/{slug}/view/tree"),
                format!("/desk/quality-management/{slug}/view/tree"),
            ] {
                assert_eq!(Route::parse_with_tables(&input, &tables), Ok(route.clone()));
            }
        }

        tables.insert_doctype("Selling");
        assert_eq!(
            Route::parse_with_tables("/desk/selling/account/view/tree", &tables),
            Ok(Route::Form { doctype: "Selling".into(), name: "account/view/tree".into() })
        );
    }

    #[test]
    fn screen_ids_match_shell_contract() {
        assert_eq!(Route::Counter(0).screen_id(), 0);
        assert_eq!(Route::Counter(4).screen_id(), 4);
        assert_eq!(list("Sales Invoice").screen_id(), 5);
        assert_eq!(
            Route::Form {
                doctype: "Sales Invoice".into(),
                name: "SINV-0001".into()
            }
            .screen_id(),
            6
        );
        assert_eq!(
            Route::NewForm {
                doctype: "Item".into()
            }
            .screen_id(),
            6
        );
        assert_eq!(
            Route::Tree {
                doctype: "Account".into()
            }
            .screen_id(),
            7
        );
        assert_eq!(Route::Login.screen_id(), 8);
        assert_eq!(
            Route::Home {
                workspace: "Home".into()
            }
            .screen_id(),
            9
        );
        assert_eq!(
            Route::Report {
                name: "General Ledger".into()
            }
            .screen_id(),
            10
        );
        assert_eq!(
            Route::list_report("Sales Invoice".into())
            .screen_id(),
            10
        );
        assert_eq!(
            Route::Dashboard {
                doctype: "Sales Invoice".into()
            }
            .screen_id(),
            11
        );
        assert_eq!(
            Route::Kanban {
                doctype: "Task".into(),
                board: "Default".into()
            }
            .screen_id(),
            12
        );
        assert_eq!(
            Route::Calendar {
                doctype: "Sales Invoice".into()
            }
            .screen_id(),
            13
        );
        assert_eq!(
            Route::Print {
                doctype: "Sales Invoice".into(),
                name: "SINV-0001".into(),
                format: "Standard".into()
            }
            .screen_id(),
            14
        );
    }

    #[test]
    fn frappe_slug_matches_router_js() {
        assert_eq!(frappe_router_slug("Sales Invoice"), "sales-invoice");
        assert_eq!(frappe_router_slug("BOM"), "bom");
        assert_eq!(frappe_router_slug("Shift & Attendance"), "shift-&-attendance");
        assert_eq!(frappe_router_slug("POS Invoice"), "pos-invoice");
    }

    #[test]
    fn desk_paths_match_route_grammar_examples() {
        assert_eq!(
            Route::Home {
                workspace: String::new()
            }
            .format(),
            "/app"
        );
        assert_eq!(
            Route::Home {
                workspace: "Selling".into()
            }
            .format(),
            "/app/selling"
        );
        assert_eq!(list("Sales Invoice").format(), "/app/sales-invoice");
        assert_eq!(
            Route::list_report("Sales Invoice".into())
            .format(),
            "/app/sales-invoice/view/report"
        );
        assert_eq!(
            Route::Form {
                doctype: "Sales Invoice".into(),
                name: "ACC-SINV-2026-00001".into()
            }
            .format(),
            "/app/sales-invoice/ACC-SINV-2026-00001"
        );
        assert_eq!(
            Route::NewForm {
                doctype: "Sales Invoice".into()
            }
            .format(),
            "/app/sales-invoice/new"
        );
        assert_eq!(
            Route::Report {
                name: "General Ledger".into()
            }
            .format(),
            "/app/query-report/General%20Ledger"
        );
        assert_eq!(
            Route::Print {
                doctype: "Sales Invoice".into(),
                name: "ACC-SINV-2026-00001".into(),
                format: String::new(),
            }
            .format(),
            "/app/print/sales-invoice/ACC-SINV-2026-00001"
        );
        assert_eq!(
            Route::Page {
                page: "khitmee-sales".into()
            }
            .format(),
            "/app/khitmee-sales"
        );
    }

    #[test]
    fn parse_format_roundtrips_generated_desk_routes() {
        let doctypes = ["Sales Invoice", "Item", "POS Invoice", "Shift & Attendance"];
        let names = [
            "ACC-SINV-2026-00001",
            "name with spaces",
            "unicode-သေတ္တာ",
            "slash/inside/name",
        ];
        let mut routes = vec![
            Route::Home {
                workspace: String::new(),
            },
            Route::Home {
                workspace: "Selling".into(),
            },
            Route::Report {
                name: "General Ledger".into(),
            },
            Route::Page {
                page: "khitmee-sales".into(),
            },
        ];
        for doctype in doctypes {
            routes.push(Route::List {
                doctype: doctype.into(),
            });
            routes.push(Route::list_report(doctype.into()));
            routes.push(Route::NewForm {
                doctype: doctype.into(),
            });
            routes.push(Route::Tree {
                doctype: doctype.into(),
            });
            routes.push(Route::Dashboard {
                doctype: doctype.into(),
            });
            routes.push(Route::Kanban {
                doctype: doctype.into(),
                board: "Default Board".into(),
            });
            routes.push(Route::Calendar {
                doctype: doctype.into(),
            });
            for name in names {
                routes.push(Route::Form {
                    doctype: doctype.into(),
                    name: name.into(),
                });
                routes.push(Route::Print {
                    doctype: doctype.into(),
                    name: name.into(),
                    format: "Standard Print".into(),
                });
            }
        }
        let tables = RouteTables::from_routes(&routes);
        for route in routes {
            let formatted = route.format();
            let parsed = Route::parse_with_tables(&formatted, &tables)
                .unwrap_or_else(|error| panic!("failed to parse {formatted}: {error}"));
            assert_eq!(parsed, route.canonicalize(), "roundtrip failed for {formatted}");
        }
    }

    #[test]
    fn parse_uses_workspace_before_doctype_before_page_like_desk() {
        let mut tables = RouteTables::new();
        tables.insert_workspace("Sales");
        tables.insert_doctype("Sales");
        tables.insert_page("Sales");
        assert_eq!(
            Route::parse_with_tables("/app/sales", &tables),
            Ok(Route::Home {
                workspace: "Sales".into()
            })
        );
    }

    #[test]
    fn parse_rejects_non_desk_paths() {
        assert!(Route::parse("/setup-wizard").is_err());
    }

    #[test]
    fn resolves_unicode_workspace_slugs_case_insensitively() {
        let mut tables = RouteTables::new();
        tables.insert_workspace("Équipe Ventes");
        assert_eq!(
            Route::parse_with_tables("/app/%C3%89quipe-Ventes", &tables),
            Ok(Route::Home {
                workspace: "Équipe Ventes".into(),
            })
        );
    }

    #[test]
    fn navigate_pushes_history_and_truncates_forward_entries() {
        let mut router = Router::new(Route::Home {
            workspace: "Home".into(),
        });
        router.navigate(list("Sales Invoice"));
        router.navigate(list("Item"));
        assert_eq!(router.history().len(), 3);
        assert_eq!(router.back(), Some(&list("Sales Invoice")));
        assert_eq!(router.history().len(), 3);
        router.navigate(list("Customer"));
        assert_eq!(router.history().len(), 3);
        assert_eq!(router.current(), &list("Customer"));
        assert!(!router.can_go_forward());
    }

    #[test]
    fn duplicate_navigation_does_not_push_history() {
        let mut router = Router::new(Route::Home {
            workspace: "Home".into(),
        });
        router.navigate(list("Sales Invoice"));
        router.navigate(list("Sales Invoice"));
        assert_eq!(router.history().len(), 2);
    }

    #[test]
    fn back_and_forward_follow_browser_semantics() {
        let mut router = Router::new(Route::Home {
            workspace: "Home".into(),
        });
        assert_eq!(router.back(), None);
        router.navigate(list("Sales Invoice"));
        assert!(router.can_go_back());
        assert_eq!(
            router.back(),
            Some(&Route::Home {
                workspace: "Home".into()
            })
        );
        assert!(router.can_go_forward());
        assert_eq!(router.forward(), Some(&list("Sales Invoice")));
        assert_eq!(router.forward(), None);
    }

    #[test]
    fn alt_arrows_navigate_history() {
        let mut router = Router::new(Route::Home {
            workspace: "Home".into(),
        });
        router.navigate(list("Sales Invoice"));
        assert_eq!(router.alt_arrow(false, false), None);
        assert_eq!(
            router.alt_arrow(true, false),
            Some(&Route::Home {
                workspace: "Home".into()
            })
        );
        assert_eq!(router.alt_arrow(true, true), Some(&list("Sales Invoice")));
    }

    #[test]
    fn history_snapshots_are_per_visit_and_drop_with_forward_entries() {
        let list_route = list("Sales Invoice");
        let form = Route::Form { doctype: "Sales Invoice".into(), name: "SIN-1".into() };
        let list_view = RouteViewState::List(ListViewState {
            search: "SIN".into(),
            filters: HashMap::from([("customer".into(), "Example".into())]),
            route_filters: Some(vec![serde_json::json!(["Sales Invoice", "docstatus", "=", 1])]),
            saved_filters: None,
            layout_columns: None,
            sort_field: "posting_date".into(),
            sort_ascending: true,
            page_size: 100,
            limit: 200,
            scroll_y: -125,
        });
        let mut router = Router::new(list_route.clone());
        router.snapshot_current(list_view.clone());
        router.navigate(form.clone());
        router.snapshot_current(RouteViewState::Form { tab: 2 });
        router.navigate(list_route.clone());
        assert_eq!(router.current_view(), &RouteViewState::None);
        assert_eq!(router.back(), Some(&form));
        assert_eq!(router.current_view(), &RouteViewState::Form { tab: 2 });
        assert_eq!(router.back(), Some(&list_route));
        assert_eq!(router.current_view(), &list_view);
        router.navigate(list("Item"));
        assert_eq!(router.current_view(), &RouteViewState::None);
        assert_eq!(router.forward(), None);
    }

    #[test]
    fn titles_and_breadcrumbs_include_route_context() {
        let route = Route::Print {
            doctype: "Sales Invoice".into(),
            name: "SINV-0001".into(),
            format: "Standard".into(),
        };
        assert_eq!(
            route.window_title(),
            "Khitmee ERPNext — Print Sales Invoice / SINV-0001"
        );
        assert_eq!(
            route.breadcrumb(),
            "SINV-0001 / Print"
        );
    }

    #[test]
    fn dashboard_breadcrumb_keeps_the_doctype_as_a_separate_crumb() {
        let route = Route::Dashboard { doctype: "Stock Ledger Entry".into() };
        assert_eq!(route.breadcrumb(), "Stock Ledger Entry / Dashboard");
    }

    #[test]
    fn named_dashboard_routes_roundtrip_separately_from_doctype_dashboards() {
        let mut tables = RouteTables::new();
        tables.extend_from_boot(&serde_json::json!({
            "user": { "can_read": ["Item"] },
            "module_sidebars": { "Selling": {}, "Stock": {} },
        }));
        let named = Route::NamedDashboard {
            name: "Selling".into(),
        };
        assert_eq!(named.desk_path().as_deref(), Some("/app/dashboard-view/Selling"));
        assert_eq!(named.breadcrumb(), "Dashboard / Selling");
        assert_eq!(named.page_title(), "Selling Dashboard");
        assert_eq!(Route::parse_with_tables("/app/dashboard-view/Selling", &tables), Ok(named.clone()));
        assert_eq!(Route::parse_with_tables("/app/selling/dashboard-view/Selling", &tables), Ok(named));
        assert_eq!(
            Route::parse_with_tables("/app/dashboard-view", &tables),
            Ok(Route::List { doctype: "Dashboard".into() })
        );
        assert_eq!(
            Route::parse_with_tables("/app/item/view/dashboard", &tables),
            Ok(Route::Dashboard { doctype: "Item".into() })
        );
    }

    #[test]
    fn every_shell_screen_id_roundtrips() {
        for id in 5..=14 {
            let route = Route::from_screen_id(id).expect("known shell screen");
            assert_eq!(route.screen_id(), id);
        }
        assert!(Route::from_screen_id(5).unwrap().uses_shell());
        assert!(Route::from_screen_id(14).unwrap().uses_shell());
        assert!(Route::Counter(0).uses_shell());
        assert!(!Route::Login.uses_shell());
    }

    #[test]
    fn counter_paths_roundtrip_and_accept_website_aliases() {
        for (screen, page) in super::COUNTER_PAGE_PATHS.iter().enumerate() {
            let canonical = Route::Counter(screen as i32);
            let path = canonical.desk_path().unwrap();
            assert_eq!(Route::parse(&path), Ok(canonical.clone()));
            assert_eq!(Route::Page { page: (*page).to_owned() }.canonicalize(), canonical);
            assert!(canonical.uses_shell());
        }
        assert_eq!(Route::parse("/khitmee_sales"), Ok(Route::Counter(0)));
        assert_eq!(Route::parse("/khitmee_transfer"), Ok(Route::Counter(1)));
    }
}
