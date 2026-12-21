// Khitmee Desktop native Frappe rendering engine.
use crate::*;
use khitmee_catalog::{CatalogIndex, CatalogItem};
use khitmee_erp::counter_sale::{SaleTermSettings, SaleTerms};
use khitmee_erp::sysdefaults::SysDefaults;
use khitmee_erp::ErpClient;
use slint::{ModelRc, VecModel};
use std::collections::HashMap;
use std::env;
use std::rc::Rc;

#[derive(Clone)]
pub(crate) struct LineState {
    pub(crate) item: CatalogItem,
    pub(crate) qty: f64,
    pub(crate) valuation_rate: Option<f64>,
}

impl LineState {
    pub(crate) fn counter_rate(&self, transfer: bool) -> Option<f64> {
        if transfer { self.valuation_rate } else { Some(self.item.rate) }
    }
}

#[derive(Default)]
pub(crate) struct PilotState {
    pub(crate) catalog: CatalogIndex,
    pub(crate) by_code: HashMap<String, CatalogItem>,
    pub(crate) catalog_size: usize,
    pub(crate) lines: Vec<LineState>,
    pub(crate) invoices: Vec<InvoiceSeed>,
    pub(crate) counter_boot_pending: Option<&'static str>,
    pub(crate) counter_boot_mode: Option<&'static str>,
    pub(crate) counter_draft_mode: Option<&'static str>,
    pub(crate) counter_boot_generation: crate::runtime::RouteGeneration,
    pub(crate) invoice_generation: crate::runtime::RouteGeneration,
    pub(crate) counter_submit_generation: crate::runtime::RouteGeneration,
    pub(crate) counter_print_generation: crate::runtime::RouteGeneration,
    pub(crate) counter_submission: Option<String>,
    pub(crate) pending_sale: Option<super::sale_posting::PendingSale>,
    pub(crate) pending_transfer: Option<super::sale_posting::PendingTransfer>,
    pub(crate) corrects_sale: Option<String>,
    pub(crate) pending_counter_prints: std::collections::VecDeque<crate::PendingCounterPrint>,
    pub(crate) counter_recovery_owner: Option<(String, String)>,
    pub(crate) close_warned_at: Option<std::time::Instant>,
    pub(crate) invoice_filter: String,
    pub(crate) invoice_limit: usize,
    pub(crate) invoice_sort_ascending: bool,
    pub(crate) invoice_detail_name: String,
    pub(crate) client_voucher_id: String,
    pub(crate) warehouses: Vec<(String, String)>,
    pub(crate) customers: Vec<(String, String)>,
    pub(crate) customer_currencies: HashMap<String, String>,
    pub(crate) warehouse_companies: HashMap<String, String>,
    pub(crate) sale_term_settings: SaleTermSettings,
    pub(crate) payment_modes: Vec<(String, String)>,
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
    pub(crate) invoice_item_lookup_pending: bool,
    pub(crate) invoice_write_session: crate::runtime::RouteGeneration,
    pub(crate) pending_invoice_writes: std::collections::HashSet<String>,
    pub(crate) frappe_doctypes: Vec<String>,
    pub(crate) frappe_active_doctype: usize,
    pub(crate) desk_loads: super::integration::DeskLoads,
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
    pub(crate) frappe_list_preferences_doctype: String,
    pub(crate) frappe_list_saved_filters: Option<Vec<serde_json::Value>>,
    pub(crate) frappe_list_layout_columns: Option<Vec<serde_json::Value>>,
    pub(crate) frappe_list_group_by_fields: HashMap<String, Vec<String>>,
    pub(crate) frappe_list_route_filters: Option<Vec<serde_json::Value>>,
    pub(crate) frappe_sort_field: String,
    pub(crate) frappe_sort_ascending: bool,
    pub(crate) frappe_active_tab: usize,
    pub(crate) frappe_section_overrides: HashMap<(String, String), bool>,
    pub(crate) frappe_current_document: String,
    pub(crate) frappe_current_document_payload: Option<serde_json::Value>,
    pub(crate) frappe_form_dirty: bool,
    pub(crate) frappe_list_fields: Vec<String>,
    pub(crate) frappe_tree_expanded: Vec<String>,
    pub(crate) frappe_limit: usize,
    pub(crate) frappe_page_size: usize,
}

