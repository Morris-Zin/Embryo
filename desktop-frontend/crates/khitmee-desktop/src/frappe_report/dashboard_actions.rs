use super::{ReportController, CHART_TYPES};
use khitmee_erp::ErpClient;
use serde_json::{json, Value};

pub(crate) const CARD_FUNCTIONS: [&str; 4] = ["Sum", "Average", "Minimum", "Maximum"];

pub(crate) enum DashboardItem<'a> {
    Chart,
    Card { field: &'a str, function: &'a str },
}

pub(crate) struct DashboardCommand {
    method: &'static str,
    args: Value,
    title: String,
    message: String,
}

impl DashboardCommand {
    pub(crate) fn execute(self, client: &ErpClient) -> Result<(String, String), String> {
        client.post_method(self.method, &json!({"args": self.args}))
            .map_err(|error| error.to_string())?;
        Ok((self.title, self.message))
    }
}

impl ReportController {
    pub(crate) fn dashboard_command(
        &self, item: DashboardItem<'_>, name: &str, dashboard: &str, standard: Option<&Value>,
    ) -> Option<DashboardCommand> {
        let report = &self.state.report_name;
        let name = (!name.is_empty()).then_some(name);
        let dashboard = (!dashboard.is_empty()).then_some(dashboard);
        let mut filters = self.filters_json();
        filters.as_object_mut()?.retain(|_, v| v.as_i64() != Some(0));
        let filters_json = filters.to_string();
        let (doctype, method, label, mut args) = match item {
            DashboardItem::Chart => {
                let selection = self.chart_selection();
                let mut args = json!({"dashboard": dashboard, "chart_type": "Report", "report_name": report,
                    "filters_json": filters_json});
                let label = if let Some(selection) = selection {
                    let chart_type = CHART_TYPES[selection.kind];
                    let fields: Vec<_> = selection.axes.iter().map(|(field, _)| field).collect();
                    let colors: Vec<_> = selection.axes.iter().map(|(_, color)| (!color.is_empty()).then_some(color)).collect();
                    let rows: Vec<_> = selection.axes.iter().map(|(field, color)| {
                        let mut row = json!({"y_field": field});
                        if !color.is_empty() { row["color"] = json!(color); }
                        row
                    }).collect();
                    let mut grid = rows.clone();
                    for (index, row) in grid.iter_mut().enumerate() {
                        row["idx"] = json!(index + 1);
                        row["__islocal"] = json!(true);
                    }
                    args["type"] = json!(chart_type);
                    args["x_field"] = json!(selection.x);
                    args["y_axis"] = json!(rows);
                    args["use_report_chart"] = json!(0);
                    args["custom_options"] = json!({"chart_type": chart_type, "x_field": selection.x,
                        "y_fields": fields, "colors": colors, "y_axis_fields": grid});
                    name.map(str::to_owned).unwrap_or_else(|| format!("{report}: {} vs {}", title(&selection.x), title(fields[0])))
                } else {
                    let chart = self.state.result.as_ref()?.chart.as_ref()?;
                    let mut options = chart.options.clone();
                    options.insert("axisOptions".into(), json!({"shortenYAxisNumbers": 1}));
                    options.insert("height".into(), json!(280));
                    if options.contains_key("fieldtype") { options.insert("tooltipOptions".into(), json!({})); }
                    args["type"] = options.get("chart_type").cloned().unwrap_or_else(|| json!(title(&chart.chart_type.replace('_', " "))));
                    if let Some(color) = options.get("color") { args["color"] = color.clone(); }
                    args["use_report_chart"] = json!(1);
                    args["custom_options"] = Value::Object(options);
                    name.unwrap_or(report).to_owned()
                };
                args["chart_name"] = json!(label);
                ("Dashboard Chart", "frappe.desk.doctype.dashboard_chart.dashboard_chart.create_report_chart", label, args)
            }
            DashboardItem::Card { field, function } => {
                if !CARD_FUNCTIONS.contains(&function) || !self.chart_choices().0.iter().any(|column| column.fieldname == field) {
                    return None;
                }
                let label = name.map(str::to_owned).unwrap_or_else(|| format!("{function} of {}", title(field)));
                let args = json!({"dashboard": dashboard, "type": "Report", "report_name": report,
                    "filters_json": filters_json, "report_field": field,
                    "report_function": function, "label": label});
                ("Number Card", "frappe.desk.doctype.number_card.number_card.create_report_number_card", label, args)
            }
        };
        if let Some(standard) = standard { args["set_standard"] = standard.clone(); }
        let message = dashboard.map_or_else(|| format!("New {doctype} {label} created"),
            |dashboard| format!("New {doctype} {label} added to Dashboard {dashboard}"));
        Some(DashboardCommand { method, args, title: format!("New {doctype} Created"), message })
    }
}

fn title(value: &str) -> String {
    value.split(' ').map(|word| {
        let mut chars = word.chars();
        chars.next().into_iter().flat_map(char::to_uppercase).chain(chars).collect::<String>()
    }).collect::<Vec<_>>().join(" ")
}
