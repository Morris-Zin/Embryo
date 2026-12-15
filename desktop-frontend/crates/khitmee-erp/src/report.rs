use crate::ErpClient;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::error::Error;
use std::fmt::{Display, Formatter};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

#[derive(Debug)]
pub struct ReportError(pub String);

impl Display for ReportError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl Error for ReportError {}

pub type ReportApiResult<T> = Result<T, Box<dyn Error + Send + Sync>>;

/// Filter definition from a Frappe Report DocType or Script Report JS definition.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportFilterDef {
    pub fieldname: String,
    pub label: String,
    pub fieldtype: String,
    #[serde(default)]
    pub options: String,
    #[serde(default)]
    pub default_value: String,
    #[serde(default)]
    pub mandatory: bool,
    #[serde(default)]
    pub depends_on: String,
    #[serde(default)]
    pub mandatory_depends_on: String,
    #[serde(default)]
    pub wildcard_filter: bool,
    /// Hidden filters still carry defaults and route values into the report run;
    /// only the filter bar skips them (Frappe keeps them in `query_report.filters`).
    #[serde(default)]
    pub hidden: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub link_search_filters: Vec<ReportLinkFilter>,
}

/// An equality condition whose value comes from another report filter.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportLinkFilter {
    pub field: String,
    pub source: String,
    pub omit_if_empty: bool,
}

/// Inclusive ERPNext fiscal-year date range used to prefill accounting report filters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FiscalYearRange {
    pub name: String,
    pub start_date: String,
    pub end_date: String,
}

/// Metadata for an available Frappe Report (`Report` DocType).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportMetadata {
    pub name: String,
    pub ref_doctype: String,
    pub report_type: String,
    pub module: String,
    pub is_standard: String,
    pub disabled: bool,
    pub add_total_row: bool,
    #[serde(default)]
    pub prepared_report: bool,
    #[serde(default)]
    pub grouped_filters: bool,
    #[serde(default)]
    pub filters: Vec<ReportFilterDef>,
}

/// Column definition returned by `frappe.desk.query_report.run` or synthesized for Report Builder.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReportColumn {
    pub fieldname: String,
    pub label: String,
    pub fieldtype: String,
    #[serde(default)]
    pub options: String,
    #[serde(default)]
    pub width: f32,
    #[serde(default)]
    pub hidden: bool,
}

impl ReportColumn {
    pub fn is_numeric(&self) -> bool {
        matches!(
            self.fieldtype.as_str(),
            "Currency" | "Float" | "Int" | "Percent"
        )
    }
}

/// KPI summary card item returned in `report_summary`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReportSummaryItem {
    pub label: String,
    pub value: Value,
    pub formatted_value: String,
    pub datatype: String,
    pub currency: String,
    pub indicator: String,
}

/// Dataset inside a Frappe report chart payload.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReportChartDataset {
    pub name: String,
    pub values: Vec<f64>,
}

/// Chart configuration returned alongside a Query/Script report.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReportChart {
    pub chart_type: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub colors: Vec<String>,
    #[serde(default)]
    pub options: serde_json::Map<String, Value>,
    pub labels: Vec<String>,
    pub datasets: Vec<ReportChartDataset>,
}

/// Single rendered row in a report result set.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReportRow {
    #[serde(default)]
    pub source_index: usize,
    pub values: Vec<Value>,
    pub indent: u32,
    pub is_total_row: bool,
    pub bold: bool,
}

/// Complete normalized result of a Frappe Query Report, Script Report, or Report Builder execution.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReportResult {
    pub report_name: String,
    pub columns: Vec<ReportColumn>,
    pub rows: Vec<ReportRow>,
    pub report_summary: Vec<ReportSummaryItem>,
    pub chart: Option<ReportChart>,
    pub skip_total_row: bool,
    pub add_total_row: bool,
    pub execution_time: Option<f64>,
    pub message: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuilderField {
    pub doctype: String,
    pub fieldname: String,
}

