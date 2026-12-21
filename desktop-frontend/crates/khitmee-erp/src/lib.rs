pub mod report;
pub mod counter_sale;
pub mod sysdefaults;
mod user_settings;
pub mod views;
pub mod workspace;
pub mod write_path;

use reqwest::blocking::Client;
use reqwest::cookie::{CookieStore, Jar};
use reqwest::Url;
use serde_json::{json, Value};
use std::error::Error;
use std::sync::{Arc, RwLock};
use std::fmt::{Display, Formatter};
use sysdefaults::SysDefaults;

#[derive(Debug)]
pub struct ErpError(pub String);

impl Display for ErpError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl Error for ErpError {}

pub type ErpResult<T> = Result<T, Box<dyn Error + Send + Sync>>;

#[derive(Clone)]
pub struct ErpClient {
    base_url: String,
    username: String,
    client: Client,
    session_cookies: Option<Arc<Jar>>,
    csrf_token: Arc<RwLock<Option<String>>>,
    sysdefaults_cache: Arc<RwLock<Option<SysDefaults>>>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SaleItem {
    pub item_code: String,
    pub qty: f64,
    pub uom: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate: Option<f64>,
}

const DEFAULT_HTTP_CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
const DEFAULT_HTTP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const PRINT_COMPANION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

pub(crate) fn default_http_client_builder() -> reqwest::blocking::ClientBuilder {
    Client::builder()
        .connect_timeout(DEFAULT_HTTP_CONNECT_TIMEOUT)
        .timeout(DEFAULT_HTTP_TIMEOUT)
}

fn validate_print_endpoint(endpoint: &str) -> Result<Url, ErpError> {
    let url = Url::parse(endpoint.trim())
        .map_err(|err| ErpError(format!("invalid print companion URL: {err}")))?;
    match url.scheme() {
        "https" => Ok(url),
        "http" => {
            let is_loopback = match url.host_str() {
                Some(host) if host.eq_ignore_ascii_case("localhost") => true,
                Some(host) => host
                    .trim_start_matches('[')
                    .trim_end_matches(']')
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback()),
                None => false,
            };
            if is_loopback {
                Ok(url)
            } else {
                Err(ErpError(
                    "print companion endpoint must use loopback http:// or https://".to_owned(),
                ))
            }
        }
        _ => Err(ErpError(
            "print companion endpoint must use http:// or https://".to_owned(),
        )),
    }
}

