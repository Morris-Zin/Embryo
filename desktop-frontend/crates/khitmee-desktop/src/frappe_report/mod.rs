pub mod export;
pub mod format;
pub(crate) mod chart;
mod chart_selection;
mod dashboard_actions;
pub(crate) use chart_selection::{ChartSelection, CHART_TYPES};
pub(crate) use dashboard_actions::{DashboardItem, CARD_FUNCTIONS};
mod grouping;

use self::export::{default_export_dir, export_report_to_dir, ExportFormat, ExportOutcome};
use self::format::{
    format_cell_value, format_row_cell_value, format_summary_value, normalize_indicator, strip_html_tags,
    value_as_f64, value_to_text,
};
use chrono::{Local, Months, NaiveDate};
use grouping::GroupOptions;
use khitmee_erp::report::{
    BuilderAggregate, BuilderGroup, ReportBuilderRequest, ReportColumn, ReportFilterDef, ReportMetadata,
    ReportResult, ReportRow,
};
use khitmee_erp::ErpClient;
use serde_json::{json, Map, Value};
use std::cmp::Ordering;
use std::path::Path;

/// Active execution mode for the Frappe Report screen.
#[derive(Clone, Debug, PartialEq)]
pub enum ReportMode {
    QueryOrScript,
    ReportBuilder(ReportBuilderRequest),
}

/// Interactive state for a single dynamic filter control in the report filter bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilterState {
    pub def: ReportFilterDef,
    pub value: String,
    pub checked: bool,
    pub select_options: Vec<String>,
}

impl FilterState {
    pub fn from_def(def: ReportFilterDef) -> Self {
        let select_options = if def.fieldtype == "Select" {
            def.options
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
                .collect()
        } else {
            Vec::new()
        };
        let checked = def.fieldtype == "Check"
            && matches!(
                def.default_value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes"
            );
        let value = if def.fieldtype == "Check" {
            if checked { "1".to_owned() } else { String::new() }
        } else if def.fieldtype == "Date" {
            date_filter_default(&def.default_value, Local::now().date_naive())
        } else {
            def.default_value.clone()
        };
        Self {
            def,
            value,
            checked,
            select_options,
        }
    }
}

fn date_filter_default(default: &str, today: NaiveDate) -> String {
    if default == "frappe.datetime.get_today()" {
        return today.to_string();
    }
    let Some(offset) = default.strip_prefix("frappe.datetime.add_months(")
        .and_then(|value| value.strip_suffix(')'))
        .and_then(|value| value.parse::<i32>().ok())
    else {
        return default.to_owned();
    };
    let months = Months::new(offset.unsigned_abs());
    let date = if offset < 0 { today.checked_sub_months(months) } else { today.checked_add_months(months) };
    date.map(|value| value.to_string()).unwrap_or_default()
}

fn report_filter_doc(filters: &[FilterState]) -> Value {
    filters
        .iter()
        .map(|filter| {
            let value = if filter.def.fieldtype == "Check" {
                json!(if filter.checked { 1 } else { 0 })
            } else {
                json!(filter.value)
            };
            (filter.def.fieldname.clone(), value)
        })
        .collect::<Map<String, Value>>()
        .into()
}

fn report_filter_dependency_value(expression: &str, doc: &Value) -> bool {
    let expression = expression.trim().trim_start_matches("eval:").trim();
    !expression.is_empty()
        && crate::frappe_core::form::frappe_eval_condition_expression(expression, doc)
}

fn report_filter_visible(filter: &FilterState, doc: &Value) -> bool {
    !filter.def.hidden
        && (filter.def.depends_on.trim().is_empty()
            || report_filter_dependency_value(&filter.def.depends_on, doc))
}

fn report_filter_required(filter: &FilterState, doc: &Value) -> bool {
    if !filter.def.mandatory_depends_on.trim().is_empty() {
        return report_filter_dependency_value(&filter.def.mandatory_depends_on, doc);
    }
    filter.def.mandatory
}

fn required_filter_needs_value(filter: &FilterState, doc: &Value) -> bool {
    report_filter_required(filter, doc)
        && filter.def.fieldtype != "Check"
        && filter.value.trim().is_empty()
}

fn report_filter_env_overrides() -> Option<Map<String, Value>> {
    let raw = std::env::var("KHITMEE_REPORT_FILTERS").ok()?;
    serde_json::from_str::<Value>(&raw)
        .ok()?
        .as_object()
        .cloned()
}

fn multiselect_parts(value: &str) -> (Option<Vec<String>>, String) {
    let mut stream = serde_json::Deserializer::from_str(value).into_iter::<Vec<String>>();
    if value.trim_start().starts_with('[') {
        if let Some(Ok(selected)) = stream.next() {
            let rest = value[stream.byte_offset()..].trim_start_matches(|c: char| c == ',' || c.is_whitespace());
            return (Some(selected), rest.trim().to_owned());
        }
    }
    (None, value.rsplit(',').next().unwrap_or_default().trim().to_owned())
}

fn apply_report_filter_overrides(filters: &mut [FilterState], overrides: &Map<String, Value>) {
    for filter in filters.iter_mut() {
        let Some(raw) = overrides.get(&filter.def.fieldname) else {
            continue;
        };
        if filter.def.fieldtype == "Check" {
            let text = value_to_text(raw).trim().to_ascii_lowercase();
            filter.checked = raw.as_bool().unwrap_or(false)
                || matches!(text.as_str(), "1" | "true" | "yes");
            filter.value = if filter.checked { "1".to_owned() } else { String::new() };
        } else {
            filter.value = value_to_text(raw).trim().to_owned();
        }
    }
}

/// Plain Rust DTO mirroring `ReportFilterItem` in `ui/frappe_report.slint`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilterRowDto {
    pub fieldname: String,
    pub label: String,
    pub fieldtype: String,
    pub value: String,
    pub checked: bool,
    pub mandatory: bool,
    pub options_text: String,
    pub options: Vec<String>,
    pub selected_index: i32,
    pub link_picker: bool,
}

/// Plain Rust DTO mirroring `ReportSummaryCard` in `ui/frappe_report.slint`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SummaryCardDto {
    pub label: String,
    pub value_text: String,
    pub indicator: String,
}

/// Plain Rust DTO mirroring `ReportGridColumn` in `ui/frappe_report.slint`.
#[derive(Clone, Debug, PartialEq)]
pub struct GridColumnDto {
    pub fieldname: String,
    pub filter_value: String,
    pub label: String,
    pub numeric: bool,
    pub width_px: f32,
}

/// Plain Rust DTO mirroring `ReportGridRow` in `ui/frappe_report.slint`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GridRowDto {
    pub row_index: i32,
    pub indent: i32,
    pub is_total: bool,
    pub bold: bool,
}

/// Plain Rust DTO mirroring `ReportGridCell` in `ui/frappe_report.slint`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GridCellDto {
    pub row_index: i32,
    pub column_index: i32,
    pub text: String,
    pub numeric: bool,
    pub bold: bool,
    pub indent: i32,
    pub is_link: bool,
    pub link_doctype: String,
    pub link_name: String,
}

/// Plain Rust DTO mirroring `ReportTotalCell` in `ui/frappe_report.slint`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TotalCellDto {
    pub column_index: i32,
    pub text: String,
    pub numeric: bool,
}

/// Ready-to-bind projection of the active report for `FrappeReportView` / `FrappeReportPanel`.
#[derive(Clone, Debug, PartialEq)]
pub struct ProjectedReportView {
    pub report_name: String,
    pub report_type: String,
    pub meta_subtitle: String,
    pub is_loading: bool,
    pub error_message: String,
    pub status_message: String,
    pub skip_total_row: bool,
    pub sort_column_index: i32,
    pub sort_ascending: bool,
    pub filters: Vec<FilterRowDto>,
    pub summary_cards: Vec<SummaryCardDto>,
    pub columns: Vec<GridColumnDto>,
    pub row_count: usize,
    pub rows: Vec<GridRowDto>,
    pub cells: Vec<GridCellDto>,
    pub total_cells: Vec<TotalCellDto>,
}