impl PilotState {
    pub(crate) fn switch_counter_mode(&mut self, mode: &'static str) -> bool {
        if self.counter_submission_pending() || self.counter_draft_mode == Some(mode) {
            return false;
        }
        self.counter_boot_generation.bump();
        self.counter_boot_pending = None;
        self.counter_boot_mode = None;
        self.counter_draft_mode = Some(mode);
        true
    }

    pub(crate) fn counter_draft_locked(&self) -> bool {
        self.counter_submission.is_some() || self.counter_boot_pending.is_some()
    }

    pub(crate) fn counter_can_submit(&self, mode: &str) -> bool {
        !self.counter_draft_locked()
            && self.counter_boot_mode == Some(mode)
            && !self.lines.is_empty()
            && self.lines.iter().all(|line| {
                line.qty.is_finite() && line.qty > 0.0
                    && self.by_code.contains_key(&line.item.item_code)
            })
            && !self.warehouse.is_empty()
            && match mode {
                "sales" => !self.customer.is_empty() && !self.price_list.is_empty(),
                "transfer" => !self.target_warehouse.is_empty()
                    && self.warehouse != self.target_warehouse
                    && self.lines.iter().all(|line| line.valuation_rate.is_some())
                    && (self.transfer_mode != "receive" || !self.outgoing_stock_entry.trim().is_empty()),
                _ => false,
            }
    }

    pub(crate) fn start_counter_submission(&mut self, mode: &str) -> Option<String> {
        if !self.counter_can_submit(mode) {
            return None;
        }
        let id = self.client_voucher_id.clone();
        self.counter_submission = Some(id.clone());
        Some(id)
    }

    pub(crate) fn finish_counter_submission(&mut self, id: &str, posted: bool) -> bool {
        if self.counter_submission.as_deref() != Some(id) {
            return false;
        }
        self.counter_submission = None;
        if posted {
            self.clear_counter_lines();
        }
        true
    }

    pub(crate) fn counter_submission_pending(&self) -> bool {
        self.counter_submission.is_some()
    }

    pub(crate) fn counter_lines_mut(&mut self) -> Option<&mut Vec<LineState>> {
        (!self.counter_draft_locked()).then_some(&mut self.lines)
    }

    pub(crate) fn clear_counter_lines(&mut self) {
        self.lines.clear();
        self.corrects_sale = None;
        self.client_voucher_id = new_client_voucher_id();
    }

    pub(crate) fn counter_sale_terms(&self) -> SaleTerms {
        let customer_currency = self.customer_currencies.get(&self.customer);
        let company_currency = self
            .warehouse_companies
            .get(&self.warehouse)
            .and_then(|company| self.sale_term_settings.company_currencies.get(company));
        let currency = customer_currency
            .or(company_currency)
            .map(String::as_str)
            .unwrap_or(self.sale_term_settings.default_currency.as_str());
        self.sale_term_settings.terms_for(currency)
    }

    pub(crate) fn counter_totals(&self, transfer: bool) -> (f64, Option<f64>) {
        let total_qty = self.lines.iter().map(|line| line.qty).sum();
        if transfer {
            let amount = self.lines.iter().map(|line| {
                line.counter_rate(true).map(|rate| line.qty * rate)
            }).sum();
            return (total_qty, amount);
        }
        let terms = self.counter_sale_terms();
        let amounts = self.lines.iter().map(|line| {
            terms.line_amount(line.qty, line.item.rate)
        }).collect::<Vec<_>>();
        let grand_total = terms.grand_total(&amounts);
        (total_qty, Some(terms.total_as_f64(grand_total)))
    }

    pub(crate) fn clear_counter_submission(&mut self) {
        self.counter_submission = None;
        self.pending_sale = None;
        self.pending_transfer = None;
        self.corrects_sale = None;
    }