impl BuilderField {
    pub fn sql_name(&self) -> String {
        format!("`tab{}`.`{}`", self.doctype, self.fieldname)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BuilderAggregate {
    Count,
    Sum(BuilderField),
    Average(BuilderField),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuilderGroup {
    pub field: BuilderField,
    pub aggregate: BuilderAggregate,
}

/// Parameters for executing a Frappe Report Builder query via `frappe.desk.reportview.get`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReportBuilderRequest {
    pub doctype: String,
    pub fields: Vec<String>,
    pub filters: Value,
    pub group_by: Option<BuilderGroup>,
    pub order_by: Option<String>,
    pub start: usize,
    pub page_length: usize,
    pub add_totals_row: bool,
}

impl ReportBuilderRequest {
    pub fn new(doctype: impl Into<String>, fields: Vec<String>) -> Self {
        Self {
            doctype: doctype.into(),
            fields,
            filters: json!([]),
            group_by: None,
            order_by: None,
            start: 0,
            page_length: 500,
            add_totals_row: false,
        }
    }

    pub fn title(&self) -> String {
        format!("Report: {}", self.doctype)
    }
}

impl ErpClient {
    /// Lists enabled Frappe reports from the `Report` DocType, optionally filtered by module or `ref_doctype`.
    pub fn list_reports(
        &self,
        module: Option<&str>,
        ref_doctype: Option<&str>,
        limit: usize,
    ) -> ReportApiResult<Vec<ReportMetadata>> {
        let mut filters = vec![json!(["Report", "disabled", "=", 0])];
        if let Some(m) = module.map(str::trim).filter(|s| !s.is_empty()) {
            filters.push(json!(["Report", "module", "=", m]));
        }
        if let Some(dt) = ref_doctype.map(str::trim).filter(|s| !s.is_empty()) {
            filters.push(json!(["Report", "ref_doctype", "=", dt]));
        }
        let payload = self.post_method(
            "frappe.desk.reportview.get",
            &json!({
                "doctype": "Report",
                "fields": [
                    "`tabReport`.`name`",
                    "`tabReport`.`ref_doctype`",
                    "`tabReport`.`report_type`",
                    "`tabReport`.`module`",
                    "`tabReport`.`is_standard`",
                    "`tabReport`.`disabled`",
                    "`tabReport`.`add_total_row`"
                ],
                "filters": filters,
                "order_by": "`tabReport`.`name` asc",
                "start": 0,
                "page_length": limit.max(1),
                "view": "List",
                "with_comment_count": false
            }),
        )?;
        Ok(parse_report_list_response(&payload))
    }

    /// Fetches full `Report` DocType metadata including child table filter definitions,
    /// and enriches Script Reports with filters parsed from `frappe.desk.query_report.get_script` when available.
    pub fn get_report_metadata(&self, report_name: &str) -> ReportApiResult<ReportMetadata> {
        let doc = self.post_method(
            "frappe.client.get",
            &json!({
                "doctype": "Report",
                "name": report_name
            }),
        )?;
        let mut meta = parse_report_metadata_doc(&doc);
        if meta.filters.is_empty()
            && matches!(meta.report_type.as_str(), "Script Report" | "Query Report")
        {
            let script_payload =
                crate::views::retry_when_busy(|| self.get_report_script(report_name))?;
            if let Some(script) = script_payload.get("script").and_then(Value::as_str) {
                meta.grouped_filters = script.contains("fieldtype: \"Break\"")
                    || script.contains("fieldtype: 'Break'")
                    || script.contains("\"fieldtype\": \"Break\"");
                let mut boot = None;
                let financial_statements = script
                    .contains("$.extend({}, erpnext.financial_statements")
                    .then(|| {
                        self.asset_text("assets/erpnext/js/financial_statements.js")
                            .ok()
                    })
                    .flatten();
                meta.filters = parse_script_report_filters_with_inheritance(
                    script,
                    financial_statements.as_deref(),
                    |pointer| {
                        let boot = boot.get_or_insert_with(|| self.desk_boot().ok());
                        boot.as_ref()
                            .and_then(|boot| boot.pointer(pointer).cloned())
                    },
                );
                if let Some(index) = accounting_dimension_insertion_index(script) {
                    if let Some(dimensions) = self.accounting_dimensions() {
                        apply_accounting_dimension_filters(&mut meta.filters, &dimensions, index);
                    }
                }
            }
        }
        Ok(meta)
    }

    /// Retrieves the client script bundle for a Query/Script report (`frappe.desk.query_report.get_script`).
    pub fn get_report_script(&self, report_name: &str) -> ReportApiResult<Value> {
        self.post_method(
            "frappe.desk.query_report.get_script",
            &json!({ "report_name": report_name }),
        )
    }

    fn accounting_dimensions(&self) -> Option<Vec<Value>> {
        self.post_method(
            "erpnext.accounts.doctype.accounting_dimension.accounting_dimension.get_dimensions",
            &json!({}),
        )
        .ok()?
        .as_array()?
        .first()?
        .as_array()
        .cloned()
    }

    /// Best-effort Company prefill: the user's default Company, or the only Company on the site.
    pub fn report_default_company(&self) -> Option<String> {
        if let Some(company) = self
            .post_method(
                "frappe.defaults.get_user_default",
                &json!({ "key": "Company" }),
            )
            .ok()
            .and_then(|value| {
                value
                    .as_str()
                    .map(str::to_owned)
                    .or_else(|| value.get("value").and_then(Value::as_str).map(str::to_owned))
            })
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
        {
            return Some(company);
        }

        let rows = self
            .post_method(
                "frappe.client.get_list",
                &json!({
                    "doctype": "Company",
                    "fields": ["name"],
                    "limit_page_length": 2,
                    "order_by": "name asc",
                }),
            )
            .ok()?;
        let rows = rows.as_array()?;
        if rows.len() != 1 {
            return None;
        }
        rows[0]
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
    }

    /// Best-effort lookup of the fiscal year containing `date` (YYYY-MM-DD), optionally scoped to a company.
    pub fn current_fiscal_year_range(
        &self,
        date: &str,
        company: Option<&str>,
    ) -> Option<FiscalYearRange> {
        let mut args = json!({
            "date": date,
            "as_dict": true,
            "verbose": 0,
        });
        if let Some(company) = company.map(str::trim).filter(|value| !value.is_empty()) {
            args["company"] = Value::String(company.to_owned());
        }
        self.post_method("erpnext.accounts.utils.get_fiscal_year", &args)
            .ok()
            .and_then(|payload| parse_fiscal_year_response(&payload))
    }

    pub fn download_query_report_excel(&self, args: &Value) -> ReportApiResult<Vec<u8>> {
        let mut form: Vec<_> = args.as_object().ok_or("Expected report export arguments")?.iter()
            .map(|(key, value)| (key.as_str(), value.as_str().map(str::to_owned).unwrap_or_else(|| value.to_string())))
            .collect();
        if let Some(csrf_token) = self.csrf_token() { form.push(("csrf_token", csrf_token)); }
        let response = self.http_client().post(format!("{}/", self.base_url()))
            .form(&form).timeout(std::time::Duration::from_secs(55)).send()?
            .error_for_status()?;
        let bytes = response.bytes()?;
        if !bytes.starts_with(b"PK\x03\x04") {
            return Err(Box::new(ReportError("Desk did not return an Excel workbook.".into())));
        }
        Ok(bytes.to_vec())
    }

    /// Executes a Frappe Query Report or Script Report via `frappe.desk.query_report.run`.
    pub fn run_query_report(
        &self,
        report_name: &str,
        filters: &Value,
        ignore_prepared_report: bool,
    ) -> ReportApiResult<ReportResult> {
        let payload = self.post_method(
            "frappe.desk.query_report.run",
            &json!({
                "report_name": report_name,
                "filters": filters,
                "ignore_prepared_report": ignore_prepared_report,
                "are_default_filters": false
            }),
        )?;
        Ok(parse_query_report_response(report_name, &payload))
    }

    /// Executes a Frappe Report Builder query via `frappe.desk.reportview.get`.
    pub fn run_report_builder(
        &self,
        request: &ReportBuilderRequest,
    ) -> ReportApiResult<ReportResult> {
        let formatted_fields = format_report_builder_fields(&request.doctype, &request.fields);
        let mut body = json!({
            "doctype": request.doctype,
            "fields": formatted_fields,
            "filters": request.filters,
            "start": request.start,
            "page_length": request.page_length.max(1),
            "view": "Report",
            "with_comment_count": 1,
            "with_link_titles": 1,
        });
        // Frappe v16 `reportview.get` rejects `add_totals_row` (only export honours it), so the
        // server never appends a totals row; don't treat the last data row as one.
        if let Some(group) = &request.group_by {
            let column = group.field.sql_name();
            let (doctype, field) = (&group.field.doctype, &group.field.fieldname);
            body["fields"] = if doctype == &request.doctype {
                json!([column])
            } else {
                json!([format!("{column} as '{doctype}:{field}'"),
                    format!("`tab{doctype}`.`name` as '{doctype}:name'")])
            };
            let (function, source, field) = match &group.aggregate {
                BuilderAggregate::Count => ("count", request.doctype.as_str(), "name"),
                BuilderAggregate::Sum(field) => ("sum", field.doctype.as_str(), field.fieldname.as_str()),
                BuilderAggregate::Average(field) => ("avg", field.doctype.as_str(), field.fieldname.as_str()),
            };
            body["with_comment_count"] = json!(false);
            body["group_by"] = json!(column);
            body["aggregate_on_field"] = json!(field);
            body["aggregate_on_doctype"] = json!(source);
            body["aggregate_function"] = json!(function);
            body["order_by"] = json!("_aggregate_column desc");
        } else if let Some(order_by) = request.order_by.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            body["order_by"] = Value::String(order_by.to_owned());
        }
        let payload = self.post_method("frappe.desk.reportview.get", &body)?;
        let mut result = parse_report_builder_response(
            &request.title(),
            &payload,
            false,
        );
        if let Some(group) = &request.group_by {
            let child_id = format!("{}:name", group.field.doctype);
            if let Some(index) = result.columns.iter().position(|column| column.fieldname == child_id) {
                result.columns.remove(index);
                for row in &mut result.rows {
                    row.values.remove(index);
                }
            }
        }
        Ok(result)
    }
}

fn format_report_builder_fields(doctype: &str, fields: &[String]) -> Vec<String> {
    if fields.is_empty() {
        return vec![format!("`tab{doctype}`.`name`")];
    }
    fields
        .iter()
        .map(|field| {
            let trimmed = field.trim();
            if trimmed.contains('`') || trimmed.contains('(') || trimmed.contains('.') {
                trimmed.to_owned()
            } else {
                format!("`tab{doctype}`.`{trimmed}`")
            }
        })
        .collect()
}

/// Parses the several JSON shapes returned by `erpnext.accounts.utils.get_fiscal_year`.
pub fn parse_fiscal_year_response(payload: &Value) -> Option<FiscalYearRange> {
    fn from_object(obj: &serde_json::Map<String, Value>) -> Option<FiscalYearRange> {
        let name = obj.get("name").or_else(|| obj.get("fiscal_year"))?;
        let start = obj.get("year_start_date")?;
        let end = obj.get("year_end_date")?;
        let range = FiscalYearRange {
            name: value_to_plain_string(name),
            start_date: value_to_plain_string(start),
            end_date: value_to_plain_string(end),
        };
        if range.start_date.is_empty() || range.end_date.is_empty() {
            None
        } else {
            Some(range)
        }
    }

    fn from_tuple(items: &[Value]) -> Option<FiscalYearRange> {
        if items.len() < 3 {
            return None;
        }
        let range = FiscalYearRange {
            name: value_to_plain_string(&items[0]),
            start_date: value_to_plain_string(&items[1]),
            end_date: value_to_plain_string(&items[2]),
        };
        if range.start_date.is_empty() || range.end_date.is_empty() {
            None
        } else {
            Some(range)
        }
    }

    if let Some(obj) = payload.as_object() {
        if let Some(range) = from_object(obj) {
            return Some(range);
        }
        if let Some(nested) = obj.get("fiscal_year").and_then(Value::as_object) {
            return from_object(nested);
        }
    }
    let items = payload.as_array()?;
    if let Some(first) = items.first() {
        if let Some(obj) = first.as_object() {
            return from_object(obj);
        }
        if let Some(tuple) = first.as_array() {
            return from_tuple(tuple);
        }
    }
    from_tuple(items)
}

/// Parses the response from `frappe.desk.reportview.get` for the `Report` DocType.
pub fn parse_report_list_response(payload: &Value) -> Vec<ReportMetadata> {
    let mut reports = Vec::new();
    if let (Some(keys), Some(values)) = (
        payload.get("keys").and_then(Value::as_array),
        payload.get("values").and_then(Value::as_array),
    ) {
        let key_names: Vec<&str> = keys.iter().filter_map(Value::as_str).collect();
        let idx = |name: &str| key_names.iter().position(|k| *k == name);
        let i_name = idx("name");
        let i_ref = idx("ref_doctype");
        let i_type = idx("report_type");
        let i_mod = idx("module");
        let i_std = idx("is_standard");
        let i_dis = idx("disabled");
        let i_tot = idx("add_total_row");

        for row in values {
            let Some(cells) = row.as_array() else {
                continue;
            };
            let get_str = |pos: Option<usize>| -> String {
                pos.and_then(|i| cells.get(i))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned()
            };
            let get_bool = |pos: Option<usize>| -> bool {
                pos.and_then(|i| cells.get(i))
                    .map(value_as_bool)
                    .unwrap_or(false)
            };
            let name = get_str(i_name);
            if name.is_empty() {
                continue;
            }
            reports.push(ReportMetadata {
                name,
                ref_doctype: get_str(i_ref),
                report_type: get_str(i_type),
                module: get_str(i_mod),
                is_standard: get_str(i_std),
                disabled: get_bool(i_dis),
                add_total_row: get_bool(i_tot),
                prepared_report: false,
                grouped_filters: false,
                filters: Vec::new(),
            });
        }
    } else if let Some(arr) = payload.as_array() {
        for item in arr {
            let meta = parse_report_metadata_doc(item);
            if !meta.name.is_empty() {
                reports.push(meta);
            }
        }
    }
    reports
}

/// Parses a `Report` document JSON object returned by `frappe.client.get`.
pub fn parse_report_metadata_doc(doc: &Value) -> ReportMetadata {
    let filters = doc
        .get("filters")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let fieldname = item
                        .get("fieldname")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .trim()
                        .to_owned();
                    if fieldname.is_empty() {
                        return None;
                    }
                    let label = item
                        .get("label")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| humanize_fieldname(&fieldname));
                    let fieldtype = item
                        .get("fieldtype")
                        .and_then(Value::as_str)
                        .unwrap_or("Data")
                        .to_owned();
                    let options = item
                        .get("options")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let default_value = item
                        .get("default")
                        .map(value_to_plain_string)
                        .unwrap_or_default();
                    let mandatory = item
                        .get("mandatory")
                        .or_else(|| item.get("reqd"))
                        .map(value_as_bool)
                        .unwrap_or(false);
                    let depends_on = item
                        .get("depends_on")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let mandatory_depends_on = item
                        .get("mandatory_depends_on")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let wildcard_filter = item
                        .get("wildcard_filter")
                        .map(value_as_bool)
                        .unwrap_or(false);
                    let hidden = item.get("hidden").is_some_and(value_as_bool);
                    Some(ReportFilterDef {
                        fieldname,
                        label,
                        fieldtype,
                        options,
                        default_value,
                        mandatory,
                        depends_on,
                        mandatory_depends_on,
                        wildcard_filter,
                        hidden,
                        link_search_filters: Vec::new(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    ReportMetadata {
        name: doc
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        ref_doctype: doc
            .get("ref_doctype")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        report_type: doc
            .get("report_type")
            .and_then(Value::as_str)
            .unwrap_or("Query Report")
            .to_owned(),
        module: doc
            .get("module")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        is_standard: doc
            .get("is_standard")
            .and_then(Value::as_str)
            .unwrap_or("No")
            .to_owned(),
        disabled: doc.get("disabled").map(value_as_bool).unwrap_or(false),
        add_total_row: doc
            .get("add_total_row")
            .map(value_as_bool)
            .unwrap_or(false),
        prepared_report: doc.get("prepared_report").is_some_and(value_as_bool),
        grouped_filters: false,
        filters,
    }
}

pub struct DashboardFilterDef {
    pub filter: ReportFilterDef,
    pub read_only: bool,
}

pub fn dashboard_filter_definitions(bundle: &Value, boot: &Value) -> Vec<DashboardFilterDef> {
    let script = bundle.as_str().or_else(|| bundle["script"].as_str()).unwrap_or_default();
    let filters: Vec<_> = script_report_filter_objects(script).into_iter().filter_map(|object| {
        let filter = parse_js_filter_object(object, &mut |pointer| boot.pointer(pointer).cloned())?;
        let read_only = extract_js_prop_value(object, "dashboard_config")
            .and_then(|config| extract_balanced_block(config, '{', '}'))
            .and_then(|config| extract_js_scalar_prop(config, "read_only"))
            .or_else(|| extract_js_scalar_prop(object, "read_only"))
            .is_some_and(|value| matches!(value.as_str(), "1" | "true"));
        Some(DashboardFilterDef { filter, read_only })
    }).collect();
    if !filters.is_empty() { return filters; }
    let mut bundle = bundle.clone();
    if let Some(fields) = bundle.get_mut("filters").and_then(Value::as_array_mut) {
        for field in fields {
            if let Some(config) = field["dashboard_config"].as_object().cloned() {
                if let Some(field) = field.as_object_mut() { field.extend(config); }
            }
        }
    }
    parse_report_metadata_doc(&bundle).filters.into_iter().map(|filter| {
        let read_only = bundle["filters"].as_array().into_iter().flatten()
            .find(|field| field["fieldname"].as_str() == Some(filter.fieldname.as_str()))
            .and_then(|field| field.get("read_only")).is_some_and(value_as_bool);
        DashboardFilterDef { filter, read_only }
    }).collect()
}

/// Extracts declarative `filters: [ { ... }, ... ]` definitions from a Frappe Script Report JS file.
/// `boot` looks up a JSON pointer in `frappe.boot`; it is only called for
/// defaults that Desk evaluates from boot data (sysdefaults, fiscal year).
#[cfg(test)]
fn parse_script_report_filters(
    script: &str,
    boot: impl FnMut(&str) -> Option<Value>,
) -> Vec<ReportFilterDef> {
    parse_script_report_filters_with_inheritance(script, None, boot)
}

fn parse_script_report_filters_with_inheritance(
    script: &str,
    financial_statements: Option<&str>,
    mut boot: impl FnMut(&str) -> Option<Value>,
) -> Vec<ReportFilterDef> {
    let inherits_financial_statements =
        script.contains("$.extend({}, erpnext.financial_statements");
    let mut filters = if inherits_financial_statements {
        financial_statements
            .map(|source| financial_statement_base_filters(source, &mut boot))
            .unwrap_or_default()
    } else {
        script_report_filter_objects(script)
            .into_iter()
            .filter_map(|object| parse_js_filter_object(object, &mut boot))
            .collect()
    };
    apply_script_filter_mutations(script, &mut filters, &mut boot);
    filters
}

fn accounting_dimension_insertion_index(script: &str) -> Option<usize> {
    let start = script.find("erpnext.utils.add_dimensions(")?;
    let invocation = &script[start + "erpnext.utils.add_dimensions".len()..];
    let arguments = extract_balanced_block(invocation, '(', ')')?;
    let inner = &arguments[1..arguments.len() - 1];
    inner.rsplit_once(',')?.1.trim().parse().ok()
}

fn apply_accounting_dimension_filters(
    filters: &mut Vec<ReportFilterDef>,
    dimensions: &[Value],
    index: usize,
) {
    let mut dimension_names = Vec::new();
    for dimension in dimensions {
        let Some(fieldname) = dimension.get("fieldname").and_then(Value::as_str) else {
            continue;
        };
        let document_type = dimension
            .get("document_type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if fieldname.is_empty() || document_type.is_empty() {
            continue;
        }
        dimension_names.push(document_type.to_owned());
        if filters.iter().any(|filter| filter.fieldname == fieldname) {
            continue;
        }
        let label = dimension
            .get("label")
            .and_then(Value::as_str)
            .filter(|label| !label.is_empty())
            .unwrap_or(document_type)
            .to_owned();
        filters.insert(
            index.min(filters.len()),
            ReportFilterDef {
                fieldname: fieldname.to_owned(),
                label,
                fieldtype: "MultiSelectList".to_owned(),
                options: document_type.to_owned(),
                default_value: String::new(),
                mandatory: false,
                depends_on: String::new(),
                mandatory_depends_on: String::new(),
                wildcard_filter: false,
                hidden: false,
                link_search_filters: Vec::new(),
            },
        );
    }
    if let Some(group_by_dimension) = filters
        .iter_mut()
        .find(|filter| filter.fieldname == "group_by_dimension")
    {
        let mut options = vec![
            String::new(),
            "Cost Center".to_owned(),
            "Project".to_owned(),
        ];
        options.extend(
            dimension_names
                .into_iter()
                .filter(|name| name != "Cost Center" && name != "Project"),
        );
        group_by_dimension.options = options.join("\n");
    }
}

fn financial_statement_base_filters(
    source: &str,
    boot: &mut impl FnMut(&str) -> Option<Value>,
) -> Vec<ReportFilterDef> {
    let Some(function_start) = source.find("function get_filters") else {
        return Vec::new();
    };
    let Some(function_open) = source[function_start..]
        .find('{')
        .map(|index| function_start + index)
    else {
        return Vec::new();
    };
    let Some(function) = extract_balanced_block(&source[function_open..], '{', '}') else {
        return Vec::new();
    };
    let Some(assignment) = function.find("let filters") else {
        return Vec::new();
    };
    let Some(array_start) = function[assignment..]
        .find('[')
        .map(|index| assignment + index)
    else {
        return Vec::new();
    };
    let Some(array) = extract_balanced_block(&function[array_start..], '[', ']') else {
        return Vec::new();
    };
    let mut filters = object_literals(array)
        .into_iter()
        .filter_map(|object| parse_js_filter_object(object, boot))
        .collect::<Vec<_>>();
    if source.contains("x.default = fiscal_year") {
        if let Some(fiscal_year) = boot("/current_fiscal_year/0")
            .and_then(|value| value.as_str().map(str::to_owned))
            .filter(|value| !value.is_empty())
        {
            for filter in filters.iter_mut().filter(|filter| {
                matches!(
                    filter.fieldname.as_str(),
                    "from_fiscal_year" | "to_fiscal_year"
                ) && filter.default_value.is_empty()
            }) {
                filter.default_value = fiscal_year.clone();
            }
        }
    }
    if source.contains("period_start_date: fy.year_start_date") {
        for (fieldname, index) in [("period_start_date", 1), ("period_end_date", 2)] {
            if let Some(date) = boot(&format!("/current_fiscal_year/{index}"))
                .and_then(|value| value.as_str().map(str::to_owned))
                .filter(|value| !value.is_empty())
            {
                if let Some(filter) = filters
                    .iter_mut()
                    .find(|filter| filter.fieldname == fieldname && filter.default_value.is_empty())
                {
                    filter.default_value = date;
                }
            }
        }
    }
    filters
}

fn apply_script_filter_mutations(
    script: &str,
    filters: &mut Vec<ReportFilterDef>,
    boot: &mut impl FnMut(&str) -> Option<Value>,
) {
    for (position, _) in script.match_indices("filters") {
        if !matches!(
            script[..position].chars().next_back(),
            Some('.' | '\'' | '"')
        ) {
            continue;
        }
        let after = &script[position + "filters".len()..];
        let operation = ["\"].push", "'].push", ".push"]
            .into_iter()
            .find(|prefix| after.starts_with(prefix))
            .map(|prefix| ("push", prefix.len()))
            .or_else(|| {
                ["\"].splice", "'].splice", ".splice"]
                    .into_iter()
                    .find(|prefix| after.starts_with(prefix))
                    .map(|prefix| ("splice", prefix.len()))
            });
        let Some((operation, prefix_len)) = operation else {
            continue;
        };
        let invocation = &after[prefix_len..];
        let Some(open) = invocation.find('(') else {
            continue;
        };
        let Some(arguments) = extract_balanced_block(&invocation[open..], '(', ')') else {
            continue;
        };
        if operation == "push" {
            for object in object_literals(arguments) {
                if let Some(filter) = parse_js_filter_object(object, boot) {
                    filters.push(filter);
                }
            }
        } else {
            let inner = &arguments[1..arguments.len() - 1];
            let mut parts = inner.split(',').map(str::trim);
            let (Some(start), Some(delete_count)) = (
                parts.next().and_then(|value| value.parse::<usize>().ok()),
                parts.next().and_then(|value| value.parse::<usize>().ok()),
            ) else {
                continue;
            };
            if start <= filters.len() {
                let end = start.saturating_add(delete_count).min(filters.len());
                filters.drain(start..end);
            }
        }
    }
}

fn object_literals(block: &str) -> Vec<&str> {
    let mut objects = Vec::new();
    let bytes = block.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            if let Some(obj_block) = extract_balanced_block(&block[i..], '{', '}') {
                objects.push(obj_block);
                i += obj_block.len();
                continue;
            }
        }
        i += 1;
    }
    objects
}

fn script_report_filter_objects(script: &str) -> Vec<&str> {
    let Some(array_slice) = script.match_indices("filters").find_map(|(start, key)| {
        let before = &script[..start];
        let after = &script[start + key.len()..];
        let quoted = before.ends_with(['"', '\'']);
        let after = if quoted {
            after.strip_prefix(['"', '\''])?
        } else {
            after
        };
        if before.ends_with(|ch: char| ch.is_alphanumeric() || ch == '_') {
            return None;
        }
        after
            .trim_start()
            .strip_prefix(':')
            .map(str::trim_start)
            .filter(|value| value.starts_with('['))
    }) else {
        return Vec::new();
    };
    let Some(array_block) = extract_balanced_block(array_slice, '[', ']') else {
        return Vec::new();
    };

    object_literals(array_block)
}

fn extract_balanced_block(text: &str, open: char, close: char) -> Option<&str> {
    let mut depth = 0usize;
    let mut in_quote: Option<char> = None;
    let mut escaped = false;
    for (idx, ch) in text.char_indices() {
        if let Some(q) = in_quote {
            if escaped {
                escaped = false;
                continue;
            }
            if ch == '\\' {
                escaped = true;
            } else if ch == q {
                in_quote = None;
            }
            continue;
        }
        if ch == '"' || ch == '\'' || ch == '`' {
            in_quote = Some(ch);
            continue;
        }
        if ch == open {
            depth += 1;
        } else if ch == close {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return Some(&text[..idx + ch.len_utf8()]);
            }
        }
    }
    None
}