/// In-memory state for the Frappe Report screen.
#[derive(Clone, Debug)]
pub struct ReportViewState {
    pub report_name: String,
    pub report_type: String,
    pub prepared_report: bool,
    pub grouped_filters: bool,
    pub ref_doctype: String,
    pub mode: ReportMode,
    pub filters: Vec<FilterState>,
    pub result: Option<ReportResult>,
    result_filters: Value,
    synchronous_prepared_result: bool,
    pub sort_column: Option<usize>,
    pub sort_ascending: bool,
    pub default_currency: String,
    pub builder_has_more: bool,
    pub is_loading: bool,
    pub error_message: Option<String>,
    pub status_message: Option<String>,
    pub available_reports: Vec<ReportMetadata>,
}

impl Default for ReportViewState {
    fn default() -> Self {
        Self {
            report_name: "Report".to_owned(),
            report_type: "Query Report".to_owned(),
            prepared_report: false,
            grouped_filters: false,
            ref_doctype: String::new(),
            mode: ReportMode::QueryOrScript,
            filters: Vec::new(),
            result: None,
            result_filters: Value::Null,
            synchronous_prepared_result: false,
            sort_column: None,
            sort_ascending: true,
            default_currency: "MMK".to_owned(),
            builder_has_more: false,
            is_loading: false,
            error_message: None,
            status_message: None,
            available_reports: Vec::new(),
        }
    }
}

/// Stateful controller coordinating Frappe Query Reports, Script Reports, and Report Builder.
#[derive(Clone, Debug)]
pub struct ReportController {
    state: ReportViewState,
    builder_metadata: Option<Value>,
    builder_group_options: GroupOptions,
    chart_selection: Option<ChartSelection>,
    builder_group_dirty: bool,
}

impl ReportController {
    /// Site/company default currency once the session's sysdefaults are loaded; the
    /// constructor value is only a fallback (the perf site's company currency is USD).
    fn effective_currency(&self) -> String {
        if crate::format::has_site_sysdefaults() {
            let site = crate::format::site_sysdefaults().default_currency;
            if !site.trim().is_empty() {
                return site;
            }
        }
        self.state.default_currency.clone()
    }

    pub fn new(default_currency: impl Into<String>) -> Self {
        Self {
            state: ReportViewState {
                default_currency: default_currency.into(),
                ..ReportViewState::default()
            },
            builder_metadata: None,
            builder_group_options: GroupOptions::default(),
            chart_selection: None,
            builder_group_dirty: false,
        }
    }

    pub fn state(&self) -> &ReportViewState {
        &self.state
    }

    pub(crate) fn chart_plot(&self) -> crate::ReportChartPlot {
        self.state.result.as_ref().and_then(|result| result.chart.as_ref())
            .filter(|chart| !chart.labels.is_empty() && !chart.datasets.is_empty())
            .map_or_else(Default::default, chart::project)
    }

    pub fn state_mut(&mut self) -> &mut ReportViewState {
        &mut self.state
    }

    /// Loads the catalog of available enabled Frappe reports into `state.available_reports`.
    pub fn load_available_reports(
        &mut self,
        client: &ErpClient,
        module: Option<&str>,
        ref_doctype: Option<&str>,
    ) -> Result<usize, String> {
        let reports = client
            .list_reports(module, ref_doctype, 200)
            .map_err(|err| err.to_string())?;
        let count = reports.len();
        self.state.available_reports = reports;
        Ok(count)
    }

    /// Applies `ReportMetadata` (name, type, ref_doctype, and dynamic filter definitions) to state.
    pub fn set_metadata(&mut self, meta: ReportMetadata) {
        self.builder_metadata = None;
        self.state.report_name = meta.name;
        self.state.report_type = if meta.report_type.is_empty() {
            "Query Report".to_owned()
        } else {
            meta.report_type
        };
        self.state.ref_doctype = meta.ref_doctype;
        self.state.prepared_report = meta.prepared_report;
        self.state.grouped_filters = meta.grouped_filters;
        self.state.mode = ReportMode::QueryOrScript;
        self.state.filters = meta
            .filters
            .into_iter()
            .map(FilterState::from_def)
            .collect();
        self.state.sort_column = None;
        self.state.sort_ascending = true;
        self.state.error_message = None;
        self.state.status_message = None;
    }

    pub(crate) fn begin_route_load(&mut self, name: String, builder: bool) {
        self.builder_metadata = None;
        self.builder_group_options = GroupOptions::default();
        self.chart_selection = None;
        self.builder_group_dirty = false;
        self.state = ReportViewState {
            report_name: name,
            report_type: if builder { "Report Builder" } else { "Query Report" }.into(),
            is_loading: true,
            default_currency: self.state.default_currency.clone(),
            available_reports: std::mem::take(&mut self.state.available_reports),
            ..ReportViewState::default()
        };
    }

    pub(crate) fn for_run(&self) -> Self {
        Self {
            builder_metadata: self.builder_metadata.clone(),
            builder_group_options: self.builder_group_options.clone(),
            chart_selection: None,
            builder_group_dirty: self.builder_group_dirty,
            state: ReportViewState {
                report_name: self.state.report_name.clone(),
                report_type: self.state.report_type.clone(),
                prepared_report: self.state.prepared_report,
                ref_doctype: self.state.ref_doctype.clone(),
                mode: self.state.mode.clone(),
                filters: self.state.filters.clone(),
                default_currency: self.state.default_currency.clone(),
                ..ReportViewState::default()
            },
        }
    }

    pub(crate) fn finish_run(&mut self, mut run: Self) {
        if let Some(mut result) = run.state.result.take() {
            if matches!(&run.state.mode, ReportMode::ReportBuilder(request) if request.start > 0) {
                if let Some(previous) = self.state.result.as_mut() {
                    result.rows.splice(..0, std::mem::take(&mut previous.rows));
                }
            }
            self.state.builder_has_more = run.state.builder_has_more;
            self.apply_report_result(result);
            self.state.result_filters = run.state.result_filters;
            self.state.synchronous_prepared_result = run.state.synchronous_prepared_result;
        }
        self.builder_group_dirty = run.builder_group_dirty;
        self.state.is_loading = false;
        self.state.error_message = run.state.error_message;
        self.state.status_message = run.state.status_message;
        if self.state.status_message.as_deref() == Some("Please set filters") {
            self.state.result = None;
        }
    }

    /// Loads report metadata + filters from Frappe and immediately runs the report if mandatory filters are present.
    pub fn open_query_report(
        &mut self,
        client: &ErpClient,
        report_name: &str,
    ) -> Result<(), String> {
        self.open_query_report_with_filters(client, report_name, &Map::new())
    }

    pub fn open_query_report_with_filters(
        &mut self,
        client: &ErpClient,
        report_name: &str,
        route_filters: &Map<String, Value>,
    ) -> Result<(), String> {
        self.load_query_report(client, report_name, route_filters, false)
    }

    pub(crate) fn open_query_report_from_chart(
        &mut self,
        client: &ErpClient,
        report_name: &str,
        route_filters: &Map<String, Value>,
    ) -> Result<(), String> {
        self.load_query_report(client, report_name, route_filters, true)
    }

    fn load_query_report(
        &mut self,
        client: &ErpClient,
        report_name: &str,
        route_filters: &Map<String, Value>,
        chart_source: bool,
    ) -> Result<(), String> {
        self.state.is_loading = true;
        self.state.error_message = None;
        self.state.status_message = None;

        match khitmee_erp::views::retry_when_busy(|| client.get_report_metadata(report_name)) {
            Ok(meta) => {
                self.set_metadata(meta);
            }
            Err(err) => {
                self.state.is_loading = false;
                let message = format!("Could not load report filters: {err}");
                self.state.error_message = Some(message.clone());
                return Err(message);
            }
        }

        let overrides = report_filter_env_overrides();
        if let Some(overrides) = &overrides {
            apply_report_filter_overrides(&mut self.state.filters, overrides);
        }

        let mut filters = route_filters.clone();
        if chart_source {
            for filter in &self.state.filters {
                let def = &filter.def;
                let has_saved_date = filters.get(&def.fieldname)
                    .is_some_and(|value| !value.is_null() && value.as_str() != Some(""));
                if matches!(def.fieldtype.as_str(), "Date" | "DateRange") && !def.default_value.is_empty()
                    && (def.mandatory || has_saved_date) {
                    filters.remove(&def.fieldname);
                }
            }
        }
        apply_report_filter_overrides(&mut self.state.filters, &filters);
        if self.wait_for_required_filters() {
            return Ok(());
        }
        if self.state.prepared_report && overrides.is_none() && route_filters.keys().all(|key| key == "include_dimensions" || key == "company") {
            self.state.is_loading = false;
            self.state.status_message = Some("This is a background report".into());
            return Ok(());
        }

        self.run_active_report(client, route_filters.get("ignore_prepared_report")
            .map_or(!chart_source, |value| crate::frappe_core::boot::frappe_boolish(Some(value))))
    }

