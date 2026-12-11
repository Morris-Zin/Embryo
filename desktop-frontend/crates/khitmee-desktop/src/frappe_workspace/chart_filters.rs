use crate::frappe_write::state::{coerce_field_json_value, json_value_to_display_string, DialogFieldSpec};
use khitmee_erp::{
    report::{dashboard_filter_definitions, parse_query_report_response, DashboardFilterDef},
    views::parse_dashboard_chart_response,
    workspace::{WorkspaceChart, WorkspaceChartSource},
    ErpClient, ErpResult,
};
use serde_json::{json, Value};

const SETTINGS: &str = "frappe.desk.doctype.dashboard_settings.dashboard_settings";
const SOURCE: &str = "frappe.desk.doctype.dashboard_chart_source.dashboard_chart_source.get_config";

pub(super) fn chart_settings(client: &ErpClient, user: &str) -> ErpResult<Option<Value>> {
    let rows = client.get_method("frappe.desk.reportview.get_list", &[
        ("doctype", "Dashboard Settings"), ("filters", &json!({"name": user}).to_string()),
        ("fields", r#"["*"]"#), ("limit", "20"),
    ])?;
    Ok(rows.as_array().and_then(|rows| rows.first()).map(|settings| {
        settings["chart_config"].as_str().and_then(|raw| serde_json::from_str(raw).ok()).unwrap_or_default()
    }))
}

pub(crate) struct ChartFilterDialog {
    name: String,
    user: String,
    doc: Value,
    config: Value,
    has_settings: bool,
    values: serde_json::Map<String, Value>,
    pub(crate) fields: Vec<DialogFieldSpec>,
}

impl ChartFilterDialog {
    pub(crate) fn load(client: &ErpClient, name: String, user: String, boot: &Value, effective_filters: &Value) -> ErpResult<Self> {
        let doc = client.load_doc_with_info("Dashboard Chart", &name)?.doc;
        let settings = chart_settings(client, &user)?;
        let config = settings.as_ref().and_then(|settings| settings.get(&name)).cloned().unwrap_or_else(|| json!({}));
        let bundle = match doc["chart_type"].as_str() {
            Some("Report") => client.get_report_script(doc["report_name"].as_str().unwrap_or_default())?,
            Some("Custom") => client.post_method(SOURCE, &json!({"name": doc["source"]}))?,
            _ => return Err("This chart uses document filters".into()),
        };
        let mut values = config.get("filters").unwrap_or(effective_filters).as_object().cloned().unwrap_or_default();
        let script = bundle.as_str().or_else(|| bundle["script"].as_str()).unwrap_or_default();
        let local = dashboard_filter_definitions(&bundle, boot);
        let mut definitions: Vec<_> = ["sales_trends_filters", "purchase_trends_filters"].into_iter()
            .filter(|name| script.contains(&format!("erpnext.{name}")))
            .filter_map(|name| client.get_bytes(&format!("/assets/erpnext/js/{name}.js")).ok())
            .filter_map(|source| String::from_utf8(source).ok())
            .flat_map(|source| dashboard_filter_definitions(&Value::String(source), boot))
            .filter(|def| !local.iter().any(|entry| entry.filter.fieldname == def.filter.fieldname))
            .collect();
        definitions.extend(local);
        definitions.retain(|def| !matches!(def.filter.fieldtype.as_str(), "Section Break" | "Column Break" | "Break"));
        values.retain(|key, _| definitions.iter().any(|def| def.filter.fieldname == *key));
        let fields = definitions.into_iter().filter_map(|DashboardFilterDef { filter: def, read_only }| {
                let value = values.entry(def.fieldname.clone()).or_insert_with(|| coerce_field_json_value(&def.fieldtype, &def.default_value));
                (!def.hidden).then(|| DialogFieldSpec {
                    key: def.fieldname, label: def.label, fieldtype: def.fieldtype,
                    options: def.options, required: def.mandatory,
                    value: json_value_to_display_string(Some(value)),
                    checked: crate::frappe_core::boot::frappe_boolish(Some(value)),
                    read_only, description: String::new(),
                })
            }).collect();
        Ok(Self { name, user, doc, config, has_settings: settings.is_some(), values, fields })
    }

    pub(crate) fn name(&self) -> &str { &self.name }

    pub(crate) fn edit(&mut self, key: &str, value: &str) {
        let Some(field) = self.fields.iter_mut().find(|field| field.key == key && !field.read_only) else { return; };
        field.value = value.into();
        let value = match field.fieldtype.as_str() {
            "MultiSelect" | "MultiSelectList" => serde_json::from_str::<Vec<String>>(value).map_or_else(
                |_| json!(value.split(',').map(str::trim).filter(|value| !value.is_empty()).collect::<Vec<_>>()),
                |values| json!(values),
            ),
            fieldtype => coerce_field_json_value(fieldtype, value),
        };
        field.checked = crate::frappe_core::boot::frappe_boolish(Some(&value));
        self.values.insert(key.into(), value);
    }

    pub(crate) fn missing_field(&self) -> Option<&str> {
        self.fields.iter().find(|field| field.required && field.value.trim().is_empty()).map(|field| field.label.as_str())
    }

    pub(crate) fn save(mut self, client: &ErpClient, mut chart: WorkspaceChart) -> ErpResult<(WorkspaceChart, Option<String>)> {
        if !self.has_settings {
            client.post_method(&format!("{SETTINGS}.create_dashboard_settings"), &json!({"user": self.user}))?;
        }
        self.values.retain(|_, value| !value.is_null()
            && value.as_str().is_none_or(|value| !value.trim().is_empty()));
        let filters = Value::Object(self.values);
        self.config["filters"] = filters.clone();
        client.post_method(&format!("{SETTINGS}.save_chart_config"), &json!({
            "reset": 0, "chart_name": self.name, "config": self.config,
        }))?;
        chart.source = WorkspaceChartSource::from_doc(&self.doc, &filters);
        chart.effective_filters = filters.clone();
        let error = match fetch_filtered_chart(client, &self.doc, &self.config, &filters, true) {
            Ok(data) => { apply_chart_data(&mut chart, &data); None }
            Err(error) => Some(error.to_string()),
        };
        Ok((chart, error))
    }
}

pub(super) fn fetch_filtered_chart(client: &ErpClient, doc: &Value, config: &Value, filters: &Value, refresh: bool) -> ErpResult<Value> {
    if doc["chart_type"] == "Report" {
        let report_name = doc["report_name"].as_str().unwrap_or_default();
        let result = client.post_method("frappe.desk.query_report.run", &json!({
            "report_name": report_name, "filters": filters, "ignore_prepared_report": 1,
        }))?;
        if crate::frappe_core::boot::frappe_boolish(doc.get("use_report_chart"))
            && result.get("chart").is_some_and(Value::is_object)
        {
            return Ok(result["chart"]["data"].clone());
        }
        let result = parse_query_report_response(report_name, &result);
        let rows = result.rows.iter().take(result.rows.len().saturating_sub(usize::from(result.add_total_row)));
        let column = |field: &Value| result.columns.iter().position(|column| field.as_str() == Some(&column.fieldname));
        let labels: Vec<_> = column(&doc["x_field"]).into_iter().flat_map(|index| rows.clone().map(move |row| &row.values[index])).collect();
        let datasets: Vec<_> = doc["y_axis"].as_array().into_iter().flatten().filter_map(|field| {
            let index = column(&field["y_field"])?;
            Some(json!({"name": result.columns[index].label, "values": rows.clone().map(|row| &row.values[index]).collect::<Vec<_>>()}))
        }).collect();
        return Ok(json!({"labels": labels, "datasets": datasets}));
    }
    let method = if doc["chart_type"] == "Custom" {
        let script = client.post_method(SOURCE, &json!({"name": doc["source"]}))?;
        let pattern = regex::Regex::new(r#"\bmethod\s*:\s*["']([a-zA-Z_][a-zA-Z0-9_.]+)["']"#)?;
        pattern.captures(script.as_str().unwrap_or_default()).map(|capture| capture[1].to_owned())
            .ok_or("Dashboard chart source has no method")?
    } else { "frappe.desk.doctype.dashboard_chart.dashboard_chart.get".into() };
    client.post_method(&method, &json!({
        "chart_name": doc["name"], "filters": filters.to_string(), "refresh": i32::from(refresh),
        "time_interval": config["time_interval"], "timespan": config["timespan"], "from_date": config["from_date"],
        "to_date": config["to_date"], "heatmap_year": config["heatmap_year"],
    }))
}

pub(super) fn apply_chart_data(chart: &mut WorkspaceChart, payload: &Value) {
    let data = parse_dashboard_chart_response(&chart.chart_name, &chart.chart_type, payload);
    chart.series_values.clear();
    chart.series_labels.clear();
    chart.series_name.clear();
    chart.chart_type = data.chart_type;
    if let Some(series) = data.datasets.first().filter(|series| series.values.iter().any(|value| *value != 0.0)) {
        chart.series_values = series.values.clone();
        chart.series_labels = data.labels;
        chart.series_name = series.name.clone();
        chart.summary_text = "Last synced just now".to_owned();
    }
}