fn parse_js_filter_object(
    obj: &str,
    boot: &mut impl FnMut(&str) -> Option<Value>,
) -> Option<ReportFilterDef> {
    let fieldname = extract_js_prop(obj, "fieldname")?;
    if fieldname.is_empty() {
        return None;
    }
    let label = extract_js_prop(obj, "label").unwrap_or_else(|| humanize_fieldname(&fieldname));
    let fieldtype = extract_js_prop(obj, "fieldtype").unwrap_or_else(|| "Data".to_owned());
    let hidden = extract_js_bool_prop(obj, "hidden");
    let options = extract_js_prop(obj, "options")
        .or_else(|| {
            let options = extract_js_prop_value(obj, "options")?;
            if options.starts_with('[') {
                let array = extract_balanced_block(options, '[', ']')?;
                let values = extract_js_array_values(array);
                return (!values.is_empty()).then(|| values.join("\n"));
            }
            options_expression(options, boot)
        })
        .unwrap_or_default();
    let default_value = extract_js_prop(obj, "default")
        .or_else(|| extract_js_array_default(obj))
        .or_else(|| extract_js_scalar_prop(obj, "default"))
        .or_else(|| default_expression(extract_js_prop_value(obj, "default")?, &fieldtype, boot))
        .unwrap_or_default();
    let mandatory = extract_js_bool_prop(obj, "reqd") || extract_js_bool_prop(obj, "mandatory");
    let depends_on = extract_js_prop(obj, "depends_on").unwrap_or_default();
    let mandatory_depends_on = extract_js_prop(obj, "mandatory_depends_on").unwrap_or_default();
    let wildcard_filter = extract_js_bool_prop(obj, "wildcard_filter");
    let link_search_filters = match fieldtype.as_str() {
        "Link" | "Dynamic Link" => parse_link_get_query(obj, &options).unwrap_or_default(),
        "MultiSelectList" => parse_link_get_data(obj).unwrap_or_default(),
        _ => Vec::new(),
    };
    Some(ReportFilterDef {
        fieldname,
        label,
        fieldtype,
        options,
        default_value,
        mandatory,
        depends_on,
        mandatory_depends_on,
        wildcard_filter,
        hidden,
        link_search_filters,
    })
}