    /// Configures Report Builder mode and executes the query via `frappe.desk.reportview.get`.
    pub fn open_report_builder(
        &mut self,
        client: &ErpClient,
        request: ReportBuilderRequest,
    ) -> Result<(), String> {
        self.configure_report_builder(request);
        self.run_active_report(client, false)
    }

    pub fn configure_report_builder(&mut self, request: ReportBuilderRequest) {
        self.state.report_name = request.title();
        self.state.report_type = "Report Builder".to_owned();
        self.state.ref_doctype = request.doctype.clone();
        self.state.mode = ReportMode::ReportBuilder(request);
        self.builder_group_dirty = false;
        self.state.filters.clear();
        self.state.result = None;
        self.state.sort_column = None;
        self.state.sort_ascending = true;
        self.state.error_message = None;
        self.state.status_message = None;
        self.builder_metadata = None;
    }

    pub fn set_builder_columns(&mut self, fields: Vec<String>, metadata: Value, bundle: &Value, settings: Option<&Value>) {
        if let ReportMode::ReportBuilder(request) = &mut self.state.mode {
            let settings = settings.unwrap_or(&Value::Null);
            request.fields = settings["fields"].as_array().map(|saved| saved.iter().filter_map(|row| {
                if row[1].as_str() == Some(&request.doctype) {
                    row[0].as_str().map(str::to_owned)
                } else {
                    None
                }
            }).collect::<Vec<_>>()).filter(|saved| !saved.is_empty()).unwrap_or(fields);
            let sort_field = metadata["sort_field"].as_str()
                .filter(|field| !field.is_empty()).unwrap_or("creation");
            let sort_order = if metadata["sort_order"].as_str()
                .is_some_and(|order| order.eq_ignore_ascii_case("asc"))
            {
                "asc"
            } else {
                "desc"
            };
            request.order_by = Some(settings["order_by"].as_str()
                .filter(|order| !order.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("`tab{}`.`{sort_field}` {sort_order}", request.doctype)));
            request.filters = settings["filters"].as_array().cloned().map(Value::Array).unwrap_or_else(|| {
                let list = crate::frappe_core::list::frappe_parse_list_js(&metadata);
                Value::Array(list.filters.into_iter().map(|(key, operator, value)| {
                    json!([request.doctype, key, operator, value])
                }).collect())
            });
            if let Some(rows) = request.filters.as_array_mut() {
                for row in rows.iter_mut().filter_map(Value::as_array_mut) {
                    let [_, key, operator, value] = row.as_mut_slice() else { continue };
                    if operator.as_str() == Some("=")
                        && value.is_number()
                        && crate::frappe_core::boot::frappe_fields(&metadata).iter().any(|field| {
                            field["fieldname"].as_str() == key.as_str() && field["fieldtype"] == "Check"
                        })
                    {
                        *value = Value::String(value_to_text(value));
                    }
                }
            }
            self.state.filters = crate::frappe_core::boot::frappe_filter_definition(&metadata)
                .into_iter()
                .map(|(fieldname, label, fieldtype)| {
                    let options = crate::frappe_core::boot::frappe_fields(&metadata)
                        .iter().find(|field| field["fieldname"].as_str() == Some(&fieldname))
                        .and_then(|field| field["options"].as_str()).unwrap_or_default().to_owned();
                    let default_value = request.filters.as_array().into_iter().flatten()
                        .find(|row| row[0] == request.doctype && row[1] == fieldname && row[2] == "=")
                        .map(|row| value_to_text(&row[3])).unwrap_or_default();
                    FilterState::from_def(ReportFilterDef {
                        wildcard_filter: matches!(fieldtype.as_str(), "Data" | "Small Text" | "Text"),
                        hidden: false,
                        link_search_filters: Vec::new(),
                        fieldname, label, fieldtype, options, default_value, mandatory: false,
                        depends_on: String::new(),
                        mandatory_depends_on: String::new(),
                    })
                }).collect();
            self.builder_group_options = GroupOptions::new(&request.doctype, &metadata, bundle);
            request.group_by = self.builder_group_options.saved(&request.doctype, &settings["group_by"]);
            self.builder_metadata = Some(metadata);
        }
    }

    pub(crate) fn apply_builder_group_url(&mut self, raw: &str) {
        let ReportMode::ReportBuilder(request) = &mut self.state.mode else { return };
        if raw.is_empty() {
            request.group_by = None;
            return;
        }
        let Ok((field, source, function)) = serde_json::from_str::<(String, Option<String>, String)>(raw) else { return };
        let settings = json!({"group_by": field, "aggregate_on": source, "aggregate_function": function});
        if let Some(group) = self.builder_group_options.saved(&request.doctype, &settings) {
            if request.group_by.as_ref() != Some(&group) {
                request.group_by = Some(group);
                self.builder_group_dirty = true;
            }
        }
    }

    pub(crate) fn builder_search_options(&self) -> Option<Vec<(String, String)>> {
        let ReportMode::ReportBuilder(request) = &self.state.mode else { return None };
        let mut options = request.filters.as_array().into_iter().flatten().filter_map(|row| {
            let [doctype, field, operator, value, ..] = row.as_array()?.as_slice() else { return None };
            let (doctype, field) = (doctype.as_str()?, field.as_str()?);
            let key = if doctype == request.doctype { field.to_owned() } else { format!("{doctype}.{field}") };
            let value = if operator == "=" {
                let text = value_to_text(value);
                if serde_json::from_str::<Vec<Value>>(&text).is_ok() {
                    json!(["=", text]).to_string()
                } else {
                    text
                }
            } else {
                json!([operator, value]).to_string()
            };
            Some((key, value))
        }).collect::<Vec<_>>();
        let grouping = request.group_by.as_ref().map_or_else(String::new, |group| {
            json!(grouping::setting_values(group)).to_string()
        });
        options.push(("_group_by".into(), grouping));
        Some(options)
    }

    pub(crate) fn save_builder_group(&mut self, client: &ErpClient) {
        let ReportMode::ReportBuilder(request) = &self.state.mode else { return };
        if !self.builder_group_dirty || client.username() == "Guest" { return; }
        let group = request.group_by.as_ref().map_or(Value::Null, |group| {
            let (field, source, function) = grouping::setting_values(group);
            json!({"group_by": field, "aggregate_on": source, "aggregate_function": function})
        });
        let save = || {
            let settings = client.get_user_settings(&request.doctype)?;
            let mut view = settings.get("Report").and_then(Value::as_object).cloned().unwrap_or_default();
            if view.get("group_by").unwrap_or(&Value::Null) != &group {
                view.insert("group_by".into(), group.clone());
                client.save_user_settings(&request.doctype, &Map::from_iter([
                    ("Report".to_owned(), Value::Object(view)),
                ]))?;
            }
            Ok(())
        };
        match khitmee_erp::views::retry_when_busy(save) {
            Ok(()) => self.builder_group_dirty = false,
            Err(error) => self.state.status_message = Some(format!("Could not save report grouping: {error}")),
        }
    }

    pub(crate) fn builder_group_is_dirty(&self) -> bool {
        self.builder_group_dirty
    }

    pub(crate) fn builder_page(&self) -> Option<(usize, bool, bool)> {
        let ReportMode::ReportBuilder(request) = &self.state.mode else { return None };
        let ascending = request.group_by.is_none()
            && request.order_by.as_deref().is_some_and(|order| order.ends_with(" asc"));
        Some((request.page_length, ascending, self.state.builder_has_more))
    }

