// Khitmee Desktop native Frappe rendering engine.
#![allow(unused_imports, dead_code)]
use crate::*;
#[cfg(feature = "encrypted-catalog")]
use khitmee_catalog::{hex_key, load_or_create_key, EncryptedStore};
use khitmee_catalog::{CatalogIndex, CatalogItem};
use khitmee_erp::sysdefaults::SysDefaults;
use khitmee_erp::{ErpClient, SaleItem};
use slint::{ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::HashMap;
use std::env;
use std::rc::Rc;

#[derive(Clone)]
pub(crate) struct LineState {
    pub(crate) item: CatalogItem,
    pub(crate) qty: f64,
}

pub(crate) struct PilotState {
    pub(crate) catalog: CatalogIndex,
    pub(crate) by_code: HashMap<String, CatalogItem>,
    pub(crate) catalog_size: usize,
    pub(crate) lines: Vec<LineState>,
    pub(crate) invoices: Vec<InvoiceSeed>,
    pub(crate) counter_catalog_rows: usize,
    pub(crate) counter_invoice_rows: usize,
    pub(crate) counter_data_loaded: bool,
    pub(crate) counter_boot_pending: bool,
    pub(crate) counter_boot_ready: bool,
    pub(crate) counter_boot_generation: crate::runtime::RouteGeneration,
    pub(crate) invoice_generation: crate::runtime::RouteGeneration,
    pub(crate) catalog_generation: crate::runtime::RouteGeneration,
    pub(crate) counter_submit_generation: crate::runtime::RouteGeneration,
    pub(crate) pending_counter_print: Option<crate::PendingCounterPrint>,
    pub(crate) invoice_filter: String,
    pub(crate) invoice_limit: usize,
    pub(crate) invoice_sort_ascending: bool,
    pub(crate) invoice_detail_name: String,
    pub(crate) client_voucher_id: String,
    pub(crate) warehouses: Vec<(String, String)>,
    pub(crate) customers: Vec<(String, String)>,
    pub(crate) payment_modes: Vec<(String, String)>,
    pub(crate) print_formats: Vec<String>,
    pub(crate) customer_search_generation: crate::runtime::RouteGeneration,
    pub(crate) warehouse: String,
    pub(crate) target_warehouse: String,
    pub(crate) transfer_mode: String,
    pub(crate) outgoing_stock_entry: String,
    pub(crate) customer: String,
    pub(crate) payment_mode: String,
    pub(crate) print_format: String,
    pub(crate) price_list: String,
    pub(crate) print_endpoint: String,
    pub(crate) print_token: String,
    pub(crate) runtime_config: Option<ErpRuntimeConfig>,
    pub(crate) erp_client: Option<ErpClient>,
    pub(crate) sysdefaults: SysDefaults,
    pub(crate) invoice_detail_doc: Option<serde_json::Value>,
    pub(crate) invoice_detail_fields: Vec<DetailField>,
    pub(crate) invoice_detail_items: Vec<InvoiceDetailItem>,
    pub(crate) invoice_detail_dirty: bool,
    pub(crate) invoice_detail_editing_index: i32,
    pub(crate) frappe_doctypes: Vec<String>,
    pub(crate) frappe_active_doctype: usize,
    pub(crate) frappe_metadata: HashMap<String, serde_json::Value>,
    pub(crate) frappe_boot: Option<serde_json::Value>,
    pub(crate) frappe_active_workspace: String,
    pub(crate) frappe_icon_sprites: HashMap<String, String>,
    pub(crate) frappe_icon_cache: HashMap<String, slint::Image>,
    pub(crate) frappe_currency_symbols: HashMap<String, String>,
    pub(crate) frappe_nav_targets: Vec<Option<String>>,
    pub(crate) frappe_filter: String,
    pub(crate) frappe_filters: HashMap<String, String>,
    pub(crate) frappe_filter_signature: String,
    pub(crate) frappe_sort_field: String,
    pub(crate) frappe_sort_ascending: bool,
    pub(crate) frappe_active_tab: usize,
    pub(crate) frappe_collapsed_sections: Vec<String>,
    pub(crate) frappe_current_document: String,
    pub(crate) frappe_current_document_payload: Option<serde_json::Value>,
    pub(crate) frappe_form_dirty: bool,
    pub(crate) frappe_list_fields: Vec<String>,
    pub(crate) frappe_tree_expanded: Vec<String>,
    pub(crate) frappe_limit: usize,
    pub(crate) frappe_page_size: usize,
}

#[derive(Clone)]
pub(crate) struct InvoiceSeed {
    pub(crate) name: String,
    pub(crate) customer: String,
    pub(crate) posting_date: String,
    pub(crate) due_date: String,
    pub(crate) total: f64,
    pub(crate) status: String,
}

pub(crate) fn new_client_voucher_id() -> String {
    format!(
        "native-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default()
    )
}

#[derive(Clone)]
pub(crate) struct ErpRuntimeConfig {
    pub(crate) base_url: String,
    pub(crate) username: String,
    pub(crate) password: String,
    pub(crate) warehouse: String,
    pub(crate) price_list: String,
    pub(crate) outcome_path: Option<String>,
}

impl ErpRuntimeConfig {
    pub(crate) fn for_session(client: &ErpClient, username: &str) -> Self {
        Self {
            base_url: client.base_url().to_owned(),
            username: username.to_owned(),
            password: String::new(),
            warehouse: env::var("KHITMEE_ERP_WAREHOUSE").unwrap_or_default(),
            price_list: env::var("KHITMEE_ERP_PRICE_LIST")
                .unwrap_or_else(|_| "Standard Selling".into()),
            outcome_path: env::var("KHITMEE_NATIVE_OUTCOME").ok(),
        }
    }

    pub(crate) fn from_env() -> Option<Self> {
        // Accept the same aliases as the Desk auto-login (KHITMEE_ERP_USER/PASS).
        let username = env::var("KHITMEE_ERP_USERNAME")
            .or_else(|_| env::var("KHITMEE_ERP_USER"))
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "Administrator".into());
        let _ = FRAPPE_SESSION_USER.set(username.clone());
        Some(Self {
            base_url: env::var("KHITMEE_ERP_URL").ok()?,
            username,
            password: env::var("KHITMEE_ERP_PASSWORD")
                .or_else(|_| env::var("KHITMEE_ERP_PASS"))
                .unwrap_or_default(),
            warehouse: env::var("KHITMEE_ERP_WAREHOUSE").unwrap_or_default(),
            price_list: env::var("KHITMEE_ERP_PRICE_LIST")
                .unwrap_or_else(|_| "Standard Selling".into()),
            outcome_path: env::var("KHITMEE_NATIVE_OUTCOME").ok(),
        })
    }
}