fn extract_js_array_values(array: &str) -> Vec<String> {
    js_array_items(array)
        .into_iter()
        .filter_map(|item| {
            let item = item.trim();
            if item.starts_with('{') {
                extract_js_prop(item, "value")
            } else {
                parse_js_string_literal(item)
            }
        })
        .collect()
}

fn extract_js_array_default(obj: &str) -> Option<String> {
    let expression = extract_js_prop_value(obj, "default")?;
    if !expression.starts_with('[') {
        return None;
    }
    let array = extract_balanced_block(expression, '[', ']')?;
    extract_js_array_values(array).into_iter().next()
}

fn js_array_items(array: &str) -> Vec<&str> {
    let inner = array
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(array);
    let mut items = Vec::new();
    let mut start = 0usize;
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (index, ch) in inner.char_indices() {
        if let Some(active) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == active {
                quote = None;
            }
            continue;
        }
        if matches!(ch, '\'' | '"' | '`') {
            quote = Some(ch);
        } else if matches!(ch, '[' | '{' | '(') {
            depth += 1;
        } else if matches!(ch, ']' | '}' | ')') {
            depth = depth.saturating_sub(1);
        } else if ch == ',' && depth == 0 {
            let item = inner[start..index].trim();
            if !item.is_empty() {
                items.push(item);
            }
            start = index + 1;
        }
    }
    let item = inner[start..].trim();
    if !item.is_empty() {
        items.push(item);
    }
    items
}

fn parse_js_string_literal(text: &str) -> Option<String> {
    let text = text.trim();
    let first_ch = text
        .chars()
        .next()
        .filter(|ch| matches!(ch, '\'' | '"' | '`'))?;
    let mut result = String::new();
    let mut escaped = false;
    for ch in text[first_ch.len_utf8()..].chars() {
        if escaped {
            match ch {
                'n' => result.push('\n'),
                't' => result.push('\t'),
                _ => result.push(ch),
            }
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == first_ch {
            return Some(result);
        } else {
            result.push(ch);
        }
    }
    None
}

fn options_expression(
    expression: &str,
    boot: &mut impl FnMut(&str) -> Option<Value>,
) -> Option<String> {
    if expression.starts_with("erpnext.financial_statements.get_accounting_dimension_options()") {
        return Some("\nCost Center\nProject".to_owned());
    }
    if !expression.starts_with("erpnext.get_presentation_currency_list()") {
        return None;
    }
    let docs = boot("/docs")?;
    let mut values = vec![String::new()];
    values.extend(docs.as_array()?.iter().filter_map(|doc| {
        (doc.get("doctype").and_then(Value::as_str) == Some(":Currency"))
            .then(|| {
                doc.get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned()
            })
            .filter(|name| !name.is_empty())
    }));
    Some(values.join("\n"))
}

fn report_filter_reference(expression: &str) -> Option<&str> {
    let argument = expression.trim()
        .strip_prefix("frappe.query_report.get_filter_value(")?
        .strip_suffix(')')?
        .trim();
    js_identifier(argument.trim_matches(['\'', '"']))
}

fn js_identifier(value: &str) -> Option<&str> {
    (!value.is_empty() && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_'))
        .then_some(value)
}

// Resolve a direct get_filter_value call or a local variable initialized by one.
fn link_filter_source<'a>(body: &'a str, expression: &'a str) -> Option<&'a str> {
    report_filter_reference(expression).or_else(|| {
        let variable = js_identifier(expression.trim())?;
        body.split(';').find_map(|statement| {
            let (binding, value) = statement.trim().split_once('=')?;
            let mut binding = binding.split_whitespace();
            if matches!(binding.next()?, "const" | "let" | "var")
                && binding.next() == Some(variable)
                && binding.next().is_none()
            {
                return report_filter_reference(value);
            }
            None
        })
    })
}

fn link_filter_callback<'a>(obj: &'a str, key: &str) -> Option<&'a str> {
    let callback = extract_js_prop_value(obj, key)?.trim_start_matches("function").trim_start();
    if !callback.starts_with('(') {
        return None;
    }
    let arguments = extract_balanced_block(callback, '(', ')')?;
    let rest = callback.get(arguments.len()..)?.trim_start();
    let body = rest.strip_prefix("=>").unwrap_or(rest).trim_start();
    if !body.starts_with('{') {
        return None;
    }
    let block = extract_balanced_block(body, '{', '}')?;
    block.get(1..block.len() - 1)
}

// Desk Link callbacks commonly return a filters object or an array of equality
// conditions. Restrict this parser to those declarative forms.
fn parse_link_get_query(obj: &str, target: &str) -> Option<Vec<ReportLinkFilter>> {
    let body = link_filter_callback(obj, "get_query")?;
    let result = body.split_once("return")?.1.trim_start();
    if !result.starts_with('{') {
        return None;
    }
    let result = extract_balanced_block(result, '{', '}')?;
    let filters = extract_js_prop_value(result, "filters")?;
    let definitions = if filters.starts_with('[') {
        let array = extract_balanced_block(filters, '[', ']')?;
        let mut rows = array[1..array.len() - 1].trim();
        let mut definitions = Vec::new();
        while !rows.is_empty() {
            let row = extract_balanced_block(rows, '[', ']')?;
            let mut parts = row[1..row.len() - 1].splitn(4, ',').map(str::trim);
            if parts.next()?.trim_matches(['\'', '"']) != target {
                return None;
            }
            let field = js_identifier(parts.next()?.trim_matches(['\'', '"']))?;
            if parts.next()?.trim_matches(['\'', '"']) != "=" {
                return None;
            }
            let source = link_filter_source(body, parts.next()?.trim_end_matches(','))?;
            definitions.push(ReportLinkFilter {
                field: field.into(),
                source: source.into(),
                omit_if_empty: false,
            });
            rows = rows[row.len()..].trim_start().trim_start_matches(',').trim_start();
        }
        definitions
    } else if filters.starts_with('{') {
        let map = extract_balanced_block(filters, '{', '}')?;
        map[1..map.len() - 1].split(',')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .map(|part| {
                let (field, expression) = part.split_once(':').unwrap_or((part, part));
                let field = js_identifier(field.trim().trim_matches(['\'', '"']))?;
                let source = link_filter_source(body, expression)?;
                Some(ReportLinkFilter {
                    field: field.into(),
                    source: source.into(),
                    omit_if_empty: false,
                })
            })
            .collect::<Option<_>>()?
    } else {
        return None;
    };
    Some(definitions)
}

// Stock Balance uses a MultiSelectList get_data callback with conditional
// spreads, so an unset company or warehouse type contributes no condition.
fn parse_link_get_data(obj: &str) -> Option<Vec<ReportLinkFilter>> {
    let body = link_filter_callback(obj, "get_data")?;
    let (bindings, call) = body.split_once("return frappe.db.get_link_options(")?;
    if call.split_once(')')?.0.rsplit_once(',')?.1.trim() != "filters" {
        return None;
    }
    let map = bindings.split_once("let filters")?.1.trim_start().strip_prefix('=')?.trim_start();
    let map = extract_balanced_block(map, '{', '}')?;
    map[1..map.len() - 1].split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(|part| {
            let spread = part.strip_prefix("...(")?.strip_suffix(')')?;
            let (variable, object) = spread.split_once("&&")?;
            let field = js_identifier(variable.trim())?;
            if object.trim().strip_prefix('{')?.strip_suffix('}')?.trim() != field {
                return None;
            }
            let source = link_filter_source(bindings, field)?;
            Some(ReportLinkFilter {
                field: field.into(),
                source: source.into(),
                omit_if_empty: true,
            })
        })
        .collect()
}