    pub(crate) fn builder_sort_label(&self) -> String {
        let ReportMode::ReportBuilder(request) = &self.state.mode else { return String::new() };
        if request.group_by.is_some() {
            return self.state.result.as_ref().and_then(|result| result.columns.iter()
                .find(|column| column.fieldname == "_aggregate_column"))
                .map_or_else(|| "Aggregate".into(), |column| column.label.clone());
        }
        let field = request.order_by.as_deref().and_then(|order| order.rsplit_once(' ').map(|(field, _)| field))
            .unwrap_or("creation").rsplit('.').next().unwrap_or("creation").trim_matches('`');
        match field {
            "creation" => "Created On".into(),
            "modified" => "Updated On".into(),
            "name" => "ID".into(),
            field => self.builder_metadata.as_ref().and_then(|meta| {
                crate::frappe_core::boot::frappe_fields(meta).iter().find(|df| df["fieldname"] == field)
                    .and_then(|df| df["label"].as_str())
            }).unwrap_or(field).to_owned(),
        }
    }

    pub(crate) fn builder_filter_count(&self) -> usize {
        match &self.state.mode {
            ReportMode::ReportBuilder(request) => request.filters.as_array().map_or(0, Vec::len),
            ReportMode::QueryOrScript => 0,
        }
    }

    pub(crate) fn builder_group_controls(&self) -> crate::ReportGroupingControls {
        let ReportMode::ReportBuilder(request) = &self.state.mode else { return Default::default() };
        let options = &self.builder_group_options;
        let fields = GroupOptions::labels(&options.fields, &request.doctype);
        let numbers = GroupOptions::labels(&options.numbers, &request.doctype);
        let (field, function, number) = request.group_by.as_ref().map_or((-1, 0, -1), |group| {
            let field = options.fields.iter().position(|option| option.field == group.field)
                .map_or(-1, |index| index as i32);
            let (function, source) = match &group.aggregate {
                BuilderAggregate::Count => (0, None),
                BuilderAggregate::Sum(field) => (1, Some(field)),
                BuilderAggregate::Average(field) => (2, Some(field)),
            };
            let number = options.numbers.iter().position(|option| Some(&option.field) == source)
                .map_or(-1, |index| index as i32);
            (field, function, number)
        });
        crate::ReportGroupingControls {
            fields: crate::frappe_core::state::slint_model(fields.into_iter().map(Into::into).collect()),
            numbers: crate::frappe_core::state::slint_model(numbers.into_iter().map(Into::into).collect()),
            field, function, number,
        }
    }

    pub(crate) fn set_builder_group(&mut self, field: i32, function: i32, number: i32) -> bool {
        let ReportMode::ReportBuilder(request) = &mut self.state.mode else { return false };
        let mut group = None;
        if let Some(option) = self.builder_group_options.fields.get(field as usize) {
            let field = option.field.clone();
            let aggregate = match function {
                0 => BuilderAggregate::Count,
                1 | 2 => {
                    let Some(source) = self.builder_group_options.numbers.get(number as usize) else { return false };
                    if source.field.doctype != request.doctype && source.field.doctype != field.doctype {
                        self.state.error_message = Some("Parent-to-child or child-to-different-child grouping is not allowed.".into());
                        return false;
                    }
                    if function == 1 { BuilderAggregate::Sum(source.field.clone()) }
                    else { BuilderAggregate::Average(source.field.clone()) }
                }
                _ => return false,
            };
            group = Some(BuilderGroup { field, aggregate });
        }
        if request.group_by == group {
            return false;
        }
        request.group_by = group;
        self.builder_group_dirty = true;
        request.start = 0;
        self.state.sort_column = None;
        true
    }

    pub(crate) fn prepare_builder_page(&mut self, size: usize) -> bool {
        let ReportMode::ReportBuilder(request) = &mut self.state.mode else { return false };
        if size > 0 {
            if size == request.page_length {
                return false;
            }
            request.page_length = size;
        } else {
            if request.group_by.is_some() { return false; }
            let Some(order) = request.order_by.as_mut() else { return false };
            let (field, direction) = order.rsplit_once(' ').unwrap_or((order, "desc"));
            *order = format!("{field} {}", if direction.eq_ignore_ascii_case("desc") { "asc" } else { "desc" });
            self.state.sort_column = None;
        }
        true
    }

    pub(crate) fn for_builder_next_page(&self) -> Option<Self> {
        if self.state.is_loading || !self.state.builder_has_more {
            return None;
        }
        let mut run = self.for_run();
        let ReportMode::ReportBuilder(request) = &mut run.state.mode else { return None };
        request.start = self.state.result.as_ref()?.rows.len();
        Some(run)
    }

    fn update_builder_filter(&mut self, fieldname: &str) {
        let ReportMode::ReportBuilder(request) = &mut self.state.mode else { return };
        let Some(filter) = self.state.filters.iter().find(|filter| filter.def.fieldname == fieldname) else { return };
        let Some(rows) = request.filters.as_array_mut() else { return };
        rows.retain(|row| row[0] != request.doctype || row[1] != fieldname);
        let value = filter.value.trim();
        if !value.is_empty() {
            let (operator, value) = if filter.def.wildcard_filter {
                ("like", json!(format!("%{value}%")))
            } else if filter.def.fieldtype == "Check" {
                ("=", json!(if filter.checked { "1" } else { "0" }))
            } else {
                ("=", json!(value))
            };
            rows.push(json!([request.doctype, fieldname, operator, value]));
        }
    }

    /// Updates a text/date/link/select filter value by `fieldname`.
    pub fn set_filter_value(&mut self, fieldname: &str, value: impl Into<String>) {
        let value = value.into();
        if let ReportMode::ReportBuilder(request) = &mut self.state.mode {
            let child_filter = builder_child_filter_key(request, fieldname);
            if child_filter.is_some() || (!self.state.filters.iter().any(|filter| filter.def.fieldname == fieldname)
                && request.fields.iter().any(|field| field == fieldname))
            {
                let (doctype, field) = child_filter.unwrap_or((&request.doctype, fieldname));
                if let Some(rows) = request.filters.as_array_mut() {
                    rows.retain(|row| row[0] != doctype || row[1] != field);
                    if !value.trim().is_empty() {
                        rows.push(json!([doctype, field, "like", format!("%{}%", value.trim())]));
                    }
                }
                return;
            }
        }
        if let Some(filter) = self
            .state
            .filters
            .iter_mut()
            .find(|f| f.def.fieldname == fieldname)
        {
            filter.value = value;
        }
        self.update_builder_filter(fieldname);
    }

    /// Toggles a `Check` filter by `fieldname`.
    pub fn toggle_filter_check(&mut self, fieldname: &str, checked: bool) {
        if let Some(filter) = self
            .state
            .filters
            .iter_mut()
            .find(|f| f.def.fieldname == fieldname)
        {
            filter.checked = checked;
            filter.value = if checked { "1".to_owned() } else { String::new() };
        }
        self.update_builder_filter(fieldname);
    }

    /// Cycles a `Select` filter to its next defined option, returning the newly selected value.
    pub fn cycle_select_filter(&mut self, fieldname: &str) -> Option<String> {
        let filter = self
            .state
            .filters
            .iter_mut()
            .find(|f| f.def.fieldname == fieldname)?;
        if filter.select_options.is_empty() {
            return None;
        }
        let next_idx = filter
            .select_options
            .iter()
            .position(|opt| opt == &filter.value)
            .map(|i| (i + 1) % filter.select_options.len())
            .unwrap_or(0);
        let next_val = filter.select_options[next_idx].clone();
        filter.value = next_val.clone();
        Some(next_val)
    }

    /// Resets all dynamic filters back to empty / unchecked.
    pub fn clear_filters(&mut self) {
        if let ReportMode::ReportBuilder(request) = &mut self.state.mode {
            request.filters = json!([]);
        }
        for filter in &mut self.state.filters {
            filter.value.clear();
            filter.checked = false;
        }
        self.state.error_message = None;
        self.state.status_message = Some("Filters cleared.".to_owned());
    }

    /// Returns labels of mandatory filters that currently have no value.
    pub fn missing_mandatory_filters(&self) -> Vec<String> {
        let doc = report_filter_doc(&self.state.filters);
        self.state
            .filters
            .iter()
            .filter(|f| required_filter_needs_value(f, &doc))
            .map(|f| f.def.label.clone())
            .collect()
    }

