use crate::{compact_error, percent_encode, ErpClient, ErpError, ErpResult};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DashboardChartSeries {
    pub name: String,
    pub values: Vec<f64>,
    pub chart_type: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DashboardChartData {
    pub chart_name: String,
    pub chart_type: String,
    pub labels: Vec<String>,
    pub datasets: Vec<DashboardChartSeries>,
    pub y_markers: Vec<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DashboardChartMeta {
    pub name: String,
    pub chart_name: String,
    pub chart_type: String,
    pub document_type: String,
    pub color: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NumberCardMeta {
    pub name: String,
    pub label: String,
    pub document_type: String,
    pub function: String,
    pub color: Option<String>,
    pub raw: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NumberCardResult {
    pub value: f64,
    pub formatted_value: String,
    pub fieldtype: String,
    pub stats_time_interval: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KanbanColumn {
    pub column_name: String,
    pub status: String,
    pub indicator: String,
    pub order: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KanbanCardField {
    pub fieldname: String,
    pub label: String,
    pub icon: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KanbanBoard {
    pub name: String,
    pub reference_doctype: String,
    pub field_name: String,
    pub private: bool,
    pub columns: Vec<KanbanColumn>,
    pub title_field: String,
    pub card_fields: Vec<KanbanCardField>,
    /// Saved board filters, a JSON list as stored on the board.
    pub filters: String,
    pub use_kanban_v2: bool,
    pub show_assigned_to: bool,
    pub footer_date_field: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarFieldMap {
    pub start: String,
    pub end: String,
    pub id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(rename = "allDay", skip_serializing_if = "Option::is_none")]
    pub all_day: Option<String>,
    #[serde(rename = "convertToUserTz", skip_serializing_if = "Option::is_none")]
    pub convert_to_user_tz: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

impl Default for CalendarFieldMap {
    fn default() -> Self {
        Self {
            start: "creation".to_owned(),
            end: "modified".to_owned(),
            id: "name".to_owned(),
            title: "name".to_owned(),
            all_day: None,
            convert_to_user_tz: None,
            status: Some("status".to_owned()),
            color: None,
        }
    }
}

/// A DocType's `frappe.views.calendar[...]` settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarConfig {
    pub field_map: CalendarFieldMap,
    pub events_method: String,
}

impl Default for CalendarConfig {
    /// What the web assumes for a DocType without a calendar script.
    fn default() -> Self {
        Self {
            field_map: CalendarFieldMap {
                start: "start".to_owned(),
                end: "end".to_owned(),
                id: "name".to_owned(),
                title: String::new(),
                all_day: Some("all_day".to_owned()),
                convert_to_user_tz: Some("convert_to_user_tz".to_owned()),
                status: None,
                color: None,
            },
            events_method: "frappe.desk.calendar.get_events".to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarEvent {
    pub id: String,
    pub title: String,
    pub start: String,
    pub end: String,
    pub all_day: bool,
    pub status: String,
    pub color: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrintFormatInfo {
    pub name: String,
    pub standard: bool,
    pub default_print_language: Option<String>,
    /// Print Format Builder (beta) format, rendered by `/printpreview`.
    pub builder: bool,
    /// Raw-command or JavaScript format, which the web does not preview.
    pub raw: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LetterHeadInfo {
    pub name: String,
    pub is_default: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrintHtmlAndStyle {
    pub html: String,
    pub style: String,
}

/// A small ERPNext stack admits few concurrent requests and answers `429` to
/// the rest; waits briefly and asks again instead of showing an empty view.
pub fn retry_when_busy<T>(mut request: impl FnMut() -> ErpResult<T>) -> ErpResult<T> {
    for attempt in 1..8 {
        match request() {
            Err(error) if error.to_string().contains("429 Too Many Requests") => {
                std::thread::sleep(std::time::Duration::from_millis(100 * attempt));
            }
            other => return other,
        }
    }
    request()
}

impl ErpClient {
    pub fn dashboard_charts_for_doctype(&self, doctype: &str) -> ErpResult<Vec<DashboardChartMeta>> {
        Ok(parse_dashboard_chart_metas(&Value::Array(
            self.dashboard_chart_docs(doctype)?,
        )))
    }

    /// The Dashboard Chart documents the web Desk shows on a DocType dashboard.
    pub fn dashboard_chart_docs(&self, doctype: &str) -> ErpResult<Vec<Value>> {
        self.desk_list(
            "Dashboard Chart",
            &json!({
                "chart_type": ["in", ["Count", "Sum", "Group By"]],
                "document_type": doctype,
                "is_public": 1,
            }),
        )
    }

    fn desk_list(&self, doctype: &str, filters: &Value) -> ErpResult<Vec<Value>> {
        self.desk_list_with_limit(doctype, filters, 20)
    }

    fn desk_list_with_limit(
        &self,
        doctype: &str,
        filters: &Value,
        limit: usize,
    ) -> ErpResult<Vec<Value>> {
        let filters = filters.to_string();
        let limit = limit.to_string();
        let payload = self.get_method(
            "frappe.desk.reportview.get_list",
            &[
                ("doctype", doctype),
                ("filters", filters.as_str()),
                ("fields", r#"["*"]"#),
                ("limit", limit.as_str()),
            ],
        )?;
        Ok(payload.as_array().cloned().unwrap_or_default())
    }

    pub fn dashboard_permitted_cards(&self, dashboard_name: &str) -> ErpResult<Vec<String>> {
        let payload = self.post_method(
            "frappe.desk.doctype.dashboard.dashboard.get_permitted_cards",
            &json!({ "dashboard_name": dashboard_name }),
        )?;
        Ok(payload
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|row| row.get("card").and_then(Value::as_str).map(str::to_owned))
            .collect())
    }

    pub fn dashboard_permitted_charts(&self, dashboard_name: &str) -> ErpResult<Vec<String>> {
        let payload = self.post_method(
            "frappe.desk.doctype.dashboard.dashboard.get_permitted_charts",
            &json!({ "dashboard_name": dashboard_name }),
        )?;
        Ok(payload
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|row| row.get("chart").and_then(Value::as_str).map(str::to_owned))
            .collect())
    }

    pub fn number_cards_by_names(&self, names: &[String]) -> ErpResult<Vec<NumberCardMeta>> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let rows = self.desk_list_with_limit(
            "Number Card",
            &json!([["Number Card", "name", "in", names]]),
            names.len().max(20),
        )?;
        let by_name: std::collections::HashMap<String, Value> = rows
            .into_iter()
            .filter_map(|row| Some((row.get("name")?.as_str()?.to_owned(), row)))
            .collect();
        let ordered: Vec<Value> = names
            .iter()
            .filter_map(|name| by_name.get(name).cloned())
            .collect();
        Ok(parse_number_card_metas(&Value::Array(ordered)))
    }

    pub fn dashboard_chart_docs_by_names(&self, names: &[String]) -> ErpResult<Vec<Value>> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let rows = self.desk_list_with_limit(
            "Dashboard Chart",
            &json!([["Dashboard Chart", "name", "in", names]]),
            names.len().max(20),
        )?;
        let by_name: std::collections::HashMap<String, Value> = rows
            .into_iter()
            .filter_map(|row| Some((row.get("name")?.as_str()?.to_owned(), row)))
            .collect();
        Ok(names
            .iter()
            .filter_map(|name| by_name.get(name).cloned())
            .collect())
    }

    /// Percentage change shown under a number card; `None` when the server
    /// has no comparison (the web then hides the line).
    pub fn number_card_percentage_difference(
        &self,
        doc: &Value,
        filters: &Value,
        result: f64,
    ) -> ErpResult<Option<f64>> {
        let payload = self.post_method(
            "frappe.desk.doctype.number_card.number_card.get_percentage_difference",
            &json!({
                "doc": doc.to_string(),
                "filters": filters.to_string(),
                "result": result,
            }),
        )?;
        Ok(payload.as_f64())
    }

    pub fn dashboard_chart_get_raw(
        &self,
        chart_name: &str,
        filters: Option<&Value>,
        refresh: bool,
        time_interval: Option<&str>,
        timespan: Option<&str>,
        from_date: Option<&str>,
        to_date: Option<&str>,
    ) -> ErpResult<Value> {
        let mut body = serde_json::Map::new();
        body.insert("chart_name".to_owned(), json!(chart_name));
        body.insert("refresh".to_owned(), json!(if refresh { 1 } else { 0 }));
        if let Some(filters) = filters {
            body.insert("filters".to_owned(), json!(filters.to_string()));
        }
        if let Some(time_interval) = time_interval {
            body.insert("time_interval".to_owned(), json!(time_interval));
        }
        if let Some(timespan) = timespan {
            body.insert("timespan".to_owned(), json!(timespan));
        }
        if let Some(from_date) = from_date {
            body.insert("from_date".to_owned(), json!(from_date));
        }
        if let Some(to_date) = to_date {
            body.insert("to_date".to_owned(), json!(to_date));
        }
        self.post_method(
            "frappe.desk.doctype.dashboard_chart.dashboard_chart.get",
            &Value::Object(body),
        )
    }

    pub fn dashboard_chart_get(
        &self,
        chart_name: &str,
        chart_type: &str,
        filters: Option<&Value>,
        refresh: bool,
    ) -> ErpResult<DashboardChartData> {
        let payload = self.dashboard_chart_get_raw(
            chart_name,
            filters,
            refresh,
            None,
            None,
            None,
            None,
        )?;
        Ok(parse_dashboard_chart_response(
            chart_name,
            chart_type,
            &payload,
        ))
    }

    pub fn number_cards_for_doctype(&self, doctype: &str) -> ErpResult<Vec<NumberCardMeta>> {
        let cards = self.desk_list(
            "Number Card",
            &json!({ "document_type": doctype, "is_public": 1 }),
        )?;
        Ok(parse_number_card_metas(&Value::Array(cards)))
    }

    pub fn number_card_get_result(
        &self,
        doc: &Value,
        filters: Option<&Value>,
    ) -> ErpResult<NumberCardResult> {
        let filters_json = filters
            .map(|value| value.to_string())
            .unwrap_or_else(|| "[]".to_owned());
        let payload = self.post_method(
            "frappe.desk.doctype.number_card.number_card.get_result",
            &json!({
                "doc": doc.to_string(),
                "filters": filters_json,
            }),
        )?;
        Ok(parse_number_card_result(&payload))
    }

    pub fn get_kanban_boards(&self, doctype: &str) -> ErpResult<Vec<KanbanBoard>> {
        let payload = self.post_method(
            "frappe.desk.doctype.kanban_board.kanban_board.get_kanban_boards",
            &json!({ "doctype": doctype }),
        )?;
        Ok(parse_kanban_boards(&payload))
    }

    /// The board definition (`get_kanban_boards` only lists names).
    pub fn get_kanban_board(&self, board_name: &str) -> ErpResult<KanbanBoard> {
        let payload = self.post_method(
            "frappe.client.get",
            &json!({ "doctype": "Kanban Board", "name": board_name }),
        )?;
        parse_kanban_boards(&Value::Array(vec![payload]))
            .pop()
            .ok_or_else(|| {
                Box::new(ErpError(format!("Kanban Board {board_name} not found")))
                    as Box<dyn std::error::Error + Send + Sync>
            })
    }

    fn kanban_query(board: &KanbanBoard, doctype: &str, fields: &[String]) -> Value {
        json!({
            "board_name": board.name,
            "doctype": doctype,
            "fields": json!(fields).to_string(),
            "order_by": "modified desc",
            "filters": if board.filters.trim().is_empty() { "[]" } else { board.filters.as_str() },
            "with_comment_count": 1,
        })
    }

    /// First page of every column: `columns[name] = {total, cards: {keys, values}}`.
    pub fn kanban_board_data(
        &self,
        board: &KanbanBoard,
        doctype: &str,
        fields: &[String],
    ) -> ErpResult<Value> {
        self.post_method(
            "frappe.desk.doctype.kanban_board.kanban_board.get_kanban_board_data",
            &Self::kanban_query(board, doctype, fields),
        )
    }

    pub fn kanban_column_page(
        &self,
        board: &KanbanBoard,
        doctype: &str,
        fields: &[String],
        column_name: &str,
        start: usize,
        length: usize,
    ) -> ErpResult<Value> {
        let mut query = Self::kanban_query(board, doctype, fields);
        query["column_name"] = json!(column_name);
        query["kanban_start"] = json!(start);
        query["kanban_page_length"] = json!(length);
        self.post_method(
            "frappe.desk.doctype.kanban_board.kanban_board.get_kanban_column_page",
            &query,
        )
    }

    /// The write the web Desk makes when a card is dragged to another column.
    pub fn set_field_value(
        &self,
        doctype: &str,
        name: &str,
        fieldname: &str,
        value: &str,
    ) -> ErpResult<Value> {
        self.post_method(
            "frappe.client.set_value",
            &json!({
                "doctype": doctype,
                "name": name,
                "fieldname": fieldname,
                "value": value,
            }),
        )
    }

    pub fn update_kanban_order(
        &self,
        board_name: &str,
        colname: &str,
        order: &[String],
    ) -> ErpResult<Value> {
        self.post_method(
            "frappe.desk.doctype.kanban_board.kanban_board.update_order",
            &json!({
                "board_name": board_name,
                "colname": colname,
                "order": serde_json::to_string(order).unwrap_or_else(|_| "[]".to_owned()),
            }),
        )
    }

    pub fn update_kanban_order_for_single_card(
        &self,
        board_name: &str,
        docname: &str,
        from_colname: &str,
        to_colname: &str,
        from_order: &[String],
        to_order: &[String],
    ) -> ErpResult<Value> {
        self.post_method(
            "frappe.desk.doctype.kanban_board.kanban_board.update_order_for_single_card",
            &json!({
                "board_name": board_name,
                "docname": docname,
                "from_colname": from_colname,
                "to_colname": to_colname,
                "from_order": from_order,
                "to_order": to_order,
            }),
        )
    }

    pub fn get_calendar_events(
        &self,
        doctype: &str,
        start: &str,
        end: &str,
        config: &CalendarConfig,
        filters: &Value,
        order_by: &str,
    ) -> ErpResult<Vec<CalendarEvent>> {
        let field_map = serde_json::to_string(&config.field_map)
            .map_err(|err| Box::new(ErpError(format!("invalid calendar field_map: {err}"))))?;
        let filters = filters.to_string();
        let payload = self.get_method(
            &config.events_method,
            &[
                ("doctype", doctype),
                ("start", start),
                ("end", end),
                ("filters", filters.as_str()),
                ("order_by", order_by),
                ("field_map", field_map.as_str()),
            ],
        )?;
        Ok(parse_calendar_events(&payload, &config.field_map))
    }

    pub fn list_print_formats(&self, doctype: &str) -> ErpResult<Vec<PrintFormatInfo>> {
        let payload = self.post_method(
            "frappe.client.get_list",
            &json!({
                "doctype": "Print Format",
                "fields": [
                    "name",
                    "standard",
                    "default_print_language",
                    "print_format_builder_beta",
                    "custom_format",
                    "raw_printing",
                    "print_format_type"
                ],
                "order_by": "name asc",
                "filters": [
                    ["Print Format", "doc_type", "=", doctype],
                    ["Print Format", "disabled", "=", 0]
                ],
                "limit_page_length": 50,
            }),
        )?;
        Ok(parse_print_formats(&payload))
    }

    pub fn list_letter_heads(&self) -> ErpResult<Vec<LetterHeadInfo>> {
        let payload = self.post_method(
            "frappe.client.get_list",
            &json!({
                "doctype": "Letter Head",
                "fields": ["name", "is_default"],
                "filters": [["Letter Head", "disabled", "=", 0]],
                "limit_page_length": 30,
            }),
        )?;
        Ok(parse_letter_heads(&payload))
    }

    pub fn list_print_languages(&self) -> ErpResult<Vec<crate::write_path::LinkSearchOption>> {
        let payload = self.post_method(
            "frappe.client.get_list",
            &json!({
                "doctype": "Language",
                "fields": ["name", "language_name"],
                "filters": {"enabled": 1},
                "order_by": "language_name asc",
                "limit_page_length": 0,
            }),
        )?;
        Ok(payload.as_array().into_iter().flatten().filter_map(|row| {
            Some(crate::write_path::LinkSearchOption {
                value: row["name"].as_str()?.to_owned(),
                description: row["language_name"].as_str()?.to_owned(),
            })
        }).collect())
    }

    pub fn get_print_html_and_style(
        &self,
        doctype: &str,
        name: &str,
        print_format: Option<&str>,
        no_letterhead: bool,
        letterhead: Option<&str>,
        language: &str,
        settings: &Value,
    ) -> ErpResult<PrintHtmlAndStyle> {
        let mut body = serde_json::Map::new();
        body.insert("doc".to_owned(), json!(doctype));
        body.insert("name".to_owned(), json!(name));
        body.insert("_lang".to_owned(), json!(language));
        body.insert("settings".to_owned(), settings.clone());
        if let Some(format) = print_format.filter(|value| !value.trim().is_empty()) {
            body.insert("print_format".to_owned(), json!(format));
        }
        body.insert(
            "no_letterhead".to_owned(),
            json!(if no_letterhead { 1 } else { 0 }),
        );
        if !no_letterhead {
            if let Some(lh) = letterhead.filter(|value| !value.trim().is_empty()) {
                body.insert("letterhead".to_owned(), json!(lh));
            }
        }
        let payload = self.post_method(
            "frappe.www.printview.get_html_and_style",
            &Value::Object(body),
        )?;
        Ok(parse_print_html_and_style(&payload))
    }

    /// The page the web Desk previews for builder print formats.
    pub fn get_print_preview_page(
        &self,
        doctype: &str,
        name: &str,
        print_format: &str,
        language: &str,
        letterhead: &str,
    ) -> ErpResult<String> {
        let query = build_print_query(doctype, name, print_format, language, letterhead);
        let bytes = self.get_bytes(&format!("printpreview?{query}"))?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// "Download PDF" of a builder print format.
    pub fn download_builder_pdf(
        &self,
        doctype: &str,
        name: &str,
        print_format: &str,
        language: &str,
        letterhead: &str,
    ) -> ErpResult<Vec<u8>> {
        let query = build_print_query(doctype, name, print_format, language, letterhead);
        self.get_bytes(&format!(
            "api/method/frappe.utils.print_format_generator.download_pdf?{query}"
        ))
    }

    pub fn download_print_pdf(
        &self,
        doctype: &str,
        name: &str,
        print_format: Option<&str>,
        no_letterhead: bool,
        letterhead: Option<&str>,
        language: &str,
        settings: Option<&Value>,
    ) -> ErpResult<Vec<u8>> {
        let url = build_download_pdf_url(
            self.base_url(),
            doctype,
            name,
            print_format,
            no_letterhead,
            letterhead,
        );
        let mut request = self.http_client().get(url);
        if !language.is_empty() {
            request = request.query(&[("language", language)]);
        }
        if let Some(settings) = settings {
            request = request.query(&[("settings", settings.to_string())]);
        }
        let response = request.send()?;
        let status = response.status();
        let bytes = response.bytes()?.to_vec();
        if !status.is_success() {
            let error_msg = serde_json::from_slice::<Value>(&bytes)
                .map(|body| compact_error(&body))
                .unwrap_or_else(|_| format!("PDF download failed with HTTP {status}"));
            return Err(Box::new(ErpError(error_msg)));
        }
        if bytes.is_empty() {
            return Err(Box::new(ErpError(
                "ERP PDF download returned an empty payload".to_owned(),
            )));
        }
        Ok(bytes)
    }
}

fn build_print_query(
    doctype: &str,
    name: &str,
    print_format: &str,
    language: &str,
    letterhead: &str,
) -> String {
    [
        ("doctype", doctype),
        ("name", name),
        ("print_format", print_format),
        ("_lang", language),
        ("letterhead", letterhead),
    ]
    .iter()
    .map(|(key, value)| format!("{key}={}", percent_encode(value)))
    .collect::<Vec<_>>()
    .join("&")
}

pub fn build_download_pdf_url(
    base_url: &str,
    doctype: &str,
    name: &str,
    print_format: Option<&str>,
    no_letterhead: bool,
    letterhead: Option<&str>,
) -> String {
    let base = base_url.trim_end_matches('/');
    let mut query = vec![
        format!("doctype={}", percent_encode(doctype)),
        format!("name={}", percent_encode(name)),
        format!("no_letterhead={}", if no_letterhead { "1" } else { "0" }),
    ];
    if let Some(format) = print_format.filter(|value| !value.trim().is_empty()) {
        query.push(format!("format={}", percent_encode(format)));
    }
    if !no_letterhead {
        if let Some(lh) = letterhead.filter(|value| !value.trim().is_empty()) {
            query.push(format!("letterhead={}", percent_encode(lh)));
        }
    }
    format!(
        "{base}/api/method/frappe.utils.print_format.download_pdf?{}",
        query.join("&")
    )
}

pub fn parse_dashboard_chart_metas(payload: &Value) -> Vec<DashboardChartMeta> {
    let Some(items) = payload.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let name = item.get("name")?.as_str()?.to_owned();
            let chart_name = item
                .get("chart_name")
                .and_then(Value::as_str)
                .unwrap_or(&name)
                .to_owned();
            let chart_type = item
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("Bar")
                .to_owned();
            let document_type = item
                .get("document_type")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let color = item
                .get("color")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            Some(DashboardChartMeta {
                name,
                chart_name,
                chart_type,
                document_type,
                color,
            })
        })
        .collect()
}

pub fn parse_dashboard_chart_response(
    chart_name: &str,
    chart_type: &str,
    payload: &Value,
) -> DashboardChartData {
    let labels = payload
        .get("labels")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(value_to_display_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let datasets = payload
        .get("datasets")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|series| {
                    let name = series
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("Series")
                        .to_owned();
                    let values = series
                        .get("values")
                        .and_then(Value::as_array)
                        .map(|vals| vals.iter().map(value_to_f64).collect::<Vec<_>>())
                        .unwrap_or_default();
                    let series_chart_type = series
                        .get("chartType")
                        .or_else(|| series.get("chart_type"))
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned);
                    DashboardChartSeries {
                        name,
                        values,
                        chart_type: series_chart_type,
                    }
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let y_markers = payload
        .get("yMarkers")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("value").map(value_to_f64))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let resolved_type = payload
        .get("type")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(chart_type)
        .to_owned();

    DashboardChartData {
        chart_name: chart_name.to_owned(),
        chart_type: resolved_type,
        labels,
        datasets,
        y_markers,
    }
}

pub fn parse_number_card_metas(payload: &Value) -> Vec<NumberCardMeta> {
    let Some(items) = payload.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let name = item.get("name")?.as_str()?.to_owned();
            let label = item
                .get("label")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(&name)
                .to_owned();
            let document_type = item
                .get("document_type")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let function = item
                .get("function")
                .and_then(Value::as_str)
                .unwrap_or("Count")
                .to_owned();
            let color = item
                .get("color")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            Some(NumberCardMeta {
                name,
                label,
                document_type,
                function,
                color,
                raw: item.clone(),
            })
        })
        .collect()
}

pub fn parse_number_card_result(payload: &Value) -> NumberCardResult {
    if let Some(number) = payload.as_f64() {
        return NumberCardResult {
            value: number,
            formatted_value: format_compact_number(number),
            fieldtype: "Float".to_owned(),
            stats_time_interval: None,
        };
    }
    if let Some(number) = payload.as_i64() {
        return NumberCardResult {
            value: number as f64,
            formatted_value: format_compact_number(number as f64),
            fieldtype: "Int".to_owned(),
            stats_time_interval: None,
        };
    }
    let value = payload
        .get("value")
        .map(value_to_f64)
        .unwrap_or(0.0);
    let fieldtype = payload
        .get("fieldtype")
        .and_then(Value::as_str)
        .unwrap_or("Float")
        .to_owned();
    let formatted_value = payload
        .get("formatted_value")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format_compact_number(value));
    let stats_time_interval = payload
        .get("stats_time_interval")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);

    NumberCardResult {
        value,
        formatted_value,
        fieldtype,
        stats_time_interval,
    }
}

pub fn parse_kanban_boards(payload: &Value) -> Vec<KanbanBoard> {
    let Some(items) = payload.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let name = item.get("name")?.as_str()?.to_owned();
            let reference_doctype = item
                .get("reference_doctype")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let field_name = item
                .get("field_name")
                .and_then(Value::as_str)
                .unwrap_or("status")
                .to_owned();
            let private = value_to_bool(item.get("private"));
            let columns = item
                .get("columns")
                .and_then(Value::as_array)
                .map(|cols| cols.iter().filter_map(parse_kanban_column).collect())
                .unwrap_or_default();
            let card_fields = item
                .get("card_fields")
                .and_then(Value::as_array)
                .map(|fields| {
                    fields
                        .iter()
                        .map(|field| KanbanCardField {
                            fieldname: string_field(field, "fieldname"),
                            label: string_field(field, "label"),
                            icon: string_field(field, "icon"),
                        })
                        .filter(|field| !field.fieldname.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            Some(KanbanBoard {
                name,
                reference_doctype,
                field_name,
                private,
                columns,
                title_field: string_field(item, "title_field"),
                card_fields,
                filters: string_field(item, "filters"),
                use_kanban_v2: value_to_bool(item.get("use_kanban_v2")),
                show_assigned_to: item
                    .get("show_assigned_to")
                    .map(|value| value_to_bool(Some(value)))
                    .unwrap_or(true),
                footer_date_field: string_field(item, "footer_date_field"),
            })
        })
        .collect()
}

fn parse_kanban_column(item: &Value) -> Option<KanbanColumn> {
    let column_name = item.get("column_name")?.as_str()?.to_owned();
    let status = item
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("Active")
        .to_owned();
    let indicator = item
        .get("indicator")
        .and_then(Value::as_str)
        .unwrap_or("Gray")
        .to_owned();
    let order = match item.get("order") {
        Some(Value::String(raw)) => serde_json::from_str::<Vec<String>>(raw).unwrap_or_default(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|v| v.as_str().map(ToOwned::to_owned))
            .collect(),
        _ => Vec::new(),
    };
    Some(KanbanColumn {
        column_name,
        status,
        indicator,
        order,
    })
}

/// Reads the field mapping and events method out of a DocType's
/// `__calendar_js`; `None` when the script does not configure `doctype`.
pub fn parse_calendar_script(script: &str, doctype: &str) -> Option<CalendarConfig> {
    let start = ['"', '\'']
        .iter()
        .find_map(|quote| script.find(&format!("frappe.views.calendar[{quote}{doctype}{quote}]")))
        .or_else(|| script.find(&format!("frappe.views.calendar.{doctype} ")))?;
    let script = &script[start..];
    let map_start = script.find("field_map")?;
    let open = map_start + script[map_start..].find('{')?;
    let close = open + script[open..].find('}')?;
    let quoted = |source: &str| -> Option<String> {
        let source = source.trim_start();
        let quote = source.chars().next().filter(|c| matches!(c, '"' | '\''))?;
        let body = &source[1..];
        Some(body[..body.find(quote)?].to_owned())
    };
    let mut entries = std::collections::HashMap::new();
    for entry in script[open + 1..close].split([',', '\n']) {
        if let Some((key, value)) = entry.split_once(':') {
            if let Some(value) = quoted(value) {
                entries.insert(key.trim().trim_matches(['"', '\'']).to_owned(), value);
            }
        }
    }
    let events_method = script
        .find("get_events_method")
        .and_then(|at| script[at..].split_once(':'))
        .and_then(|(_, rest)| quoted(rest));
    let mut config = CalendarConfig::default();
    let map = &mut config.field_map;
    for (key, slot) in [
        ("start", &mut map.start),
        ("end", &mut map.end),
        ("id", &mut map.id),
        ("title", &mut map.title),
    ] {
        if let Some(value) = entries.remove(key) {
            *slot = value;
        }
    }
    map.all_day = entries.remove("allDay");
    map.convert_to_user_tz = entries.remove("convertToUserTz");
    map.status = entries.remove("status");
    map.color = entries.remove("color");
    if let Some(method) = events_method {
        config.events_method = method;
    }
    Some(config)
}

/// Visible text of a title that may be Text Editor HTML.
fn plain_title(raw: &str) -> String {
    let mut text = String::new();
    let mut in_tag = false;
    for character in raw.chars() {
        match character {
            '<' => in_tag = true,
            '>' if in_tag => {
                in_tag = false;
                text.push(' ');
            }
            _ if !in_tag => text.push(character),
            _ => {}
        }
    }
    text.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn parse_calendar_events(payload: &Value, field_map: &CalendarFieldMap) -> Vec<CalendarEvent> {
    let Some(items) = payload.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let id = item
                .get(&field_map.id)
                .or_else(|| item.get("name"))
                .and_then(Value::as_str)?
                .to_owned();
            let title = item
                .get(&field_map.title)
                .or_else(|| item.get("title"))
                .or_else(|| item.get("subject"))
                .and_then(Value::as_str)
                .map(plain_title)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| id.clone());
            let start = item
                .get(&field_map.start)
                .or_else(|| item.get("starts_on"))
                .or_else(|| item.get("start"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let end = item
                .get(&field_map.end)
                .or_else(|| item.get("ends_on"))
                .or_else(|| item.get("end"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(&start)
                .to_owned();
            let all_day = field_map
                .all_day
                .as_deref()
                .and_then(|key| item.get(key))
                .or_else(|| item.get("allDay"))
                .or_else(|| item.get("all_day"))
                .map(|v| value_to_bool(Some(v)))
                .unwrap_or(false)
                // A date without a time is an all-day event on the web.
                || start.len() == 10;
            let status = field_map
                .status
                .as_deref()
                .and_then(|key| item.get(key))
                .or_else(|| item.get("status"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let color = field_map
                .color
                .as_deref()
                .and_then(|key| item.get(key))
                .or_else(|| item.get("color"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            Some(CalendarEvent {
                id,
                title,
                start,
                end,
                all_day,
                status,
                color,
            })
        })
        .collect()
}

pub fn parse_print_formats(payload: &Value) -> Vec<PrintFormatInfo> {
    let mut formats = vec![PrintFormatInfo {
        name: "Standard".to_owned(),
        standard: true,
        default_print_language: None,
        builder: false,
        raw: false,
    }];
    if let Some(items) = payload.as_array() {
        for item in items {
            let Some(name) = item.get("name").and_then(Value::as_str) else {
                continue;
            };
            if name.eq_ignore_ascii_case("Standard") {
                continue;
            }
            let standard = item
                .get("standard")
                .and_then(Value::as_str)
                .map(|v| v.eq_ignore_ascii_case("Yes"))
                .unwrap_or(false);
            let default_print_language = item
                .get("default_print_language")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let flag = |key: &str| value_to_bool(item.get(key));
            formats.push(PrintFormatInfo {
                name: name.to_owned(),
                standard,
                default_print_language,
                builder: flag("print_format_builder_beta")
                    && !flag("custom_format")
                    && !flag("raw_printing"),
                raw: flag("raw_printing") || string_field(item, "print_format_type") == "JS",
            });
        }
    }
    formats
}

pub fn parse_letter_heads(payload: &Value) -> Vec<LetterHeadInfo> {
    let Some(items) = payload.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let name = item.get("name")?.as_str()?.to_owned();
            let is_default = value_to_bool(item.get("is_default"));
            Some(LetterHeadInfo { name, is_default })
        })
        .collect()
}

pub fn parse_print_html_and_style(payload: &Value) -> PrintHtmlAndStyle {
    let html = payload
        .get("html")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let style = payload
        .get("style")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    PrintHtmlAndStyle { html, style }
}

fn string_field(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn value_to_f64(value: &Value) -> f64 {
    if let Some(n) = value.as_f64() {
        n
    } else if let Some(n) = value.as_i64() {
        n as f64
    } else if let Some(s) = value.as_str() {
        s.replace(',', "").trim().parse::<f64>().unwrap_or(0.0)
    } else {
        0.0
    }
}

fn value_to_bool(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
        Some(Value::String(s)) => matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"),
        _ => false,
    }
}

fn value_to_display_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn format_compact_number(value: f64) -> String {
    if (value - value.round()).abs() < 1e-6 {
        format!("{}", value.round() as i64)
    } else {
        format!("{value:.2}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn busy_replies_are_retried_and_other_errors_are_not() {
        let mut calls = 0;
        let value = retry_when_busy(|| {
            calls += 1;
            if calls < 3 {
                Err(Box::new(ErpError("HTTP 429 Too Many Requests: busy".to_owned()))
                    as Box<dyn std::error::Error + Send + Sync>)
            } else {
                Ok(calls)
            }
        });
        assert_eq!(value.unwrap(), 3);
        let mut calls = 0;
        let failed: ErpResult<()> = retry_when_busy(|| {
            calls += 1;
            Err(Box::new(ErpError("HTTP 403 Forbidden".to_owned())))
        });
        assert!(failed.is_err());
        assert_eq!(calls, 1);
    }

    #[test]
    fn parses_dashboard_chart_response_with_labels_and_datasets() {
        let payload = json!({
            "labels": ["Jan", "Feb", "Mar"],
            "datasets": [
                { "name": "Revenue", "values": [1200.5, 1850, "2400.25"], "chartType": "bar" }
            ],
            "yMarkers": [{ "label": "Target", "value": 2000 }],
            "type": "Bar"
        });
        let parsed = parse_dashboard_chart_response("Monthly Revenue", "Line", &payload);
        assert_eq!(parsed.chart_name, "Monthly Revenue");
        assert_eq!(parsed.chart_type, "Bar");
        assert_eq!(parsed.labels, vec!["Jan", "Feb", "Mar"]);
        assert_eq!(parsed.datasets.len(), 1);
        assert_eq!(parsed.datasets[0].name, "Revenue");
        assert_eq!(parsed.datasets[0].values, vec![1200.5, 1850.0, 2400.25]);
        assert_eq!(parsed.y_markers, vec![2000.0]);
    }

    #[test]
    fn parses_number_card_scalar_and_object_results() {
        let scalar = parse_number_card_result(&json!(42));
        assert_eq!(scalar.value, 42.0);
        assert_eq!(scalar.formatted_value, "42");

        let obj = parse_number_card_result(&json!({
            "value": 128450.5,
            "fieldtype": "Currency",
            "stats_time_interval": "Monthly"
        }));
        assert_eq!(obj.value, 128450.5);
        assert_eq!(obj.formatted_value, "128450.50");
        assert_eq!(obj.fieldtype, "Currency");
        assert_eq!(obj.stats_time_interval.as_deref(), Some("Monthly"));
    }

    #[test]
    fn parses_kanban_boards_with_stringified_and_array_orders() {
        let payload = json!([
            {
                "name": "Task Board",
                "reference_doctype": "Task",
                "field_name": "status",
                "private": 0,
                "columns": [
                    {
                        "column_name": "Open",
                        "status": "Active",
                        "indicator": "Blue",
                        "order": "[\"TASK-001\", \"TASK-002\"]"
                    },
                    {
                        "column_name": "Completed",
                        "status": "Active",
                        "indicator": "Green",
                        "order": ["TASK-003"]
                    }
                ]
            }
        ]);
        let boards = parse_kanban_boards(&payload);
        assert_eq!(boards.len(), 1);
        assert_eq!(boards[0].name, "Task Board");
        assert_eq!(boards[0].columns.len(), 2);
        assert_eq!(boards[0].columns[0].order, vec!["TASK-001", "TASK-002"]);
        assert_eq!(boards[0].columns[1].order, vec!["TASK-003"]);
    }

    #[test]
    fn parses_calendar_events_using_field_map() {
        let field_map = CalendarFieldMap {
            start: "posting_date".to_owned(),
            end: "due_date".to_owned(),
            id: "name".to_owned(),
            title: "customer_name".to_owned(),
            all_day: Some("all_day".to_owned()),
            convert_to_user_tz: None,
            status: Some("status".to_owned()),
            color: Some("color".to_owned()),
        };
        let payload = json!([
            {
                "name": "DOC-001",
                "customer_name": "Acme Trading",
                "posting_date": "2026-12-03",
                "due_date": "2026-12-05",
                "all_day": 1,
                "status": "Unpaid",
                "color": "amber"
            }
        ]);
        let events = parse_calendar_events(&payload, &field_map);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].id, "DOC-001");
        assert_eq!(events[0].title, "Acme Trading");
        assert_eq!(events[0].start, "2026-12-03");
        assert_eq!(events[0].end, "2026-12-05");
        assert!(events[0].all_day);
        assert_eq!(events[0].status, "Unpaid");
        assert_eq!(events[0].color, "amber");
    }

    #[test]
    fn builds_encoded_download_pdf_url_and_parses_print_formats() {
        let url = build_download_pdf_url(
            "http://127.0.0.1:18087/",
            "Sales Invoice",
            "ACC-SINV-2026-0001",
            Some("Pos Invoice Format"),
            false,
            Some("Main Letterhead"),
        );
        assert_eq!(
            url,
            "http://127.0.0.1:18087/api/method/frappe.utils.print_format.download_pdf?doctype=Sales%20Invoice&name=ACC-SINV-2026-0001&no_letterhead=0&format=Pos%20Invoice%20Format&letterhead=Main%20Letterhead"
        );

        let url_no_lh = build_download_pdf_url(
            "http://127.0.0.1:18087",
            "Task",
            "TASK-1",
            None,
            true,
            Some("Ignored"),
        );
        assert_eq!(
            url_no_lh,
            "http://127.0.0.1:18087/api/method/frappe.utils.print_format.download_pdf?doctype=Task&name=TASK-1&no_letterhead=1"
        );

        let formats = parse_print_formats(&json!([
            {"name": "Standard", "standard": "Yes"},
            {"name": "Compact Receipt", "standard": "No", "default_print_language": "en"}
        ]));
        assert_eq!(formats.len(), 2);
        assert_eq!(formats[0].name, "Standard");
        assert_eq!(formats[1].name, "Compact Receipt");
        assert!(!formats[1].standard);
    }
}