/// Evaluates the few `default:` JS expressions Desk report filters commonly use.
fn default_expression(
    expression: &str,
    fieldtype: &str,
    boot: &mut impl FnMut(&str) -> Option<Value>,
) -> Option<String> {
    if expression.starts_with("erpnext.utils.get_fiscal_year(frappe.datetime.get_today())")
        || expression
            .starts_with("erpnext.utils.get_fiscal_year(frappe.datetime.get_today(), false")
    {
        return boot("/current_fiscal_year/0")
            .and_then(|value| value.as_str().map(str::to_owned))
            .filter(|value| !value.is_empty());
    }
    if fieldtype == "Date" {
        if expression.starts_with("frappe.datetime.get_today()") {
            return Some("frappe.datetime.get_today()".to_owned());
        }
        // erpnext.utils.get_fiscal_year(frappe.datetime.get_today(), true)[1|2]:
        // Desk reads today's fiscal year; boot carries it as [name, start, end].
        if let Some(rest) = expression
            .strip_prefix("erpnext.utils.get_fiscal_year(frappe.datetime.get_today(), true)[")
        {
            let index = rest
                .split_once(']')?
                .0
                .trim()
                .parse::<usize>()
                .ok()
                .filter(|index| *index <= 2)?;
            return boot(&format!("/current_fiscal_year/{index}"))
                .and_then(|value| value.as_str().map(str::to_owned))
                .filter(|value| !value.is_empty());
        }
        if let Some(rest) =
            expression.strip_prefix("frappe.datetime.add_months(frappe.datetime.get_today(),")
        {
            let offset = rest.split_once(')')?.0.trim().parse::<i32>().ok()?;
            return Some(format!("frappe.datetime.add_months({offset})"));
        }
    }
    if fieldtype == "Check" {
        if let Some(expression) = expression.strip_prefix("frappe.boot.sysdefaults.") {
            let (key, branches) = expression.split_once('?')?;
            let key = key.trim();
            if key.is_empty()
                || !key
                    .bytes()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == b'_')
            {
                return None;
            }
            let (enabled, disabled) = branches.split_once(':')?;
            let disabled = disabled.split([',', '}']).next()?.trim();
            let enabled = enabled.trim();
            if !matches!(enabled, "0" | "1") || !matches!(disabled, "0" | "1") {
                return None;
            }
            let on = js_truthy(&boot(&format!("/sysdefaults/{key}"))?);
            return Some(if on { enabled } else { disabled }.to_owned());
        }
    }
    // frappe.defaults.get_user_default("Company") and friends.
    boot_string_default(boot, user_default_key(expression)?)
}

/// The key of a `frappe.defaults.get_user_default("key")` expression.
fn user_default_key(expression: &str) -> Option<&str> {
    let rest = expression.strip_prefix("frappe.defaults.get_user_default(")?.trim_start();
    let quote = rest.chars().next().filter(|ch| matches!(ch, '"' | '\''))?;
    let (key, _) = rest[1..].split_once(quote)?;
    (!key.is_empty() && key.bytes().all(|ch| ch.is_ascii_alphanumeric() || ch == b'_' || ch == b' ')).then_some(key)
}

/// Mirrors `frappe.defaults.get_user_default`: `boot.user.defaults[key]`, then the
/// scrubbed key ("Company" -> "company"); list values use their first entry. Desk
/// does not fall back to sysdefaults, so an empty user default stays empty.
fn boot_string_default(boot: &mut impl FnMut(&str) -> Option<Value>, key: &str) -> Option<String> {
    let scrubbed = key.to_ascii_lowercase().replace(' ', "_");
    [format!("/user/defaults/{key}"), format!("/user/defaults/{scrubbed}")]
        .iter()
        .filter_map(|pointer| boot(pointer))
        .map(|value| match value {
            Value::Array(values) => values.into_iter().next().unwrap_or(Value::Null),
            value => value,
        })
        .find_map(|value| value.as_str().map(str::to_owned).filter(|value| !value.is_empty()))
}

fn extract_js_prop(obj: &str, key: &str) -> Option<String> {
    for pattern in [
        format!("\"{key}\""),
        format!("'{key}'"),
        format!("{key}:"),
        format!("{key} :"),
    ] {
        let Some(pos) = obj.find(&pattern) else {
            continue;
        };
        let after_key = &obj[pos + pattern.len()..];
        let after_colon = if pattern.ends_with(':') {
            after_key
        } else {
            let Some(colon) = after_key.find(':') else {
                continue;
            };
            &after_key[colon + 1..]
        };
        let trimmed = after_colon.trim_start();
        // Handle Frappe `__("Label")` wrapper
        let unwrapped = if let Some(inner) = trimmed.strip_prefix("__(") {
            inner.trim_start()
        } else {
            trimmed
        };
        if let Some(first_ch) = unwrapped.chars().next() {
            if first_ch == '"' || first_ch == '\'' {
                let mut result = String::new();
                let mut escaped = false;
                for ch in unwrapped[first_ch.len_utf8()..].chars() {
                    if escaped {
                        match ch {
                            'n' => result.push('\n'),
                            't' => result.push('\t'),
                            _ => result.push(ch),
                        }
                        escaped = false;
                    } else if ch == '\\' {
                        escaped = true;
                    } else if ch == first_ch {
                        return Some(result);
                    } else {
                        result.push(ch);
                    }
                }
            }
        }
    }
    None
}

fn extract_js_prop_value<'a>(obj: &'a str, key: &str) -> Option<&'a str> {
    for pattern in [
        format!("\"{key}\""),
        format!("'{key}'"),
        format!("{key}:"),
        format!("{key} :"),
    ] {
        let Some(pos) = obj.find(&pattern) else {
            continue;
        };
        let after_key = &obj[pos + pattern.len()..];
        let after_colon = if pattern.ends_with(':') {
            after_key
        } else {
            let Some(colon) = after_key.find(':') else {
                continue;
            };
            &after_key[colon + 1..]
        };
        return Some(after_colon.trim_start());
    }
    None
}

fn extract_js_scalar_prop(obj: &str, key: &str) -> Option<String> {
    let token = extract_js_prop_value(obj, key)?
        .split(|ch: char| matches!(ch, ',' | '}' | ']' | ')') || ch.is_whitespace())
        .next()?;
    (matches!(token, "true" | "false") || token.parse::<f64>().is_ok())
        .then(|| token.to_owned())
}

fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64().is_some_and(|value| value != 0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn extract_js_bool_prop(obj: &str, key: &str) -> bool {
    for pattern in [format!("\"{key}\""), format!("'{key}'"), format!("{key}:")] {
        let Some(pos) = obj.find(&pattern) else {
            continue;
        };
        let after = &obj[pos + pattern.len()..];
        let after_colon = if pattern.ends_with(':') {
            after
        } else {
            match after.find(':') {
                Some(c) => &after[c + 1..],
                None => continue,
            }
        };
        let token = after_colon
            .trim_start()
            .split(|c: char| c == ',' || c == '}' || c.is_whitespace())
            .next()
            .unwrap_or_default();
        if token == "1" || token == "true" {
            return true;
        }
    }
    false
}

/// Parses a single Frappe report column (either JSON object or `"Label:Fieldtype/Options:Width"` string).
pub fn parse_report_column(raw: &Value, index: usize) -> ReportColumn {
    if let Some(spec) = raw.as_str() {
        let parts: Vec<&str> = spec.split(':').collect();
        let label = parts
            .first()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("Column {}", index + 1));
        let type_and_opt = parts.get(1).map(|s| s.trim()).unwrap_or("Data");
        let (fieldtype, options) = match type_and_opt.split_once('/') {
            Some((ft, opt)) => (ft.trim().to_owned(), opt.trim().to_owned()),
            None => (
                if type_and_opt.is_empty() {
                    "Data".to_owned()
                } else {
                    type_and_opt.to_owned()
                },
                String::new(),
            ),
        };
        let width = parts
            .get(2)
            .and_then(|s| s.trim().parse::<f32>().ok())
            .unwrap_or(0.0);
        let fieldname = slugify_fieldname(&label, index);
        return ReportColumn {
            fieldname,
            label,
            fieldtype,
            options,
            width,
            hidden: false,
        };
    }

    let fieldname = raw
        .get("fieldname")
        .or_else(|| raw.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("col_{index}"));
    let label = raw
        .get("label")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| humanize_fieldname(&fieldname));
    let fieldtype = raw
        .get("fieldtype")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Data")
        .to_owned();
    let options = raw
        .get("options")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let width = raw
        .get("width")
        .and_then(|v| {
            v.as_f64()
                .map(|n| n as f32)
                .or_else(|| v.as_str().and_then(|s| s.trim_end_matches("px").parse::<f32>().ok()))
        })
        .unwrap_or(0.0);
    let hidden = raw.get("hidden").map(value_as_bool).unwrap_or(false);

    ReportColumn {
        fieldname,
        label,
        fieldtype,
        options,
        width,
        hidden,
    }
}