    /// Serializes active non-empty filter states into the JSON object expected by `frappe.desk.query_report.run`.
    pub fn filters_json(&self) -> Value {
        let mut map = Map::new();
        for filter in &self.state.filters {
            if filter.def.fieldtype == "Check" {
                map.insert(filter.def.fieldname.clone(), json!(if filter.checked { 1 } else { 0 }));
            } else if matches!(filter.def.fieldtype.as_str(), "MultiSelect" | "MultiSelectList") {
                let values = serde_json::from_str::<Vec<String>>(&filter.value).unwrap_or_else(|_| {
                    filter.value.split(',').map(str::trim).filter(|value| !value.is_empty()).map(str::to_owned).collect()
                });
                if !values.is_empty() {
                    map.insert(filter.def.fieldname.clone(), json!(values));
                }
            } else if !filter.value.trim().is_empty() {
                map.insert(
                    filter.def.fieldname.clone(),
                    Value::String(filter.value.trim().to_owned()),
                );
            }
        }
        Value::Object(map)
    }

    /// Executes the currently configured report (Query/Script or Report Builder) against ERPNext.
    pub fn run_active_report(
        &mut self,
        client: &ErpClient,
        ignore_prepared_report: bool,
    ) -> Result<(), String> {
        if self.wait_for_required_filters() {
            return Ok(());
        }

        self.state.is_loading = true;
        self.state.error_message = None;
        self.state.status_message = None;

        let outcome = match &self.state.mode {
            ReportMode::QueryOrScript => {
                let filters = self.filters_json();
                client.run_query_report(&self.state.report_name, &filters, ignore_prepared_report)
            }
            ReportMode::ReportBuilder(req) => client.run_report_builder(req),
        };

        self.state.is_loading = false;
        match outcome {
            Ok(result) => {
                if let ReportMode::ReportBuilder(request) = &self.state.mode {
                    self.state.builder_has_more = result.rows.len() >= request.page_length;
                }
                self.apply_report_result(result);
                self.state.synchronous_prepared_result = self.state.prepared_report
                    && ignore_prepared_report && matches!(self.state.mode, ReportMode::QueryOrScript);
                Ok(())
            }
            Err(err) => {
                let msg = format!("Failed to run report: {err}");
                self.state.error_message = Some(msg.clone());
                Err(msg)
            }
        }
    }

    pub(crate) fn wait_for_required_filters(&mut self) -> bool {
        if self.missing_mandatory_filters().is_empty() {
            return false;
        }
        self.state.is_loading = false;
        self.state.error_message = None;
        self.state.status_message = Some("Please set filters".into());
        true
    }

    /// Stores a `ReportResult` directly in state (re-applying active sort if any).
    pub fn apply_report_result(&mut self, mut result: ReportResult) {
        if result.chart.is_none() {
            result.chart = self.chart_selection.as_ref().and_then(|selection| selection.chart(&result));
        }
        if let ReportMode::ReportBuilder(request) = &self.state.mode {
            if let Some(group) = &request.group_by {
                self.builder_group_options.apply_columns(group, &mut result.columns);
            } else {
                apply_builder_metadata(&mut result, self.builder_metadata.as_ref());
            }
        }
        self.state.report_name = result.report_name.clone();
        self.state.status_message = result.message.clone();
        self.state.error_message = None;
        self.state.result_filters = self.filters_json();
        self.state.synchronous_prepared_result = false;
        self.state.result = Some(result);
        if let Some(col_idx) = self.state.sort_column {
            self.sort_rows_in_place(col_idx, self.state.sort_ascending);
        }
    }

    /// Toggles sorting on `column_index` (ascending -> descending -> ascending) while keeping total rows pinned.
    pub fn toggle_sort(&mut self, column_index: usize) {
        if self.state.sort_column == Some(column_index) {
            self.state.sort_ascending = !self.state.sort_ascending;
        } else {
            self.state.sort_column = Some(column_index);
            self.state.sort_ascending = true;
        }
        let asc = self.state.sort_ascending;
        self.sort_rows_in_place(column_index, asc);
    }

    fn sort_rows_in_place(&mut self, column_index: usize, ascending: bool) {
        let Some(result) = self.state.result.as_mut() else {
            return;
        };
        let Some(col) = result.columns.get(column_index) else {
            return;
        };
        let numeric = col.is_numeric();

        let (mut totals, mut data): (Vec<ReportRow>, Vec<ReportRow>) =
            result.rows.drain(..).partition(|r| r.is_total_row);

        data.sort_by(|a, b| {
            let va = a.values.get(column_index);
            let vb = b.values.get(column_index);
            let ord = if numeric {
                let na = va.and_then(value_as_f64).unwrap_or(f64::NEG_INFINITY);
                let nb = vb.and_then(value_as_f64).unwrap_or(f64::NEG_INFINITY);
                na.partial_cmp(&nb).unwrap_or(Ordering::Equal)
            } else {
                let sa = va
                    .map(|v| strip_html_tags(&value_to_text(v)).to_ascii_lowercase())
                    .unwrap_or_default();
                let sb = vb
                    .map(|v| strip_html_tags(&value_to_text(v)).to_ascii_lowercase())
                    .unwrap_or_default();
                sa.cmp(&sb)
            };
            if ascending { ord } else { ord.reverse() }
        });

        data.append(&mut totals);
        result.rows = data;
    }

    /// Exports the currently loaded report to disk as CSV or Excel-compatible TSV.
    pub fn export_current(
        &mut self,
        format: ExportFormat,
        target_dir: Option<&Path>,
    ) -> Result<ExportOutcome, String> {
        let Some(result) = self.state.result.as_ref() else {
            let msg = "No report data loaded to export.".to_owned();
            self.state.error_message = Some(msg.clone());
            return Err(msg);
        };
        let dir = target_dir
            .map(Path::to_path_buf)
            .unwrap_or_else(default_export_dir);
        match export_report_to_dir(result, &dir, format) {
            Ok(outcome) => {
                self.state.error_message = None;
                self.state.status_message = Some(format!(
                    "Saved to {} ({} rows, {})",
                    outcome.path.display(),
                    outcome.rows_written,
                    outcome.format.display_name()
                ));
                Ok(outcome)
            }
            Err(err) => {
                let msg = format!("Export failed: {err}");
                self.state.error_message = Some(msg.clone());
                Err(msg)
            }
        }
    }

    pub fn project_filters(&self) -> Vec<FilterRowDto> {
        let doc = report_filter_doc(&self.state.filters);
        self.state
            .filters
            .iter()
            .filter(|f| report_filter_visible(f, &doc))
            .map(|f| FilterRowDto {
                fieldname: f.def.fieldname.clone(),
                label: f.def.label.clone(),
                fieldtype: f.def.fieldtype.clone(),
                value: f.value.clone(),
                checked: f.checked,
                mandatory: report_filter_required(f, &doc),
                options: f.select_options.clone(),
                selected_index: f
                    .select_options
                    .iter()
                    .position(|value| value == &f.value)
                    .map_or(-1, |i| i as i32),
                link_picker: matches!(
                    f.def.fieldtype.as_str(),
                    "Link" | "Dynamic Link" | "MultiSelectList"
                ) && !f.def.options.is_empty(),
                options_text: if f.def.fieldtype == "Link" && !f.def.options.is_empty() {
                    format!("Select {}", f.def.options)
                } else if !f.select_options.is_empty() {
                    f.select_options.join(" / ")
                } else {
                    String::new()
                },
            })
            .collect()
    }

    pub(crate) fn filter_link_search(&self, fieldname: &str) -> Option<(String, String, Option<Value>)> {
        let filter = self.state.filters.iter().find(|filter| filter.def.fieldname == fieldname)?;
        let options = filter.def.options.as_str();
        let controller = self.state.filters.iter().find(|dependency| dependency.def.fieldname == options);
        let target = match filter.def.fieldtype.as_str() {
            "Dynamic Link" => controller?.value.trim(),
            "Link" | "MultiSelectList" => controller.map_or(options, |dependency| dependency.value.trim()),
            _ => return None,
        };
        if target.is_empty() {
            return None;
        }
        let query = if filter.def.fieldtype == "MultiSelectList" {
            multiselect_parts(&filter.value).1
        } else {
            filter.value.clone()
        };
        let filters: Map<String, Value> = filter.def.link_search_filters.iter().filter_map(|condition| {
            let dependency = self.state.filters.iter()
                .find(|candidate| candidate.def.fieldname == condition.source)?;
            let value = dependency.value.trim();
            if value.is_empty() && condition.omit_if_empty {
                return None;
            }
            Some((condition.field.clone(), json!(value)))
        }).collect();
        let filters = (!filters.is_empty()).then_some(Value::Object(filters));
        Some((target.to_owned(), query.trim().to_owned(), filters))
    }

