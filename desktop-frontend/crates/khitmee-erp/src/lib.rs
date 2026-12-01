pub mod report;
pub mod sysdefaults;
pub mod views;
pub mod workspace;
pub mod write_path;

use reqwest::blocking::Client;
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
    client: Client,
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

impl ErpClient {
    pub fn login(base_url: &str, username: &str, password: &str) -> ErpResult<Self> {
        let client = Client::builder().cookie_store(true).build()?;
        let response = client
            .post(format!(
                "{}/api/method/login",
                base_url.trim_end_matches('/')
            ))
            .json(&json!({"usr": username, "pwd": password}))
            .send()?;
        if !response.status().is_success() {
            return Err(Box::new(ErpError(format!(
                "ERP login failed with HTTP {}",
                response.status()
            ))));
        }
        let base_url = base_url.trim_end_matches('/').to_owned();
        // Frappe rotates/validates CSRF tokens in a browser-specific way. Reusing the
        // first token as a static default header makes subsequent POSTs fail with
        // CSRFTokenError; cookie-authenticated API calls are accepted without that
        // stale header.
        let client = Client::builder().cookie_store(true).build()?;
        // Re-login through the CSRF-aware client so its cookie jar is authoritative for calls.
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
            client,
            csrf_token: Arc::new(RwLock::new(None)),
            sysdefaults_cache: Arc::new(RwLock::new(None)),
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn http_client(&self) -> &Client {
        &self.client
    }

    pub fn csrf_token(&self) -> Option<String> {
        self.csrf_token.read().ok().and_then(|token| token.clone())
    }

    pub fn post_method(&self, endpoint: &str, payload: &Value) -> ErpResult<Value> {
        let mut request = self
            .client
            .post(format!("{}/api/method/{endpoint}", self.base_url))
            .json(payload);
        if let Some(token) = self.csrf_token() {
            request = request.header("X-Frappe-CSRF-Token", token);
        }
        let response = request.send()?;
        let status = response.status();
        let body = response
            .json::<Value>()
            .unwrap_or_else(|_| json!({"error": "non-json ERP response"}));
        if !status.is_success() {
            return Err(Box::new(ErpError(compact_error(&body))));
        }
        Ok(body.get("message").cloned().unwrap_or(body))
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
            return Err(Box::new(ErpError(compact_error(&body))));
        }
        Ok(body.get("message").cloned().unwrap_or(body))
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
            return Err(Box::new(ErpError(compact_error(&body))));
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
        self.post_method("frappe.client.save", &json!({ "doc": doc.to_string() }))
    }

    pub fn submit_document(&self, doc: &Value) -> ErpResult<Value> {
        self.post_method("frappe.client.submit", &json!({ "doc": doc.to_string() }))
    }

    pub fn cancel_document(&self, doctype: &str, name: &str) -> ErpResult<Value> {
        self.post_method(
            "frappe.client.cancel",
            &json!({ "doctype": doctype, "name": name }),
        )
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
        let client = Client::builder()
            .timeout(std::time::Duration::from_millis(2500))
            .build()?;
        let mut request = client.post(endpoint).json(payload);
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
    ) -> ErpResult<Value> {
        self.post_method(
            "khitmee_ops.api.vouchers.submit_sale",
            &json!({
                "client_voucher_id": client_voucher_id,
                "warehouse": warehouse,
                "customer": customer,
                "price_list": price_list,
                "items": items,
                "payment_mode": payment_mode,
                "printer_type": printer_type,
            }),
        )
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