pub(crate) fn choose_default_warehouse(
    configured: &str,
    pos_profile: &str,
    user_default: &str,
    warehouses: &[(String, String)],
) -> String {
    let accessible = |candidate: &str| {
        !candidate.trim().is_empty()
            && warehouses
                .iter()
                .any(|(_, value)| value == candidate.trim())
    };
    for candidate in [configured, pos_profile, user_default] {
        if accessible(candidate) {
            return candidate.trim().to_owned();
        }
    }
    warehouses
        .first()
        .map(|(_, value)| value.clone())
        .unwrap_or_default()
}

pub(crate) fn tabular_bold_width_px(text: &str) -> f32 {
    text.chars()
        .map(|character| match character {
            '0'..='9' => 13.359375,
            '.' | ',' => 7.265625,
            '-' => 7.953125,
            _ => 13.359375,
        })
        .sum()
}

pub(crate) fn write_native_outcome(path: &str, client_voucher_id: &str, response: &serde_json::Value) {
    if let Some(parent) = std::path::Path::new(path).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let voucher_no = response
        .get("voucher_no")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let evidence = serde_json::json!({
        "schemaVersion": 1,
        "adapter": "khitmee-desktop-ui-submit",
        "authoritative": true,
        "used_fixture_substitution": false,
        "client_voucher_id": client_voucher_id,
        "response": response,
        "voucher_no": voucher_no,
    });
    let _ = std::fs::write(
        path,
        serde_json::to_string_pretty(&evidence).unwrap_or_default()
            + "
",
    );
}

pub(crate) fn money(value: f64) -> String {
    let value = if value == 0.0 { 0.0 } else { value };
    format!("{value:.2}")
}

pub(crate) fn edited_quantity(value: &str) -> Option<f64> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        Some(0.0)
    } else {
        trimmed.parse::<f64>().ok().map(|parsed| parsed.max(0.0))
    }
}

pub(crate) fn qty(value: f64) -> String {
    let value = if value == 0.0 { 0.0 } else { value };
    if (value.fract()).abs() < f64::EPSILON {
        format!("{value:.0}")
    } else {
        format!("{value:.3}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_string()
    }
}

pub(crate) fn slint_model<T: 'static + Clone>(rows: Vec<T>) -> ModelRc<T> {
    Rc::new(VecModel::from(rows)).into()
}


pub(crate) static FRAPPE_SESSION_USER: std::sync::OnceLock<String> = std::sync::OnceLock::new();

#[cfg(test)]
mod tests {
    use super::choose_default_warehouse;

    fn warehouses() -> Vec<(String, String)> {
        vec![
            ("Shop".into(), "Shop - KMD".into()),
            ("Hub".into(), "Hub - KMD".into()),
        ]
    }

    #[test]
    fn default_warehouse_prefers_pos_profile_over_user_default() {
        assert_eq!(
            choose_default_warehouse("", "Hub - KMD", "Shop - KMD", &warehouses()),
            "Hub - KMD"
        );
    }

    #[test]
    fn default_warehouse_falls_back_to_first_accessible_warehouse() {
        assert_eq!(
            choose_default_warehouse("", "Missing", "Also missing", &warehouses()),
            "Shop - KMD"
        );
    }

    #[test]
    fn configured_warehouse_remains_an_explicit_override() {
        assert_eq!(
            choose_default_warehouse("Hub - KMD", "Shop - KMD", "", &warehouses()),
            "Hub - KMD"
        );
    }
}