    pub(crate) fn invoice_detail_is_current(&self, screen: i32) -> bool {
        screen == 3
            && !self.invoice_detail_name.is_empty()
            && self.invoice_detail_doc.as_ref().and_then(|doc| doc["name"].as_str())
                == Some(self.invoice_detail_name.as_str())
    }

    pub(crate) fn invoice_detail_can_edit(&self, screen: i32) -> bool {
        self.invoice_detail_is_current(screen)
            && !self.invoice_item_lookup_pending
            && !self.invoice_detail_write_pending()
            && self.invoice_detail_doc.as_ref().is_some_and(|doc| doc["docstatus"].as_i64() == Some(0))
    }

    pub(crate) fn invoice_detail_can_cancel(&self, screen: i32) -> bool {
        self.invoice_detail_is_current(screen)
            && !self.invoice_detail_write_pending()
            && self.invoice_detail_doc.as_ref().is_some_and(|doc| doc["docstatus"].as_i64() == Some(1))
    }

    pub(crate) fn invoice_detail_write_pending(&self) -> bool {
        self.pending_invoice_writes.contains(&self.invoice_detail_name)
    }

    pub(crate) fn invalidate_invoice_detail(&mut self) -> u64 {
        self.invoice_detail_doc = None;
        self.invoice_detail_fields.clear();
        self.invoice_detail_items.clear();
        self.invoice_detail_dirty = false;
        self.invoice_detail_editing_index = -1;
        self.invoice_item_lookup_pending = false;
        self.invoice_generation.bump()
    }

    pub(crate) fn is_current_invoice_load(&self, screen: i32, generation: u64) -> bool {
        screen == 3 && self.invoice_generation.is_current(generation)
    }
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
    let mut bytes = [0u8; 16];
    if getrandom::getrandom(&mut bytes).is_ok() {
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        return format!(
            "native-{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            bytes[0], bytes[1], bytes[2], bytes[3],
            bytes[4], bytes[5],
            bytes[6], bytes[7],
            bytes[8], bytes[9],
            bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
        );
    }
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
        trimmed
            .parse::<f64>()
            .ok()
            .filter(|parsed| parsed.is_finite())
            .map(|parsed| parsed.max(0.0))
    }
}

pub(crate) fn qty(value: f64) -> String {
    let value = if value == 0.0 { 0.0 } else { value };
    format!("{value}")
}

pub(crate) fn slint_model<T: 'static + Clone>(rows: Vec<T>) -> ModelRc<T> {
    Rc::new(VecModel::from(rows)).into()
}

pub(super) fn replace_model_if_changed<T: Clone + PartialEq + 'static>(
    current: ModelRc<T>,
    rows: Vec<T>,
    replace: impl FnOnce(ModelRc<T>),
) {
    if !current.iter().eq(rows.iter().cloned()) {
        replace(slint_model(rows));
    }
}


pub(crate) static FRAPPE_SESSION_USER: std::sync::OnceLock<String> = std::sync::OnceLock::new();

#[cfg(test)]
mod tests {
    use super::{choose_default_warehouse, edited_quantity, new_client_voucher_id};

    #[test]
    fn client_voucher_ids_are_random_uuid_v4_strings() {
        let first = new_client_voucher_id();
        let second = new_client_voucher_id();
        assert!(first.starts_with("native-"));
        assert_eq!(first.len(), "native-".len() + 36);
        assert_ne!(first, second);
    }

    #[test]
    fn edited_quantity_rejects_nan_and_infinity() {
        assert_eq!(edited_quantity("NaN"), None);
        assert_eq!(edited_quantity("inf"), None);
        assert_eq!(edited_quantity("-inf"), None);
        assert_eq!(edited_quantity("infinity"), None);
        assert_eq!(edited_quantity(""), Some(0.0));
        assert_eq!(edited_quantity("-5"), Some(0.0));
        assert_eq!(edited_quantity("0.0004"), Some(0.0004));
    }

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