impl ErpClient {
    pub fn login(base_url: &str, username: &str, password: &str) -> ErpResult<Self> {
        let base_url = base_url.trim_end_matches('/').to_owned();
        let client = default_http_client_builder().cookie_store(true).build()?;
        let response = client
            .post(format!("{base_url}/api/method/login"))
            .json(&json!({"usr": username, "pwd": password}))
            .send()?;
        if !response.status().is_success() {
            return Err(Box::new(ErpError(format!(
                "ERP login failed with HTTP {}",
                response.status()
            ))));
        }
        Ok(Self {
            base_url,
            username: username.to_owned(),
            client,
            session_cookies: None,
            csrf_token: Arc::new(RwLock::new(None)),
            sysdefaults_cache: Arc::new(RwLock::new(None)),
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn username(&self) -> &str {
        &self.username
    }

    pub fn with_verified_username(mut self, username: &str) -> Self {
        self.username = username.to_owned();
        self
    }

    pub fn session_sid(&self) -> Option<String> {
        let url = Url::parse(&format!("{}/", self.base_url)).ok()?;
        let cookies = self.session_cookies.as_ref()?.cookies(&url)?;
        cookies
            .to_str()
            .ok()?
            .split(';')
            .find_map(|entry| entry.trim().strip_prefix("sid="))
            .filter(|sid| !sid.is_empty() && !sid.eq_ignore_ascii_case("Guest"))
            .map(str::to_owned)
    }

    /// Attach a previously validated Frappe SID to a normal session cookie jar.
    pub fn from_session_sid(base_url: &str, sid: &str) -> ErpResult<Self> {
        let base_url = workspace::normalize_server_url(base_url).map_err(ErpError)?;
        let url = Url::parse(&format!("{base_url}/"))?;
        if sid.is_empty()
            || sid.eq_ignore_ascii_case("Guest")
            || sid.bytes().any(|byte| {
                !byte.is_ascii_graphic() || matches!(byte, b';' | b',' | b'"' | b'\\')
            })
        {
            return Err(ErpError("Invalid ERP session cookie".into()).into());
        }
        let jar = Arc::new(Jar::default());
        let secure = if url.scheme() == "https" { "; Secure" } else { "" };
        jar.add_cookie_str(&format!("sid={sid}; Path=/; HttpOnly{secure}"), &url);
        let client = default_http_client_builder()
            .cookie_provider(jar.clone())
            .build()?;
        Ok(Self {
            base_url,
            username: String::new(),
            client,
            session_cookies: Some(jar),
            csrf_token: Arc::new(RwLock::new(None)),
            sysdefaults_cache: Arc::new(RwLock::new(None)),
        })
    }

    pub fn http_client(&self) -> &Client {
        &self.client
    }

    pub fn csrf_token(&self) -> Option<String> {
        self.csrf_token.read().ok().and_then(|token| token.clone())
    }

    /// Reuses the Desk CSRF token issued earlier to this same session.
    pub fn set_csrf_token(&self, token: String) {
        if let Ok(mut slot) = self.csrf_token.write() {
            *slot = Some(token);
        }
    }

    pub fn post_method(&self, endpoint: &str, payload: &Value) -> ErpResult<Value> {
        let body = self.post_method_body(endpoint, payload)?;
        Ok(body.get("message").cloned().unwrap_or(body))
    }

    pub fn post_method_body(&self, endpoint: &str, payload: &Value) -> ErpResult<Value> {
        let mut request = self
            .client
            .post(format!("{}/api/method/{endpoint}", self.base_url))
            .json(payload);
        if endpoint == "frappe.desk.query_report.run" {
            // Desk allows synchronous script reports to run past the client's default timeout.
            request = request.timeout(std::time::Duration::from_secs(55));
        }
        if let Some(token) = self.csrf_token() {
            request = request.header("X-Frappe-CSRF-Token", token);
        }
        Self::decode_method_body(request.send()?)
    }

    fn decode_method_response(response: reqwest::blocking::Response) -> ErpResult<Value> {
        let body = Self::decode_method_body(response)?;
        Ok(body.get("message").cloned().unwrap_or(body))
    }

    fn decode_method_body(response: reqwest::blocking::Response) -> ErpResult<Value> {
        let status = response.status();
        let body = response
            .json::<Value>()
            .unwrap_or_else(|_| json!({"error": "non-json ERP response"}));
        if !status.is_success() {
            return Err(Box::new(ErpError(format!("HTTP {status}: {}", compact_error(&body)))));
        }
        Ok(body)
    }

    pub fn get_method(&self, endpoint: &str, query: &[(&str, &str)]) -> ErpResult<Value> {
        let mut request = self
            .client
            .get(format!("{}/api/method/{endpoint}", self.base_url))
            .query(query);
        if let Some(token) = self.csrf_token() {
            request = request.header("X-Frappe-CSRF-Token", token);
        }
        let response = request.send()?;
        let status = response.status();
        let body = response
            .json::<Value>()
            .unwrap_or_else(|_| json!({"error": "non-json ERP response"}));
        if !status.is_success() {
            return Err(Box::new(ErpError(format!("HTTP {status}: {}", compact_error(&body)))));
        }
        Ok(body.get("message").cloned().unwrap_or(body))
    }

    pub fn group_by_count(&self, doctype: &str, current_filters: &[Value], field: &str) -> ErpResult<Value> {
        let filter_field = if field == "assigned_to" { "_assign" } else { field };
        let current_filters = current_filters.iter()
            .filter_map(Value::as_array)
            .map(|row| &row[..row.len().min(4)])
            .filter(|row| !row.iter().any(|part| part.as_str() == Some(filter_field)))
            .collect::<Vec<_>>();
        self.post_method(
            "frappe.desk.listview.get_group_by_count",
            &json!({
                "doctype": doctype,
                "current_filters": serde_json::to_string(&current_filters)?,
                "field": field,
            }),
        )
    }

    pub fn sidebar_stats(&self, doctype: &str, current_filters: &[Value]) -> ErpResult<Value> {
        let filters = current_filters.iter()
            .filter_map(Value::as_array)
            .map(|row| &row[..row.len().min(4)])
            .collect::<Vec<_>>();
        let filters = serde_json::to_string(&filters)?;
        self.get_method(
            "frappe.desk.reportview.get_sidebar_stats",
            &[("stats", "[\"_user_tags\"]"), ("doctype", doctype), ("filters", filters.as_str())],
        )
    }

    pub fn get_bytes(&self, path_and_query: &str) -> ErpResult<Vec<u8>> {
        let trimmed = path_and_query.trim_start_matches('/');
        let mut request = self
            .client
            .get(format!("{}/{}", self.base_url, trimmed));
        if let Some(token) = self.csrf_token() {
            request = request.header("X-Frappe-CSRF-Token", token);
        }
        let response = request.send()?;
        let status = response.status();
        if !status.is_success() {
            let text = response.text().unwrap_or_default();
            return Err(Box::new(ErpError(format!(
                "ERP request {trimmed} failed with HTTP {status}: {}",
                text.chars().take(240).collect::<String>()
            ))));
        }
        Ok(response.bytes()?.to_vec())
    }

    pub fn app_html(&self) -> ErpResult<String> {
        let response = self.client.get(format!("{}/app", self.base_url)).send()?;
        if !response.status().is_success() {
            return Err(Box::new(ErpError(format!(
                "ERP desk boot page failed with HTTP {}",
                response.status()
            ))));
        }
        let html = response.text()?;
        if let Some(token) = extract_csrf_token(&html) {
            if let Ok(mut slot) = self.csrf_token.write() {
                *slot = Some(token);
            }
        }
        Ok(html)
    }

    pub fn sync_catalog(
        &self,
        warehouse: &str,
        price_list: &str,
        state: Option<&str>,
        customer: Option<&str>,
    ) -> ErpResult<Value> {
        self.post_method(
            "khitmee_ops.api.catalog.sync_catalog",
            &json!({
                "warehouse": warehouse,
                "price_list": price_list,
                "state": state.unwrap_or(""),
                "customer": customer.unwrap_or(""),
            }),
        )
    }

    pub fn asset_text(&self, path: &str) -> ErpResult<String> {
        let path = path.trim_start_matches('/');
        let response = self.client.get(format!("{}/{}", self.base_url, path)).send()?;
        if !response.status().is_success() {
            return Err(Box::new(ErpError(format!(
                "ERP asset {path} failed with HTTP {}",
                response.status()
            ))));
        }
        Ok(response.text()?)
    }

    pub fn doctype_metadata(&self, doctype: &str) -> ErpResult<Value> {
        self.post_method(
            "frappe.desk.form.load.getdoctype",
            &json!({ "doctype": doctype }),
        )
    }

    pub fn doctype_metadata_with_parent(&self, doctype: &str) -> ErpResult<Value> {
        self.post_method(
            "frappe.desk.form.load.getdoctype",
            &json!({ "doctype": doctype, "with_parent": 1 }),
        )
    }

    pub fn document_count(&self, doctype: &str, filters: &[(String, String)]) -> ErpResult<i64> {
        let filters = json!(filters
            .iter()
            .filter(|(_, value)| !value.trim().is_empty())
            .map(|(field, value)| json!([doctype, field, "like", format!("%{}%", value.trim())]))
            .collect::<Vec<_>>());
        self.document_count_raw(doctype, filters)
    }

    pub fn document_count_raw(&self, doctype: &str, filters: Value) -> ErpResult<i64> {
        let payload = self.post_method(
            "frappe.desk.reportview.get_count",
            &json!({ "doctype": doctype, "filters": filters }),
        )?;
        Ok(payload.as_i64().unwrap_or(0))
    }

    pub fn document_list(
        &self,
        doctype: &str,
        fieldnames: &[String],
        filters: &[(String, String)],
        start: usize,
        limit: usize,
        order_by: &str,
    ) -> ErpResult<Value> {
        let filters = json!(filters
            .iter()
            .filter(|(_, value)| !value.trim().is_empty())
            .map(|(field, value)| json!([doctype, field, "like", format!("%{}%", value.trim())]))
            .collect::<Vec<_>>());
        self.document_list_raw(doctype, fieldnames, filters, start, limit, order_by)
    }

    pub fn document_list_raw(
        &self,
        doctype: &str,
        fieldnames: &[String],
        filters: Value,
        start: usize,
        limit: usize,
        order_by: &str,
    ) -> ErpResult<Value> {
        let fields = std::iter::once("name".to_owned())
            .chain(fieldnames.iter().cloned())
            .map(|field| format!("`tab{}`.`{}`", doctype, field))
            .collect::<Vec<_>>();
        self.post_method(
            "frappe.desk.reportview.get",
            &json!({
                "doctype": doctype,
                "fields": fields,
                "filters": filters,
                "order_by": order_by,
                "start": start,
                "page_length": limit,
                "view": "List",
                "with_comment_count": true
            }),
        )
    }

    pub fn get_document(&self, doctype: &str, name: &str) -> ErpResult<Value> {
        let response = self
            .client
            .get(format!(
                "{}/api/resource/{}/{}",
                self.base_url,
                percent_encode(doctype),
                percent_encode(name)
            ))
            .send()?;
        let status = response.status();
        let body = response
            .json::<Value>()
            .unwrap_or_else(|_| json!({"error": "non-json ERP response"}));
        if !status.is_success() {
            return Err(Box::new(ErpError(format!("HTTP {status}: {}", compact_error(&body)))));
        }
        Ok(body.get("data").cloned().unwrap_or(body))
    }

    pub fn sales_invoice_list(
        &self,
        filter: &str,
        start: usize,
        limit: usize,
        ascending: bool,
    ) -> ErpResult<Value> {
        let filters = if filter.trim().is_empty() {
            json!([])
        } else {
            json!([[
                "Sales Invoice",
                "name",
                "like",
                format!("%{}%", filter.trim())
            ]])
        };
        self.post_method(
            "frappe.desk.reportview.get",
            &json!({
                "doctype": "Sales Invoice",
                "fields": [
                    "`tabSales Invoice`.`name`",
                    "`tabSales Invoice`.`customer_name`",
                    "`tabSales Invoice`.`status`",
                    "`tabSales Invoice`.`posting_date`",
                    "`tabSales Invoice`.`due_date`",
                    "`tabSales Invoice`.`grand_total`"
                ],
                "filters": filters,
                "order_by": if ascending { "name asc" } else { "name desc" },
                "start": start,
                "page_length": limit,
                "view": "List",
                "with_comment_count": false
            }),
        )
    }

    pub fn sales_invoice_detail(&self, name: &str) -> ErpResult<Value> {
        self.post_method(
            "frappe.client.get",
            &json!({
                "doctype": "Sales Invoice",
                "name": name,
            }),
        )
    }

    pub fn save_document(&self, doc: &Value) -> ErpResult<Value> {
        self.savedocs(doc, "Save")
    }

    pub fn submit_document(&self, doc: &Value) -> ErpResult<Value> {
        self.savedocs(doc, "Submit")
    }

    pub fn cancel_document(&self, doctype: &str, name: &str) -> ErpResult<Value> {
        self.cancel_form_document(doctype, name, None)
    }

    pub fn save_sales_invoice(&self, doc: &Value) -> ErpResult<Value> {
        self.post_method("frappe.client.save", &json!({ "doc": doc.to_string() }))
    }

    pub fn submit_sales_invoice(&self, doc: &Value) -> ErpResult<Value> {
        self.post_method("frappe.client.submit", &json!({ "doc": doc.to_string() }))
    }

    pub fn cancel_sales_invoice(&self, name: &str) -> ErpResult<Value> {
        self.post_method(
            "frappe.client.cancel",
            &json!({ "doctype": "Sales Invoice", "name": name }),
        )
    }

    pub fn sales_invoice_count(&self, filter: &str) -> ErpResult<usize> {
        let filters = if filter.trim().is_empty() {
            json!([])
        } else {
            json!([[
                "Sales Invoice",
                "name",
                "like",
                format!("%{}%", filter.trim())
            ]])
        };
        let value = self.post_method(
            "frappe.desk.reportview.get_count",
            &json!({
                "doctype": "Sales Invoice",
                "filters": filters,
                "fields": [],
                "distinct": false,
                "limit": 1001
            }),
        )?;
        Ok(value.as_u64().unwrap_or_default() as usize)
    }

    pub fn print_receipt(endpoint: &str, token: &str, payload: &Value) -> ErpResult<Value> {
        let validated_url = validate_print_endpoint(endpoint)?;
        let client = Client::builder()
            .connect_timeout(std::time::Duration::from_secs(5))
            .timeout(PRINT_COMPANION_TIMEOUT)
            .build()?;
        let mut request = client.post(validated_url).json(payload);
        if !token.is_empty() {
            request = request.header("X-Khitmee-Print-Token", token);
        }
        let response = request.send()?;
        if !response.status().is_success() {
            return Err(Box::new(ErpError(format!(
                "print companion returned HTTP {}",
                response.status()
            ))));
        }
        Ok(response.json().unwrap_or_else(|_| json!({})))
    }

    pub fn submit_sale(
        &self,
        client_voucher_id: &str,
        warehouse: &str,
        customer: &str,
        price_list: &str,
        items: &[SaleItem],
        payment_mode: Option<&str>,
        printer_type: &str,
        terms: &counter_sale::SaleTerms,
    ) -> ErpResult<Value> {
        let sale = counter_sale::SaleSubmission::new(
            client_voucher_id, warehouse, customer, price_list, items, payment_mode,
            printer_type, None, terms,
        );
        Ok(self.send_counter_sale(&sale)?)
    }

    pub fn submit_transfer(
        &self,
        client_voucher_id: &str,
        source_warehouse: &str,
        target_warehouse: &str,
        transfer_mode: &str,
        outgoing_stock_entry: Option<&str>,
        items: &[SaleItem],
        printer_type: &str,
    ) -> ErpResult<Value> {
        self.post_method(
            "khitmee_ops.api.vouchers.submit_transfer",
            &json!({
                "client_voucher_id": client_voucher_id,
                "source_warehouse": source_warehouse,
                "target_warehouse": target_warehouse,
                "transfer_mode": transfer_mode,
                "outgoing_stock_entry": outgoing_stock_entry,
                "items": items,
                "printer_type": printer_type,
            }),
        )
    }
}

fn extract_csrf_token(html: &str) -> Option<String> {
    for marker in ["frappe.csrf_token = \"", "window.csrf_token = \""] {
        if let Some(start) = html.find(marker) {
            let rest = &html[start + marker.len()..];
            if let Some(end) = rest.find('"') {
                return Some(rest[..end].to_owned());
            }
        }
    }
    None
}

pub fn percent_encode(value: &str) -> String {
    value
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (byte as char).to_string(),
            _ => format!("%{byte:02X}"),
        })
        .collect()
}



/// Converts an ERP/transport error into a short message suitable for user-facing banners.
///
/// Frappe failures often arrive as serialized exception payloads (`exc_type` and
/// `_server_messages`) and reqwest failures as nested transport errors. This helper keeps
/// raw JSON, Python exception names, and HTML markup out of the UI.
pub fn friendly_message(err: &(dyn Error + 'static)) -> String {
    if let Some(reqwest_err) = find_reqwest_error(err) {
        let lower = reqwest_err.to_string().to_ascii_lowercase();
        if reqwest_err.is_connect()
            || reqwest_err.is_timeout()
            || lower.contains("connection refused")
            || lower.contains("timed out")
            || lower.contains("timeout")
        {
            return format!(
                "Can't reach {}. Is ERPNext running?",
                reqwest_server_label(reqwest_err)
            );
        }
    }
    friendly_erp_text(&err.to_string())
}

/// Returns true when an ERP failure indicates that the authenticated session is no longer valid.
pub fn is_session_expired_error(err: &(dyn Error + 'static)) -> bool {
    let text = err.to_string().to_ascii_lowercase();
    if text.contains("http 401")
        || text.contains("401 unauthorized")
        || text.contains("authenticationerror")
        || text.contains("session expired")
        || text.contains("invalid session")
        || text.contains("session stopped")
        || text.contains("not logged in")
        || text.contains("login required")
        || text.contains("logged in as guest")
        || text.contains("user is guest")
        || text.contains("guest user")
        || text.contains("guest is not permitted")
    {
        return true;
    }
    if let Some(body) = parse_embedded_json(&err.to_string()) {
        if body
            .get("exc_type")
            .and_then(Value::as_str)
            .is_some_and(|exc| exc == "AuthenticationError" || exc == "SessionStopped")
        {
            return true;
        }
        if body
            .get("session_expired")
            .and_then(Value::as_i64)
            .is_some_and(|flag| flag == 1)
        {
            return true;
        }
    }
    false
}

fn find_reqwest_error<'a>(
    mut err: &'a (dyn Error + 'static),
) -> Option<&'a reqwest::Error> {
    loop {
        if let Some(reqwest_err) = err.downcast_ref::<reqwest::Error>() {
            return Some(reqwest_err);
        }
        err = err.source()?;
    }
}