    pub(crate) fn choose_filter_link(&mut self, fieldname: &str, selected: &str) {
        let Some(filter) = self.state.filters.iter().find(|filter| filter.def.fieldname == fieldname) else { return };
        let value = if filter.def.fieldtype == "MultiSelectList" {
            if let (Some(mut values), _) = multiselect_parts(&filter.value) {
                values.retain(|value| value != selected);
                values.push(selected.to_owned());
                serde_json::to_string(&values).unwrap_or_default()
            } else {
                let mut values = filter.value.split(',').map(str::trim).collect::<Vec<_>>();
                values.pop();
                values.retain(|value| !value.is_empty() && *value != selected);
                values.push(selected);
                values.join(", ")
            }
        } else {
            selected.to_owned()
        };
        self.set_filter_value(fieldname, value);
    }

    #[cfg(test)]
    pub fn project_view(&self) -> ProjectedReportView {
        self.project_view_window(0, usize::MAX)
    }

    pub fn project_view_window(&self, first: usize, size: usize) -> ProjectedReportView {
        let filters = self.project_filters();

        let Some(result) = self.state.result.as_ref() else {
            return ProjectedReportView {
                report_name: self.state.report_name.clone(),
                report_type: self.state.report_type.clone(),
                meta_subtitle: String::new(),
                is_loading: self.state.is_loading,
                error_message: self.state.error_message.clone().unwrap_or_default(),
                status_message: self.state.status_message.clone().unwrap_or_default(),
                skip_total_row: false,
                sort_column_index: self.state.sort_column.map(|i| i as i32).unwrap_or(-1),
                sort_ascending: self.state.sort_ascending,
                filters,
                summary_cards: Vec::new(),
                columns: Vec::new(),
                row_count: 0,
                rows: Vec::new(),
                cells: Vec::new(),
                total_cells: Vec::new(),
            };
        };

        let currency = self.effective_currency();
        let summary_cards: Vec<SummaryCardDto> = result
            .report_summary
            .iter()
            .map(|item| SummaryCardDto {
                label: item.label.clone(),
                value_text: format_summary_value(item, &currency),
                indicator: normalize_indicator(&item.indicator).to_owned(),
            })
            .collect();

        let columns: Vec<GridColumnDto> = result
            .columns
            .iter()
            .map(|col| GridColumnDto {
                fieldname: col.fieldname.clone(),
                filter_value: self.builder_filter_value(&col.fieldname),
                label: col.label.clone(),
                numeric: col.is_numeric(),
                width_px: col.width,
            })
            .collect();

        let row_count = self.body_row_count();
        let (body_rows, cells) = self.project_body_window(first, size);
        let explicit_total_row = result.rows.iter().rev().find(|row| row.is_total_row);

        let total_cells = if result.skip_total_row {
            Vec::new()
        } else if let Some(total_row) = explicit_total_row {
            project_explicit_total_row(total_row, &result.columns, &currency)
        } else if result.add_total_row && !result.rows.is_empty() {
            compute_sticky_totals(&result.rows, &result.columns, &currency)
        } else {
            Vec::new()
        };

        let meta_subtitle = match result.execution_time {
            Some(secs) => format!("{} rows · {:.2}s", row_count, secs),
            None => format!("{row_count} rows"),
        };

        ProjectedReportView {
            report_name: self.state.report_name.clone(),
            report_type: self.state.report_type.clone(),
            meta_subtitle,
            is_loading: self.state.is_loading,
            error_message: self.state.error_message.clone().unwrap_or_default(),
            status_message: self.state.status_message.clone().unwrap_or_default(),
            skip_total_row: result.skip_total_row,
            sort_column_index: self.state.sort_column.map(|i| i as i32).unwrap_or(-1),
            sort_ascending: self.state.sort_ascending,
            filters,
            summary_cards,
            columns,
            row_count,
            rows: body_rows,
            cells,
            total_cells,
        }
    }

    fn builder_filter_value(&self, field: &str) -> String {
        let ReportMode::ReportBuilder(request) = &self.state.mode else { return String::new() };
        let (doctype, field) = builder_child_filter_key(request, field).unwrap_or((&request.doctype, field));
        request.filters.as_array().into_iter().flatten()
            .find(|row| row[0] == doctype && row[1] == field)
            .map(|row| {
                let value = value_to_text(&row[3]);
                if row[2] == "like" { value.trim_matches('%').to_owned() } else { value }
            }).unwrap_or_default()
    }
    pub fn body_row_count(&self) -> usize {
        self.state.result.as_ref().map_or(0, |result| {
            if result.skip_total_row {
                result.rows.len()
            } else {
                result.rows.iter().filter(|row| !row.is_total_row).count()
            }
        })
    }

    pub fn project_body_window(&self, first: usize, size: usize) -> (Vec<GridRowDto>, Vec<GridCellDto>) {
        let Some(result) = self.state.result.as_ref() else { return (Vec::new(), Vec::new()) };
        let first = first.min(self.body_row_count().saturating_sub(size));
        let currency = self.effective_currency();
        let mut body_rows = Vec::new();
        let mut cells = Vec::new();
        for (index, row) in result.rows.iter().filter(|row| result.skip_total_row || !row.is_total_row)
            .enumerate().skip(first).take(size)
        {
            let row_index = index as i32;
            body_rows.push(GridRowDto {
                row_index,
                indent: row.indent as i32,
                is_total: row.is_total_row,
                bold: row.bold,
            });
            for (col_idx, col) in result.columns.iter().enumerate() {
                let raw_val = row.values.get(col_idx).unwrap_or(&Value::Null);
                let text = format_row_cell_value(raw_val, col, &row.values, &result.columns, &currency);
                let is_link = col.fieldtype == "Link" && !col.options.is_empty() && !text.is_empty();
                let link_name = if is_link { text.clone() } else { String::new() };
                cells.push(GridCellDto {
                    row_index,
                    column_index: col_idx as i32,
                    text,
                    numeric: col.is_numeric(),
                    bold: row.bold,
                    indent: if col_idx == 0 { row.indent as i32 } else { 0 },
                    is_link,
                    link_doctype: if is_link { col.options.clone() } else { String::new() },
                    link_name,
                });
            }
        }
        (body_rows, cells)
    }

}

fn builder_fieldname(column: &ReportColumn) -> &str {
    column.fieldname.rsplit('.').next().unwrap_or_default().trim_matches('`')
}

fn apply_builder_metadata(result: &mut ReportResult, metadata: Option<&Value>) {
    // Desk uses docstatus as an input to its indicator, rather than displaying its numeric value.
    if let Some(index) = result.columns.iter().position(|column| builder_fieldname(column) == "docstatus") {
        result.columns.remove(index);
        for row in &mut result.rows {
            if index < row.values.len() {
                row.values.remove(index);
            }
        }
    }
    let fields = metadata.and_then(|meta| meta["fields"].as_array());
    for column in &mut result.columns {
        let key = builder_fieldname(column);
        if key == "name" {
            column.label = "ID".into();
        } else if let Some(field) = fields.and_then(|fields| {
            fields.iter().find(|field| field["fieldname"].as_str() == Some(key))
        }) {
            if let Some(label) = field["label"].as_str() {
                column.label = label.to_owned();
            }
            if let Some(fieldtype) = field["fieldtype"].as_str() {
                column.fieldtype = fieldtype.to_owned();
            }
            if let Some(options) = field["options"].as_str() {
                column.options = options.to_owned();
            }
        }
    }
}

fn builder_child_filter_key<'a>(request: &ReportBuilderRequest, column: &'a str) -> Option<(&'a str, &'a str)> {
    let group = request.group_by.as_ref()?;
    let (doctype, field) = column.split_once(':')?;
    (group.field.doctype == doctype && group.field.fieldname == field).then_some((doctype, field))
}