/// Parses a `frappe.desk.query_report.run` response payload into a normalized `ReportResult`.
pub fn parse_query_report_response(report_name: &str, payload: &Value) -> ReportResult {
    let visible_columns: Vec<(usize, ReportColumn)> = payload
        .get("columns")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .enumerate()
                .map(|(i, col)| (i, parse_report_column(col, i)))
                .filter(|(_, col)| !col.hidden)
                .collect()
        })
        .unwrap_or_default();

    let columns: Vec<_> = visible_columns.iter().map(|(_, column)| column.clone()).collect();
    let skip_total_row = payload
        .get("skip_total_row")
        .map(value_as_bool)
        .unwrap_or(false);
    let add_total_row = payload
        .get("add_total_row")
        .map(value_as_bool)
        .unwrap_or(false);

    let raw_rows = payload
        .get("result")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let total_raw_count = raw_rows.len();

    let mut rows = Vec::with_capacity(total_raw_count);
    for (row_idx, raw_row) in raw_rows.iter().enumerate() {
        let is_last = row_idx + 1 == total_raw_count;
        if let Some(obj) = raw_row.as_object() {
            if obj.is_empty() {
                continue;
            }
            let indent = obj
                .get("indent")
                .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f.max(0.0) as u64)))
                .unwrap_or(0) as u32;
            let explicit_total = obj
                .get("is_total_row")
                .or_else(|| obj.get("_is_total"))
                .map(value_as_bool)
                .unwrap_or(false);
            let bold = obj.get("bold").map(value_as_bool).unwrap_or(false) || explicit_total;
            let values: Vec<Value> = columns
                .iter()
                .map(|col| obj.get(&col.fieldname).cloned().unwrap_or(Value::Null))
                .collect();
            let inferred_total = is_last
                && !skip_total_row
                && add_total_row
                && is_likely_total_label(values.first());
            let is_total_row = explicit_total || inferred_total;
            rows.push(ReportRow {
                source_index: row_idx,
                values,
                indent,
                is_total_row,
                bold: bold || is_total_row,
            });
        } else if let Some(arr) = raw_row.as_array() {
            let mut values = Vec::with_capacity(columns.len());
            for (index, _) in &visible_columns {
                values.push(arr.get(*index).cloned().unwrap_or(Value::Null));
            }
            let is_total_row =
                is_last && !skip_total_row && (add_total_row || is_likely_total_label(values.first()));
            rows.push(ReportRow {
                source_index: row_idx,
                values,
                indent: 0,
                is_total_row,
                bold: is_total_row,
            });
        }
    }

    let report_summary = parse_report_summary(payload.get("report_summary"));
    let chart = if raw_rows.is_empty() {
        None
    } else if matches!(report_name, "First Response Time for Issues" | "First Response Time for Opportunity") {
        Some(ReportChart {
            chart_type: "line".into(),
            title: String::new(),
            colors: Vec::new(),
            options: [("type".into(), json!("line")), ("tooltipOptions".into(), json!({}))].into_iter().collect(),
            labels: raw_rows.iter().map(|row| value_to_plain_string(&row["creation_date"])).collect(),
            datasets: vec![ReportChartDataset {
                name: "First Response Time".into(),
                values: raw_rows.iter().map(|row| chart_number(&row["first_response_time"])).collect(),
            }],
        })
    } else {
        parse_report_chart(payload.get("chart"))
    };
    let execution_time = payload.get("execution_time").and_then(Value::as_f64);
    let message = payload
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    ReportResult {
        report_name: report_name.to_owned(),
        columns,
        rows,
        report_summary,
        chart,
        skip_total_row,
        add_total_row,
        execution_time,
        message,
    }
}

/// Parses a `frappe.desk.reportview.get` response payload into a `ReportResult` for Report Builder.
pub fn parse_report_builder_response(
    report_name: &str,
    payload: &Value,
    add_totals_row: bool,
) -> ReportResult {
    let keys: Vec<String> = payload
        .get("keys")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();

    let raw_values = payload
        .get("values")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let columns: Vec<ReportColumn> = keys
        .iter()
        .enumerate()
        .map(|(col_idx, key)| {
            let inferred_type = infer_column_fieldtype(key, &raw_values, col_idx);
            ReportColumn {
                fieldname: key.clone(),
                label: humanize_fieldname(key),
                fieldtype: inferred_type,
                options: String::new(),
                width: 0.0,
                hidden: false,
            }
        })
        .collect();

    let row_count = raw_values.len();
    let mut rows = Vec::with_capacity(row_count);
    for (row_idx, raw) in raw_values.iter().enumerate() {
        let Some(arr) = raw.as_array() else {
            continue;
        };
        let values: Vec<Value> = (0..columns.len())
            .map(|c| arr.get(c).cloned().unwrap_or(Value::Null))
            .collect();
        let is_total_row = add_totals_row && row_idx + 1 == row_count;
        rows.push(ReportRow {
            source_index: 0,
            values,
            indent: 0,
            is_total_row,
            bold: is_total_row,
        });
    }

    ReportResult {
        report_name: report_name.to_owned(),
        columns,
        rows,
        report_summary: Vec::new(),
        chart: None,
        skip_total_row: !add_totals_row,
        add_total_row: add_totals_row,
        execution_time: None,
        message: None,
    }
}

fn infer_column_fieldtype(fieldname: &str, raw_rows: &[Value], col_idx: usize) -> String {
    let lower = fieldname.to_ascii_lowercase();
    if lower.contains("amount")
        || lower.contains("total")
        || lower.contains("rate")
        || lower.contains("balance")
        || lower.contains("debit")
        || lower.contains("credit")
        || lower.contains("price")
    {
        return "Currency".to_owned();
    }
    if lower.contains("date") && !lower.contains("update") {
        return "Date".to_owned();
    }
    if lower.contains("qty") || lower.contains("quantity") || lower.contains("percent") {
        return "Float".to_owned();
    }
    for row in raw_rows.iter().take(10) {
        if let Some(cell) = row.as_array().and_then(|arr| arr.get(col_idx)) {
            if cell.is_null() {
                continue;
            }
            if cell.is_i64() || cell.is_u64() {
                return "Int".to_owned();
            }
            if cell.is_f64() {
                return "Float".to_owned();
            }
            if cell.is_string() {
                return "Data".to_owned();
            }
        }
    }
    "Data".to_owned()
}

fn parse_report_summary(raw: Option<&Value>) -> Vec<ReportSummaryItem> {
    let Some(items) = raw.and_then(Value::as_array) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let label = item
                .get("label")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())?
                .to_owned();
            let value = item.get("value").cloned().unwrap_or(Value::Null);
            let datatype = item
                .get("datatype")
                .and_then(Value::as_str)
                .unwrap_or("Data")
                .to_owned();
            let currency = item
                .get("currency")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let indicator = item
                .get("indicator")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let formatted_value = value_to_plain_string(&value);
            Some(ReportSummaryItem {
                label,
                value,
                formatted_value,
                datatype,
                currency,
                indicator,
            })
        })
        .collect()
}

fn parse_report_chart(raw: Option<&Value>) -> Option<ReportChart> {
    let obj = raw?.as_object()?;
    let data = obj.get("data")?.as_object()?;
    let labels: Vec<String> = data
        .get("labels")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().map(value_to_plain_string).collect())
        .unwrap_or_default();
    let datasets: Vec<ReportChartDataset> = data
        .get("datasets")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|ds| {
                    let name = ds
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let values = ds
                        .get("values")
                        .and_then(Value::as_array)
                        .map(|vals| {
                            vals.iter()
                                .map(chart_number)
                                .collect()
                        })
                        .unwrap_or_default();
                    ReportChartDataset { name, values }
                })
                .collect()
        })
        .unwrap_or_default();

    if labels.is_empty() || datasets.is_empty() {
        return None;
    }

    let chart_type = obj
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("bar")
        .to_owned();
    let mut options = obj.clone();
    options.remove("data");
    Some(ReportChart {
        chart_type,
        title: obj.get("title").and_then(Value::as_str).unwrap_or_default().to_owned(),
        colors: obj.get("colors").and_then(Value::as_array).into_iter().flatten()
            .map(|color| color.as_str().unwrap_or_default().to_owned()).collect(),
        options,
        labels,
        datasets,
    })
}

fn chart_number(value: &Value) -> f64 {
    value.as_f64()
        .or_else(|| value.as_str().and_then(|number| number.parse().ok()))
        .filter(|number| number.is_finite())
        .unwrap_or_default()
}

/// Formats a `ReportResult` as an RFC 4180 CSV string (UTF-8).
pub fn format_report_csv(report: &ReportResult) -> String {
    let mut out = String::new();
    for (idx, col) in report.columns.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str(&csv_escape(&col.label));
    }
    out.push_str("\r\n");

    for row in &report.rows {
        for (idx, val) in row.values.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            let mut text = value_to_plain_string(val);
            if idx == 0 && row.indent > 0 {
                text = format!("{}{}", "  ".repeat(row.indent as usize), text);
            }
            out.push_str(&csv_escape(&text));
        }
        out.push_str("\r\n");
    }
    out
}

/// Formats a `ReportResult` as an Excel-compatible TSV string (tab-delimited, safe formula quoting).
pub fn format_report_tsv(report: &ReportResult) -> String {
    let mut out = String::new();
    for (idx, col) in report.columns.iter().enumerate() {
        if idx > 0 {
            out.push('\t');
        }
        out.push_str(&tsv_escape(&col.label));
    }
    out.push_str("\r\n");

    for row in &report.rows {
        for (idx, val) in row.values.iter().enumerate() {
            if idx > 0 {
                out.push('\t');
            }
            let mut text = value_to_plain_string(val);
            if idx == 0 && row.indent > 0 {
                text = format!("{}{}", "  ".repeat(row.indent as usize), text);
            }
            out.push_str(&tsv_escape(&text));
        }
        out.push_str("\r\n");
    }
    out
}

/// Writes a `ReportResult` directly to disk as RFC 4180 CSV (with UTF-8 BOM for Excel compatibility).
/// Returns the number of data rows written.
pub fn export_report_csv(report: &ReportResult, path: &Path) -> ReportApiResult<usize> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let file = File::create(path)?;
    let mut writer = BufWriter::new(file);
    // Write UTF-8 BOM so Excel on Windows detects UTF-8 (including Myanmar / Unicode scripts) automatically.
    writer.write_all(&[0xEF, 0xBB, 0xBF])?;
    writer.write_all(format_report_csv(report).as_bytes())?;
    writer.flush()?;
    Ok(report.rows.len())
}

/// Writes a `ReportResult` directly to disk as Excel-compatible UTF-8 BOM TSV.
/// Returns the number of data rows written.
pub fn export_report_tsv(report: &ReportResult, path: &Path) -> ReportApiResult<usize> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let file = File::create(path)?;
    let mut writer = BufWriter::new(file);
    writer.write_all(&[0xEF, 0xBB, 0xBF])?;
    writer.write_all(format_report_tsv(report).as_bytes())?;
    writer.flush()?;
    Ok(report.rows.len())
}

fn csv_escape(field: &str) -> String {
    let needs_quotes = field.contains(',')
        || field.contains('"')
        || field.contains('\n')
        || field.contains('\r');
    if needs_quotes {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_owned()
    }
}

fn tsv_escape(field: &str) -> String {
    let cleaned = field.replace('\r', " ").replace('\n', " ");
    if cleaned.contains('\t') || cleaned.contains('"') {
        format!("\"{}\"", cleaned.replace('"', "\"\""))
    } else {
        cleaned
    }
}