fn reqwest_server_label(err: &reqwest::Error) -> String {
    err.url()
        .and_then(|url| {
            url.host_str().map(|host| {
                if let Some(port) = url.port() {
                    format!("{host}:{port}")
                } else {
                    host.to_owned()
                }
            })
        })
        .unwrap_or_else(|| "ERPNext".to_owned())
}

fn friendly_erp_text(text: &str) -> String {
    let trimmed = text.trim();
    let lower = trimmed.to_ascii_lowercase();
    if trimmed.is_empty() {
        return generic_erp_message();
    }

    let body = parse_embedded_json(trimmed);
    let exc_type = body
        .as_ref()
        .and_then(|value| value.get("exc_type"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if exc_type == "AuthenticationError"
        || trimmed.contains("AuthenticationError")
        || lower.contains("invalid login credentials")
        || lower.contains("erp login failed with http 401")
    {
        return "Wrong username or password".to_owned();
    }
    if exc_type == "PermissionError"
        || trimmed.contains("PermissionError")
        || lower.contains("not permitted")
        || lower.contains("erp request failed with http 403")
    {
        return "You don't have permission to perform this action.".to_owned();
    }

    if let Some(body) = body.as_ref() {
        if let Some(message) = first_server_message(body) {
            return clean_user_message(&message);
        }
    }

    if !looks_like_json(trimmed) {
        return clean_user_message(trimmed);
    }
    generic_erp_message()
}

fn parse_embedded_json(text: &str) -> Option<Value> {
    if let Ok(value) = serde_json::from_str::<Value>(text) {
        return Some(value);
    }
    for (index, _) in text.char_indices().filter(|(_, ch)| *ch == '{') {
        if let Ok(value) = serde_json::from_str::<Value>(&text[index..]) {
            return Some(value);
        }
    }
    None
}

fn first_server_message(body: &Value) -> Option<String> {
    let messages = body.get("_server_messages")?.as_str()?;
    let parsed = serde_json::from_str::<Value>(messages).ok()?;
    let first = parsed.as_array()?.first()?;
    if let Some(raw) = first.as_str() {
        if let Ok(inner) = serde_json::from_str::<Value>(raw) {
            if let Some(message) = inner.get("message").and_then(Value::as_str) {
                return Some(message.to_owned());
            }
        }
        return Some(raw.to_owned());
    }
    first
        .get("message")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
}

fn clean_user_message(message: &str) -> String {
    let stripped = strip_html(message);
    let compact = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.is_empty() || looks_like_json(&compact) {
        generic_erp_message()
    } else {
        compact
    }
}

fn strip_html(input: &str) -> String {
    let input = input
        .replace("<br>", " ")
        .replace("<br/>", " ")
        .replace("<br />", " ")
        .replace("</p>", " ");
    let mut output = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => output.push(ch),
            _ => {}
        }
    }
    output
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

fn looks_like_json(text: &str) -> bool {
    let trimmed = text.trim();
    (trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'))
}

fn generic_erp_message() -> String {
    "Something went wrong while talking to ERPNext.".to_owned()
}

#[cfg(test)]
mod friendly_message_tests {
    use super::{friendly_message, ErpError};
    use serde_json::json;

    fn error_for(body: serde_json::Value) -> ErpError {
        ErpError(body.to_string())
    }

    #[test]
    fn friendly_message_maps_authentication_error() {
        let err = error_for(json!({
            "exc_type": "AuthenticationError",
            "exception": "frappe.exceptions.AuthenticationError: Invalid login credentials"
        }));
        assert_eq!(friendly_message(&err), "Wrong username or password");
    }

    #[test]
    fn friendly_message_maps_permission_error() {
        let err = error_for(json!({
            "exc_type": "PermissionError",
            "_server_messages": "[\"{\\\"message\\\":\\\"Not permitted\\\"}\"]"
        }));
        assert_eq!(
            friendly_message(&err),
            "You don't have permission to perform this action."
        );
    }

    #[test]
    fn friendly_message_uses_first_server_message_and_strips_html() {
        let err = error_for(json!({
            "_server_messages": "[\"{\\\"message\\\":\\\"<b>Item</b> is out of stock<br>for today\\\"}\"]"
        }));
        assert_eq!(friendly_message(&err), "Item is out of stock for today");
    }

    #[test]
    fn friendly_message_does_not_return_raw_json() {
        let err = error_for(json!({ "exc_type": "UnexpectedError", "detail": {"x": 1} }));
        let message = friendly_message(&err);
        assert!(!message.trim_start().starts_with('{'));
        assert_eq!(message, "Something went wrong while talking to ERPNext.");
    }

    #[test]
    fn friendly_message_maps_compact_login_failure() {
        let err = ErpError("ERP login failed with HTTP 401".to_owned());
        assert_eq!(friendly_message(&err), "Wrong username or password");
    }

    #[test]
    fn session_expiry_detects_auth_failures_without_tripping_on_403_or_guest_names() {
        assert!(crate::is_session_expired_error(&ErpError(
            "ERP request failed with HTTP 401: Unauthorized".to_owned()
        )));
        assert!(crate::is_session_expired_error(&ErpError(
            "Session expired (Guest)".to_owned()
        )));
        assert!(crate::is_session_expired_error(&ErpError(
            r#"{"exc_type":"AuthenticationError","session_expired":1}"#.to_owned()
        )));
        assert!(!crate::is_session_expired_error(&ErpError(
            "HTTP 403: PermissionError: Insufficient Permission for Company".to_owned()
        )));
        assert!(!crate::is_session_expired_error(&ErpError(
            "Customer Guest House is disabled".to_owned()
        )));
    }

    #[test]
    fn print_endpoint_validation_allows_loopback_and_https_only() {
        assert!(super::validate_print_endpoint("http://127.0.0.1:9191/print").is_ok());
        assert!(super::validate_print_endpoint("http://localhost:9191/print").is_ok());
        assert!(super::validate_print_endpoint("http://[::1]:9191/print").is_ok());
        assert!(super::validate_print_endpoint("https://printer.local/print").is_ok());
        assert!(super::validate_print_endpoint("http://192.168.1.50:9191/print").is_err());
        assert!(super::validate_print_endpoint("file:///etc/passwd").is_err());
    }
}

pub fn compact_error(body: &Value) -> String {
    for key in ["_error_message", "exception", "message"] {
        if let Some(message) = body.get(key).and_then(|value| value.as_str()) {
            return message.to_owned();
        }
    }
    if let Some(messages) = body
        .get("_server_messages")
        .and_then(|value| value.as_str())
    {
        if let Ok(parsed) = serde_json::from_str::<Value>(messages) {
            if let Some(first) = parsed.as_array().and_then(|items| items.first()) {
                if let Ok(message) =
                    serde_json::from_str::<Value>(first.as_str().unwrap_or_default())
                {
                    if let Some(text) = message.get("message").and_then(|value| value.as_str()) {
                        return text.to_owned();
                    }
                }
            }
        }
    }
    body.to_string().chars().take(300).collect()
}