fn project_explicit_total_row(
    row: &ReportRow,
    columns: &[ReportColumn],
    default_currency: &str,
) -> Vec<TotalCellDto> {
    columns
        .iter()
        .enumerate()
        .map(|(col_idx, col)| {
            let raw_val = row.values.get(col_idx).unwrap_or(&Value::Null);
            let mut text = format_row_cell_value(raw_val, col, &row.values, columns, default_currency);
            if col_idx == 0 && text.trim().is_empty() {
                text = "Total".to_owned();
            }
            TotalCellDto {
                column_index: col_idx as i32,
                text,
                numeric: col.is_numeric(),
            }
        })
        .collect()
}

fn compute_sticky_totals(
    rows: &[ReportRow],
    columns: &[ReportColumn],
    default_currency: &str,
) -> Vec<TotalCellDto> {
    columns
        .iter()
        .enumerate()
        .map(|(col_idx, col)| {
            if col_idx == 0 && !col.is_numeric() {
                return TotalCellDto {
                    column_index: 0,
                    text: "Total".to_owned(),
                    numeric: false,
                };
            }
            if !col.is_numeric() {
                return TotalCellDto {
                    column_index: col_idx as i32,
                    text: String::new(),
                    numeric: false,
                };
            }
            let sum: f64 = rows
                .iter()
                .filter(|r| !r.is_total_row)
                .filter_map(|r| r.values.get(col_idx).and_then(value_as_f64))
                .sum();
            let text = format_cell_value(&serde_json::json!(sum), col, default_currency);
            TotalCellDto {
                column_index: col_idx as i32,
                text,
                numeric: true,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use khitmee_erp::report::parse_query_report_response;

    fn sample_metadata() -> ReportMetadata {
        ReportMetadata {
            name: "Trial Balance".to_owned(),
            ref_doctype: "GL Entry".to_owned(),
            report_type: "Script Report".to_owned(),
            module: "Accounts".to_owned(),
            is_standard: "Yes".to_owned(),
            disabled: false,
            add_total_row: true,
            prepared_report: false,
            grouped_filters: false,
            filters: vec![
                ReportFilterDef {
                    fieldname: "company".to_owned(),
                    label: "Company".to_owned(),
                    fieldtype: "Link".to_owned(),
                    options: "Company".to_owned(),
                    default_value: "Khitmee Co".to_owned(),
                    mandatory: true,
                    depends_on: String::new(),
                    mandatory_depends_on: String::new(),
                    wildcard_filter: false,
                    hidden: false,
                    link_search_filters: Vec::new(),
                },
                ReportFilterDef {
                    fieldname: "periodicity".to_owned(),
                    label: "Periodicity".to_owned(),
                    fieldtype: "Select".to_owned(),
                    options: "Monthly\nQuarterly\nYearly".to_owned(),
                    default_value: "Monthly".to_owned(),
                    mandatory: false,
                    depends_on: String::new(),
                    mandatory_depends_on: String::new(),
                    wildcard_filter: false,
                    hidden: false,
                    link_search_filters: Vec::new(),
                },
                ReportFilterDef {
                    fieldname: "show_zero".to_owned(),
                    label: "Show Zero".to_owned(),
                    fieldtype: "Check".to_owned(),
                    options: String::new(),
                    default_value: String::new(),
                    mandatory: false,
                    depends_on: String::new(),
                    mandatory_depends_on: String::new(),
                    wildcard_filter: false,
                    hidden: false,
                    link_search_filters: Vec::new(),
                },
            ],
        }
    }

    #[test]
    fn financial_statement_filter_dependencies_follow_filter_based_on() {
        let def = |fieldname: &str, label: &str, fieldtype: &str, default: &str, depends: &str| {
            ReportFilterDef {
                fieldname: fieldname.to_owned(),
                label: label.to_owned(),
                fieldtype: fieldtype.to_owned(),
                options: if fieldname.ends_with("fiscal_year") {
                    "Fiscal Year".to_owned()
                } else {
                    String::new()
                },
                default_value: default.to_owned(),
                mandatory: false,
                depends_on: depends.to_owned(),
                mandatory_depends_on: depends.to_owned(),
                wildcard_filter: false,
                hidden: false,
                link_search_filters: Vec::new(),
            }
        };
        let mut ctrl = ReportController::new("MMK");
        ctrl.state.filters = vec![
            FilterState::from_def(def(
                "filter_based_on",
                "Filter Based On",
                "Select",
                "Fiscal Year",
                "",
            )),
            FilterState::from_def(def(
                "period_start_date",
                "Start Date",
                "Date",
                "",
                "eval:doc.filter_based_on == 'Date Range'",
            )),
            FilterState::from_def(def(
                "period_end_date",
                "End Date",
                "Date",
                "",
                "eval:doc.filter_based_on == 'Date Range'",
            )),
            FilterState::from_def(def(
                "from_fiscal_year",
                "Start Year",
                "Link",
                "2026",
                "eval:doc.filter_based_on == 'Fiscal Year'",
            )),
            FilterState::from_def(def(
                "to_fiscal_year",
                "End Year",
                "Link",
                "2026",
                "eval:doc.filter_based_on == 'Fiscal Year'",
            )),
        ];

        let visible: Vec<_> = ctrl
            .project_filters()
            .into_iter()
            .map(|filter| filter.fieldname)
            .collect();
        assert_eq!(
            visible.join(","),
            "filter_based_on,from_fiscal_year,to_fiscal_year"
        );
        assert!(ctrl.missing_mandatory_filters().is_empty());

        ctrl.set_filter_value("filter_based_on", "Date Range");
        let visible: Vec<_> = ctrl
            .project_filters()
            .into_iter()
            .map(|filter| filter.fieldname)
            .collect();
        assert_eq!(
            visible.join(","),
            "filter_based_on,period_start_date,period_end_date"
        );
        assert_eq!(ctrl.missing_mandatory_filters().join(","), "Start Date,End Date");

        ctrl.set_filter_value("period_start_date", "2026-01-01");
        ctrl.set_filter_value("period_end_date", "2026-12-31");
        assert!(ctrl.missing_mandatory_filters().is_empty());
    }

    #[test]
    fn link_search_uses_current_filter_values() {
        use khitmee_erp::report::ReportLinkFilter;

        let mut ctrl = ReportController::new("MMK");
        let mut metadata = sample_metadata();
        metadata.filters.push(ReportFilterDef {
            fieldname: "warehouse".into(),
            label: "Warehouse".into(),
            fieldtype: "MultiSelectList".into(),
            options: "Warehouse".into(),
            default_value: String::new(),
            mandatory: false,
            depends_on: String::new(),
            mandatory_depends_on: String::new(),
            wildcard_filter: false,
            hidden: false,
            link_search_filters: vec![ReportLinkFilter {
                field: "company".into(),
                source: "company".into(),
                omit_if_empty: true,
            }],
        });
        ctrl.set_metadata(metadata);
        ctrl.set_filter_value("warehouse", "Stores, Work");
        assert_eq!(
            ctrl.filter_link_search("warehouse"),
            Some(("Warehouse".into(), "Work".into(), Some(json!({"company": "Khitmee Co"})))),
        );

        ctrl.set_filter_value("company", "Other Company");
        assert_eq!(
            ctrl.filter_link_search("warehouse").unwrap().2,
            Some(json!({"company": "Other Company"})),
        );
        ctrl.set_filter_value("company", String::new());
        assert_eq!(ctrl.filter_link_search("warehouse").unwrap().2, None);
    }

    #[test]
    fn report_filter_overrides_apply_matching_values_and_checks() {
        let mut filters = vec![
            FilterState::from_def(ReportFilterDef {
                fieldname: "from_date".to_owned(),
                label: "From Date".to_owned(),
                fieldtype: "Date".to_owned(),
                options: String::new(),
                default_value: "2026-01-01".to_owned(),
                mandatory: true,
                depends_on: String::new(),
                mandatory_depends_on: String::new(),
                wildcard_filter: false,
                hidden: false,
                link_search_filters: Vec::new(),
            }),
            FilterState::from_def(ReportFilterDef {
                fieldname: "show_zero".to_owned(),
                label: "Show Zero".to_owned(),
                fieldtype: "Check".to_owned(),
                options: String::new(),
                default_value: String::new(),
                mandatory: false,
                depends_on: String::new(),
                mandatory_depends_on: String::new(),
                wildcard_filter: false,
                hidden: false,
                link_search_filters: Vec::new(),
            }),
        ];
        let overrides = json!({
            "from_date": "2026-11-26",
            "show_zero": true,
            "unknown_filter": "ignored"
        });
        apply_report_filter_overrides(
            &mut filters,
            overrides.as_object().expect("test object"),
        );

        assert_eq!(filters[0].value, "2026-11-26");
        assert!(filters[1].checked);
        assert_eq!(filters[1].value, "1");
    }

    #[test]
    fn chart_multiselect_override_stays_editable_in_the_filter_picker() {
        let mut ctrl = ReportController::new("MMK");
        ctrl.state.filters = vec![FilterState::from_def(ReportFilterDef {
            fieldname: "warehouse".to_owned(),
            label: "Warehouse".to_owned(),
            fieldtype: "MultiSelectList".to_owned(),
            options: "Warehouse".to_owned(),
            default_value: String::new(),
            mandatory: false,
            depends_on: String::new(),
            mandatory_depends_on: String::new(),
            wildcard_filter: false,
            hidden: false,
            link_search_filters: Vec::new(),
        })];
        let overrides = json!({"warehouse": ["Warehouse A", "Store, North"]});
        apply_report_filter_overrides(&mut ctrl.state.filters, overrides.as_object().unwrap());
        ctrl.state.filters[0].value.push_str(", Ware");
        assert_eq!(ctrl.filter_link_search("warehouse").unwrap().1, "Ware");
        ctrl.choose_filter_link("warehouse", "Warehouse C");
        assert_eq!(serde_json::from_str::<Vec<String>>(&ctrl.state.filters[0].value).unwrap(),
            ["Warehouse A", "Store, North", "Warehouse C"]);
    }

    #[test]
    fn report_date_defaults_match_desk_at_month_end() {
        let today = NaiveDate::from_ymd_opt(2026, 5, 31).unwrap();
        assert_eq!(date_filter_default("frappe.datetime.add_months(-1)", today), "2026-04-30");
        assert_eq!(date_filter_default("frappe.datetime.get_today()", today), "2026-05-31");
        assert_eq!(date_filter_default("2026-01-01", today), "2026-01-01");
    }

    #[test]
    fn manages_dynamic_filters_select_cycling_and_validation() {
        let mut ctrl = ReportController::new("MMK");
        ctrl.set_metadata(sample_metadata());

        assert!(ctrl.missing_mandatory_filters().is_empty());
        assert_eq!(ctrl.cycle_select_filter("periodicity").as_deref(), Some("Quarterly"));
        assert_eq!(ctrl.cycle_select_filter("periodicity").as_deref(), Some("Yearly"));
        assert_eq!(ctrl.cycle_select_filter("periodicity").as_deref(), Some("Monthly"));

        ctrl.toggle_filter_check("show_zero", true);
        let payload = ctrl.filters_json();
        assert_eq!(payload["company"], "Khitmee Co");
        assert_eq!(payload["periodicity"], "Monthly");
        assert_eq!(payload["show_zero"], 1);

        ctrl.clear_filters();
        assert_eq!(ctrl.missing_mandatory_filters(), vec!["Company".to_owned()]);
    }

    #[test]
    fn projects_summary_cards_tree_indent_sorting_and_sticky_total_row() {
        let mut ctrl = ReportController::new("MMK");
        ctrl.set_metadata(sample_metadata());

        let payload = json!({
            "columns": [
                {"fieldname": "account", "label": "Account", "fieldtype": "Link", "options": "Account", "width": 240},
                {"fieldname": "debit", "label": "Debit", "fieldtype": "Currency", "width": 140},
                {"fieldname": "credit", "label": "Credit", "fieldtype": "Currency", "width": 140}
            ],
            "result": [
                {"account": "Assets", "debit": 5000.0, "credit": 0.0, "indent": 0, "bold": 1},
                {"account": "Bank", "debit": 3000.0, "credit": 0.0, "indent": 1},
                {"account": "Cash", "debit": 2000.0, "credit": 0.0, "indent": 1},
                {"account": "Total", "debit": 10000.0, "credit": 0.0, "is_total_row": 1}
            ],
            "report_summary": [
                {"label": "Total Debit", "value": 10000.0, "datatype": "Currency", "currency": "MMK", "indicator": "Green"}
            ],
            "skip_total_row": 0,
            "add_total_row": 1,
            "execution_time": 0.15
        });

        let parsed = parse_query_report_response("Trial Balance", &payload);
        ctrl.apply_report_result(parsed);

        let view = ctrl.project_view();
        assert_eq!(view.summary_cards.len(), 1);
        assert_eq!(view.summary_cards[0].value_text, "MMK 10,000.00");
        assert_eq!(view.summary_cards[0].indicator, "green");
        assert_eq!(view.columns[0].width_px, 240.0);
        assert!(!view.columns[0].numeric);
        assert_eq!(view.columns[1].width_px, 140.0);
        assert!(view.columns[1].numeric);
        // Explicit total row is extracted into sticky total_cells, leaving 3 body rows.
        assert_eq!(view.rows.len(), 3);
        assert_eq!(view.rows[1].indent, 1);
        assert_eq!(view.total_cells.len(), 3);
        assert_eq!(view.total_cells[0].text, "Total");
        assert_eq!(view.total_cells[1].text, "MMK 10,000.00");

        let window = ctrl.project_view_window(1, 1);
        assert_eq!(window.row_count, 3);
        assert_eq!(window.rows.len(), 1);
        assert_eq!(window.rows[0].row_index, 1);
        assert_eq!(window.cells[0].text, "Bank");
        assert_eq!(window.total_cells, view.total_cells);

        // Sort by Debit ascending: Cash (2000), Bank (3000), Assets (5000), Total stays pinned.
        ctrl.toggle_sort(1);
        let sorted = ctrl.project_view();
        assert_eq!(sorted.sort_column_index, 1);
        assert!(sorted.sort_ascending);
        assert_eq!(sorted.cells[0].text, "Cash");
        assert_eq!(sorted.total_cells[1].text, "MMK 10,000.00");

        // Toggle sort descending: Assets (5000) first.
        ctrl.toggle_sort(1);
        let desc = ctrl.project_view();
        assert!(!desc.sort_ascending);
        assert_eq!(desc.cells[0].text, "Assets");
    }

    #[test]
    fn computes_sticky_totals_when_add_total_row_true_without_explicit_row() {
        let mut ctrl = ReportController::new("USD");
        let payload = json!({
            "columns": [
                {"fieldname": "item", "label": "Item", "fieldtype": "Data", "width": 160},
                {"fieldname": "amount", "label": "Amount", "fieldtype": "Currency", "width": 120}
            ],
            "result": [
                {"item": "Widget A", "amount": 120.5},
                {"item": "Widget B", "amount": 79.5}
            ],
            "skip_total_row": 0,
            "add_total_row": 1
        });
        ctrl.apply_report_result(parse_query_report_response("Sales Items", &payload));
        let view = ctrl.project_view();
        assert_eq!(view.rows.len(), 2);
        assert_eq!(view.total_cells.len(), 2);
        assert_eq!(view.total_cells[0].text, "Total");
        assert_eq!(view.total_cells[1].text, "USD 200.00");
    }

    #[test]
    fn exports_loaded_report_and_updates_status_message() {
        let mut ctrl = ReportController::new("MMK");
        let payload = json!({
            "columns": [{"fieldname": "name", "label": "Name", "fieldtype": "Data"}],
            "result": [{"name": "Row 1"}]
        });
        ctrl.apply_report_result(parse_query_report_response("Quick Report", &payload));

        let dir = std::env::temp_dir().join("khitmee_controller_export_test");
        let outcome = ctrl
            .export_current(ExportFormat::Csv, Some(&dir))
            .expect("export succeeds");
        assert_eq!(outcome.rows_written, 1);
        assert!(outcome.path.exists());
        let status = ctrl.state().status_message.as_deref().unwrap_or_default();
        assert!(status.starts_with("Saved to "));
        assert!(status.contains("(1 rows, CSV)"));

        ctrl.export_current(ExportFormat::ExcelTsv, Some(&dir))
            .expect("excel export succeeds");
        let status = ctrl.state().status_message.as_deref().unwrap_or_default();
        assert!(status.starts_with("Saved to "));
        assert!(status.contains("(1 rows, Excel TSV)"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