fn value_as_bool(value: &Value) -> bool {
    match value {
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_i64().map(|v| v != 0).unwrap_or(false),
        Value::String(s) => matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"),
        _ => false,
    }
}

fn value_to_plain_string(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(b) => if *b { "1" } else { "0" }.to_owned(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn is_likely_total_label(first_cell: Option<&Value>) -> bool {
    let Some(text) = first_cell.and_then(Value::as_str) else {
        return false;
    };
    let lower = text.trim().to_ascii_lowercase();
    lower == "total" || lower.starts_with("total ") || lower.contains("'total'")
}

fn humanize_fieldname(fieldname: &str) -> String {
    fieldname
        .split(['_', ' '])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn slugify_fieldname(label: &str, index: usize) -> String {
    let slug: String = label
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    let compact: String = slug
        .split('_')
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("_");
    if compact.is_empty() {
        format!("col_{index}")
    } else {
        compact
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_legacy_string_and_object_columns() {
        let legacy = parse_report_column(&json!("Item Code:Link/Item:140"), 0);
        assert_eq!(legacy.fieldname, "item_code");
        assert_eq!(legacy.label, "Item Code");
        assert_eq!(legacy.fieldtype, "Link");
        assert_eq!(legacy.options, "Item");
        assert_eq!(legacy.width, 140.0);
        assert!(!legacy.is_numeric());

        let obj = parse_report_column(
            &json!({
                "fieldname": "closing_balance",
                "label": "Closing Balance",
                "fieldtype": "Currency",
                "options": "currency",
                "width": 160
            }),
            1,
        );
        assert_eq!(obj.fieldname, "closing_balance");
        assert!(obj.is_numeric());
        assert_eq!(obj.width, 160.0);
    }

    #[test]
    fn parses_query_report_response_with_summary_chart_and_indent() {
        let payload = json!({
            "columns": [
                {"fieldname": "account", "label": "Account", "fieldtype": "Link", "options": "Account", "width": 240},
                {"fieldname": "debit", "label": "Debit", "fieldtype": "Currency", "width": 130},
                {"fieldname": "credit", "label": "Credit", "fieldtype": "Currency", "width": 130}
            ],
            "result": [
                {"account": "Assets", "debit": 1000.0, "credit": 0.0, "indent": 0, "bold": 1},
                {"account": "Cash In Hand", "debit": 1000.0, "credit": 0.0, "indent": 1},
                {},
                {"account": "Total", "debit": 1000.0, "credit": 0.0, "is_total_row": 1}
            ],
            "report_summary": [
                {"label": "Total Debit", "value": 1000.0, "datatype": "Currency", "currency": "MMK", "indicator": "Green"}
            ],
            "chart": {
                "type": "bar",
                "data": {
                    "labels": ["Assets"],
                    "datasets": [{"name": "Debit", "values": [1000.0]}]
                }
            },
            "skip_total_row": 0,
            "add_total_row": 1,
            "execution_time": 0.042
        });

        let parsed = parse_query_report_response("Trial Balance", &payload);
        assert_eq!(parsed.report_name, "Trial Balance");
        assert_eq!(parsed.columns.len(), 3);
        assert_eq!(parsed.rows.len(), 3);
        assert_eq!(parsed.rows[0].indent, 0);
        assert!(parsed.rows[0].bold);
        assert_eq!(parsed.rows[1].indent, 1);
        assert!(parsed.rows[2].is_total_row);
        assert_eq!(parsed.report_summary.len(), 1);
        assert_eq!(parsed.report_summary[0].indicator, "Green");
        assert!(parsed.chart.is_some());
        assert_eq!(parsed.chart.as_ref().unwrap().chart_type, "bar");
        assert_eq!(parsed.execution_time, Some(0.042));
    }

    #[test]
    fn parses_report_builder_matrix_response() {
        let payload = json!({
            "keys": ["name", "customer_name", "grand_total"],
            "values": [
                ["SINV-0001", "Acme Co", 12500.5],
                ["SINV-0002", "Beta Ltd", 7500.0],
                ["Total", "", 20000.5]
            ]
        });
        let result = parse_report_builder_response("Sales Invoice Report", &payload, true);
        assert_eq!(result.columns.len(), 3);
        assert_eq!(result.columns[2].fieldtype, "Currency");
        assert!(result.columns[2].is_numeric());
        assert_eq!(result.rows.len(), 3);
        assert!(!result.rows[0].is_total_row);
        assert!(result.rows[2].is_total_row);
    }

    #[test]
    fn parses_link_search_dependencies_from_report_callbacks() {
        let filters = parse_script_report_filters(r#"
            filters: [
                {
                    fieldname: "warehouse",
                    fieldtype: "Link",
                    options: "Warehouse",
                    get_query: function () {
                        var company = frappe.query_report.get_filter_value("company");
                        return { filters: [["Warehouse", "company", "=", company]] };
                    },
                },
                {
                    fieldname: "warehouse_list",
                    fieldtype: "MultiSelectList",
                    options: "Warehouse",
                    get_data: (txt) => {
                        let warehouse_type = frappe.query_report.get_filter_value("warehouse_type");
                        let company = frappe.query_report.get_filter_value("company");
                        let filters = {
                            ...(warehouse_type && { warehouse_type }),
                            ...(company && { company }),
                        };
                        return frappe.db.get_link_options("Warehouse", txt, filters);
                    },
                },
                {
                    fieldname: "account",
                    fieldtype: "Link",
                    options: "Account",
                    get_query: () => {
                        return { filters: { company: frappe.query_report.get_filter_value("company") } };
                    },
                },
            ]
        "#, |_| None);
        let dependencies = |index: usize| filters[index].link_search_filters.iter()
            .map(|filter| (filter.field.as_str(), filter.source.as_str(), filter.omit_if_empty))
            .collect::<Vec<_>>();
        assert_eq!(dependencies(0), [("company", "company", false)]);
        assert_eq!(dependencies(1), [
            ("warehouse_type", "warehouse_type", true),
            ("company", "company", true),
        ]);
        assert_eq!(dependencies(2), [("company", "company", false)]);
    }

    #[test]
    fn parses_report_list_and_script_filters() {
        let list_payload = json!({
            "keys": ["name", "ref_doctype", "report_type", "module", "is_standard", "disabled", "add_total_row"],
            "values": [
                ["General Ledger", "GL Entry", "Script Report", "Accounts", "Yes", 0, 1],
                ["Stock Balance", "Stock Ledger Entry", "Script Report", "Stock", "Yes", 0, 1]
            ]
        });
        let reports = parse_report_list_response(&list_payload);
        assert_eq!(reports.len(), 2);
        assert_eq!(reports[0].name, "General Ledger");
        assert!(reports[0].add_total_row);

        let js = r#"
frappe.query_reports["Stock Balance"] = {
    "filters": [
        {
            "fieldname": "company",
            "label": __("Company"),
            "fieldtype": "Link",
            "options": "Company",
            "reqd": 1
        },
        {
            "fieldname": "from_date",
            "label": __("From Date"),
            "fieldtype": "Date",
            "default": "2026-01-01"
        },
        {
            "fieldname": "show_variant_attributes",
            "label": __("Show Variant Attributes"),
            "fieldtype": "Check"
        }
    ]
};
"#;
        let filters = parse_script_report_filters(js, |_| None);
        assert_eq!(filters.len(), 3);
        assert_eq!(filters[0].fieldname, "company");
        assert_eq!(filters[0].options, "Company");
        assert!(filters[0].mandatory);
        assert_eq!(filters[1].default_value, "2026-01-01");
        assert_eq!(filters[2].fieldtype, "Check");
    }

    #[test]
    fn parses_scalar_and_site_dependent_check_defaults() {
        let js = r#"
frappe.query_reports["General Ledger"] = {
    filters: [
        {
            fieldname: "company",
            label: __("Company"),
            fieldtype: "Link",
            options: "Company",
            default: frappe.defaults.get_user_default("Company"),
            reqd: 1,
        },
        {
            fieldname: "categorize_by",
            label: __("Categorize by"),
            fieldtype: "Select",
            default: "Categorize by Voucher (Consolidated)",
        },
        {
            fieldname: "include_default_book_entries",
            label: __("Include Default FB Entries"),
            fieldtype: "Check",
            default: 1,
        },
        {
            fieldname: "show_details",
            label: __("Show Details"),
            fieldtype: "Check",
            default: true,
        },
        {
            fieldname: "include_dimensions",
            fieldtype: "Check",
            default: frappe.boot.sysdefaults.disable_include_dimensions ? 0 : 1,
        }
    ]
};
"#;
        // Company reads the (empty) user default; the Check reads its sysdefault.
        let filters = parse_script_report_filters(js, |pointer| {
            (pointer == "/sysdefaults/disable_include_dimensions").then(|| json!(0))
        });
        assert_eq!(filters.len(), 5);
        assert_eq!(filters[0].default_value, "");
        assert_eq!(
            filters[1].default_value,
            "Categorize by Voucher (Consolidated)"
        );
        assert_eq!(filters[2].default_value, "1");
        assert_eq!(filters[3].default_value, "true");
        assert_eq!(filters[4].default_value, "1");
        assert_eq!(
            parse_script_report_filters(js, |pointer| pointer.starts_with("/sysdefaults/disable").then(|| json!(1)))[4].default_value,
            "0"
        );
    }

    #[test]
    fn fiscal_year_and_user_default_filters_read_boot() {
        let js = r#"
frappe.query_reports["Gross Profit"] = {
    filters: [
        { fieldname: "company", label: __("Company"), fieldtype: "Link", options: "Company",
          default: frappe.defaults.get_user_default("Company"), reqd: 1 },
        { fieldname: "from_date", label: __("From Date"), fieldtype: "Date",
          default: erpnext.utils.get_fiscal_year(frappe.datetime.get_today(), true)[1], reqd: 1 },
        { fieldname: "to_date", label: __("To Date"), fieldtype: "Date",
          default: erpnext.utils.get_fiscal_year(frappe.datetime.get_today(), true)[2], reqd: 1 },
    ]
};
"#;
        let boot = json!({
            "current_fiscal_year": ["2026", "2026-01-01", "2026-12-31"],
            "sysdefaults": {"company": "Ignored Co"},
            "user": {"defaults": {"company": ["Khit Me Distribution", "Other Co"]}},
        });
        let filters = parse_script_report_filters(js, |pointer| boot.pointer(pointer).cloned());
        let defaults: Vec<_> = filters.iter().map(|filter| filter.default_value.as_str()).collect();
        assert_eq!(defaults, ["Khit Me Distribution", "2026-01-01", "2026-12-31"]);
        // Like Desk, an empty user default stays empty: no sysdefaults fallback.
        let boot = json!({"sysdefaults": {"company": "Ignored Co"}, "user": {"defaults": {"company": ""}}});
        let filters = parse_script_report_filters(js, |pointer| boot.pointer(pointer).cloned());
        assert_eq!(filters[0].default_value, "");
        // No boot data: defaults stay empty instead of leaking the JS expression.
        let filters = parse_script_report_filters(js, |_| None);
        assert!(filters.iter().all(|filter| filter.default_value.is_empty()));
    }

    #[test]
    fn parses_fiscal_year_response_shapes() {
        let object = json!({
            "name": "2026",
            "year_start_date": "2026-01-01",
            "year_end_date": "2026-12-31"
        });
        assert_eq!(
            parse_fiscal_year_response(&object),
            Some(FiscalYearRange {
                name: "2026".to_owned(),
                start_date: "2026-01-01".to_owned(),
                end_date: "2026-12-31".to_owned(),
            })
        );

        let tuple = json!(["2025-26", "2025-04-01", "2026-03-31"]);
        assert_eq!(
            parse_fiscal_year_response(&tuple).map(|range| range.start_date),
            Some("2025-04-01".to_owned())
        );

        let wrapped_object = json!([{
            "name": "2026",
            "year_start_date": "2026-01-01",
            "year_end_date": "2026-12-31"
        }]);
        assert_eq!(
            parse_fiscal_year_response(&wrapped_object).map(|range| range.end_date),
            Some("2026-12-31".to_owned())
        );
    }

    #[test]
    fn financial_statement_reports_inherit_real_erpnext_filters() {
        const FINANCIAL_STATEMENTS: &str =
            include_str!("testdata/financial_reports/financial_statements.js");
        const PROFIT_AND_LOSS: &str =
            include_str!("testdata/financial_reports/profit_and_loss_statement.js");
        const BALANCE_SHEET: &str = include_str!("testdata/financial_reports/balance_sheet.js");
        const CASH_FLOW: &str = include_str!("testdata/financial_reports/cash_flow.js");
        const CONSOLIDATED: &str =
            include_str!("testdata/financial_reports/consolidated_financial_statement.js");

        let boot = json!({
            "current_fiscal_year": ["2026", "2026-01-01", "2026-12-31"],
            "user": {"defaults": {"company": "Khitmee Distribution"}},
            "docs": [
                {"doctype": ":Currency", "name": "MMK"},
                {"doctype": ":Currency", "name": "USD"},
                {"doctype": ":Company", "name": "Khitmee Distribution"}
            ]
        });
        let parse = |script| {
            parse_script_report_filters_with_inheritance(
                script,
                Some(FINANCIAL_STATEMENTS),
                |pointer| boot.pointer(pointer).cloned(),
            )
        };

        let filters = parse(PROFIT_AND_LOSS);
        let names: Vec<_> = filters
            .iter()
            .map(|filter| filter.fieldname.as_str())
            .collect();
        assert_eq!(
            names,
            [
                "company",
                "finance_book",
                "filter_based_on",
                "period_start_date",
                "period_end_date",
                "from_fiscal_year",
                "to_fiscal_year",
                "periodicity",
                "presentation_currency",
                "cost_center",
                "project",
                "group_by_dimension",
                "report_template",
                "show_account_details",
                "selected_view",
                "accumulated_values",
                "include_default_book_entries",
                "show_zero_values"
            ]
        );
        let by_name = |name: &str| {
            filters
                .iter()
                .find(|filter| filter.fieldname == name)
                .unwrap()
        };
        assert_eq!(by_name("company").default_value, "Khitmee Distribution");
        assert!(by_name("company").mandatory);
        assert_eq!(by_name("filter_based_on").default_value, "Fiscal Year");
        assert_eq!(
            by_name("filter_based_on").options,
            "Fiscal Year\nDate Range"
        );
        assert_eq!(by_name("from_fiscal_year").default_value, "2026");
        assert_eq!(by_name("to_fiscal_year").default_value, "2026");
        assert_eq!(by_name("period_start_date").default_value, "2026-01-01");
        assert_eq!(by_name("period_end_date").default_value, "2026-12-31");
        assert_eq!(by_name("periodicity").default_value, "Yearly");
        assert_eq!(
            by_name("periodicity").options,
            "Monthly\nQuarterly\nHalf-Yearly\nYearly"
        );
        assert_eq!(by_name("presentation_currency").options, "\nMMK\nUSD");
        assert_eq!(
            by_name("period_start_date").depends_on,
            "eval:doc.filter_based_on == 'Date Range'"
        );
        assert_eq!(
            by_name("period_start_date").mandatory_depends_on,
            "eval:doc.filter_based_on == 'Date Range'"
        );
        assert_eq!(
            by_name("from_fiscal_year").depends_on,
            "eval:doc.filter_based_on == 'Fiscal Year'"
        );
        assert_eq!(by_name("selected_view").options, "Report\nGrowth\nMargin");
        assert_eq!(by_name("selected_view").default_value, "Report");

        assert_eq!(
            accounting_dimension_insertion_index(PROFIT_AND_LOSS),
            Some(10)
        );
        let mut with_dimensions = filters.clone();
        apply_accounting_dimension_filters(
            &mut with_dimensions,
            &[
                json!({"fieldname": "department", "label": "Department", "document_type": "Department"}),
            ],
            10,
        );
        assert_eq!(with_dimensions[10].fieldname, "department");
        assert_eq!(with_dimensions[10].fieldtype, "MultiSelectList");
        assert_eq!(with_dimensions[10].options, "Department");
        assert_eq!(
            with_dimensions
                .iter()
                .find(|filter| filter.fieldname == "group_by_dimension")
                .unwrap()
                .options,
            "\nCost Center\nProject\nDepartment"
        );

        let balance_sheet = parse(BALANCE_SHEET);
        assert!(balance_sheet
            .iter()
            .any(|filter| filter.fieldname == "presentation_currency"));
        assert!(balance_sheet
            .iter()
            .any(|filter| filter.fieldname == "show_zero_values"));

        let cash_flow = parse(CASH_FLOW);
        assert!(!cash_flow
            .iter()
            .any(|filter| filter.fieldname == "presentation_currency"));
        assert!(cash_flow
            .iter()
            .any(|filter| filter.fieldname == "cost_center"));
        assert!(cash_flow
            .iter()
            .any(|filter| filter.fieldname == "show_opening_and_closing_balance"));

        let consolidated =
            parse_script_report_filters(CONSOLIDATED, |pointer| boot.pointer(pointer).cloned());
        let consolidated_by_name = |name: &str| {
            consolidated
                .iter()
                .find(|filter| filter.fieldname == name)
                .unwrap()
        };
        assert_eq!(
            consolidated_by_name("filter_based_on").default_value,
            "Fiscal Year"
        );
        assert_eq!(
            consolidated_by_name("from_fiscal_year").default_value,
            "2026"
        );
        assert_eq!(consolidated_by_name("to_fiscal_year").default_value, "2026");
        assert!(consolidated_by_name("period_start_date").hidden);
        assert_eq!(
            consolidated_by_name("report").default_value,
            "Balance Sheet"
        );
    }

    #[test]
    fn exports_csv_and_tsv_to_disk_with_escaping_and_indent() {
        let report = ReportResult {
            report_name: "Sales, Summary".to_owned(),
            columns: vec![
                ReportColumn {
                    fieldname: "account".to_owned(),
                    label: "Account".to_owned(),
                    fieldtype: "Data".to_owned(),
                    options: String::new(),
                    width: 200.0,
                    hidden: false,
                },
                ReportColumn {
                    fieldname: "amount".to_owned(),
                    label: "Amount".to_owned(),
                    fieldtype: "Currency".to_owned(),
                    options: String::new(),
                    width: 120.0,
                    hidden: false,
                },
            ],
            rows: vec![
                ReportRow {
                    source_index: 0,
                    values: vec![json!("Sales, \"Domestic\""), json!(1500.25)],
                    indent: 0,
                    is_total_row: false,
                    bold: false,
                },
                ReportRow {
                    source_index: 0,
                    values: vec![json!("Retail"), json!(500.0)],
                    indent: 2,
                    is_total_row: false,
                    bold: false,
                },
            ],
            report_summary: Vec::new(),
            chart: None,
            skip_total_row: false,
            add_total_row: false,
            execution_time: None,
            message: None,
        };

        let dir = std::env::temp_dir().join("khitmee_report_export_test");
        let csv_path = dir.join("summary.csv");
        let tsv_path = dir.join("summary.tsv");

        let csv_rows = export_report_csv(&report, &csv_path).expect("csv export succeeds");
        let tsv_rows = export_report_tsv(&report, &tsv_path).expect("tsv export succeeds");
        assert_eq!(csv_rows, 2);
        assert_eq!(tsv_rows, 2);

        let csv_bytes = std::fs::read(&csv_path).expect("read csv");
        assert_eq!(&csv_bytes[..3], &[0xEF, 0xBB, 0xBF]);
        let csv_text = std::str::from_utf8(&csv_bytes[3..]).expect("utf8 csv");
        assert!(csv_text.contains("\"Sales, \"\"Domestic\"\"\",1500.25"));
        assert!(csv_text.contains("    Retail,500.0"));

        let tsv_bytes = std::fs::read(&tsv_path).expect("read tsv");
        assert_eq!(&tsv_bytes[..3], &[0xEF, 0xBB, 0xBF]);
        let tsv_text = std::str::from_utf8(&tsv_bytes[3..]).expect("utf8 tsv");
        assert!(tsv_text.contains("Account\tAmount"));
        assert!(tsv_text.contains("    Retail\t500.0"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
