use super::*;
use khitmee_erp::write_path::extract_doctype_meta;
use serde_json::{Value, json};

mod imports;
use imports::ItemImport;

const PAGE: usize = 20;
const SEARCH: &str = "frappe.desk.search.search_widget";

#[derive(Default)]
pub(super) struct SourcePicker {
    source: String,
    direct: Option<ItemImport>,
    term: String,
    fields: Vec<FrappeDialogField>,
    filters: Vec<Value>,
    filter_columns: Vec<FrappeDialogField>,
    filter_column: String,
    filter_operator: String,
    filter_value: String,
    custom_filters: Vec<Value>,
    query: &'static str,
    limit: usize,
    rows: Vec<FrappeDialogField>,
    selected: Vec<FrappeDialogField>,
}

impl SourcePicker {
    fn new(source: &str, target: &Value) -> Self {
        if let Some(direct) = ItemImport::for_source(source, target) {
            return Self { source: source.into(), direct: Some(direct), fields: direct.fields(target), ..Default::default() };
        }
        let text = |key: &str| target[key].as_str().unwrap_or_default();
        let company = ("company", "=", target["company"].clone());
        let submitted = ("docstatus", "=", json!(1));
        let open = ("status", "not in", json!(["Closed", "On Hold"]));
        let received = ("per_received", "<", json!(99.99));
        let customer = ("customer", "Customer", text("customer"));
        let supplier = ("supplier", "Supplier", text("supplier"));
        let party = ("party_name", "Customer", text("customer"));
        let schedule = ("schedule_date", "Required By", "");
        let (setters, mut filters, query): (Vec<_>, Vec<_>, &str) =
            match (target["doctype"].as_str().unwrap_or_default(), source) {
                ("Quotation", "Opportunity") => (
                    vec![("party_name", "Party", text("party_name")),
                        ("opportunity_type", "Opportunity Type", text("order_type"))],
                    vec![("status", "not in", json!(["Lost", "Closed"])), company], "",
                ),
                ("Material Request", "Sales Order") => (
                    vec![customer, ("delivery_date", "Delivery Date", "")],
                    vec![submitted, open, ("per_delivered", "<", json!(99.99)), company], "",
                ),
                ("Sales Order", "Quotation") => (
                    vec![party], vec![company, submitted, ("status", "not in", json!(["Lost", "Ordered"]))], "",
                ),
                ("Sales Invoice", "Quotation") => (
                    vec![party], vec![submitted, ("status", "not in", json!(["Lost", "Expired"])), company], "",
                ),
                ("Sales Invoice", "Sales Order") => (
                    vec![customer], vec![submitted, open, company],
                    "erpnext.selling.doctype.sales_order.sales_order.get_potentially_billable_sales_orders",
                ),
                ("Sales Invoice", "Delivery Note") => (
                    vec![customer], vec![submitted, company, ("is_return", "=", json!(target["is_return"].as_i64().unwrap_or(0)))],
                    "erpnext.controllers.queries.get_delivery_notes_to_be_billed",
                ),
                ("Delivery Note", "Sales Order") => (
                    vec![customer], vec![submitted, open, ("per_delivered", "<", json!(99.99)), company,
                        ("project", "=", target["project"].clone())], "",
                ),
                ("Delivery Note", "Pick List") => (
                    vec![customer, ("sales_order", "Sales Order", "")], vec![company],
                    "erpnext.stock.doctype.pick_list.pick_list.get_pick_list_query",
                ),
                ("Purchase Order", "Material Request") => (
                    vec![schedule], vec![("material_request_type", "=", json!("Purchase")), submitted,
                        ("status", "!=", json!("Stopped")), ("per_ordered", "<", json!(100)), company], "",
                ),
                ("Purchase Order", "Supplier Quotation") => (
                    vec![supplier, ("valid_till", "Valid Till", "")], vec![submitted,
                        ("status", "not in", json!(["Stopped", "Ordered", "Expired"]))], "",
                ),
                ("Purchase Receipt", "Purchase Invoice") => (
                    vec![supplier], vec![submitted, ("per_received", "<", json!(100)), company,
                        ("update_stock", "=", json!(0))], "",
                ),
                ("Purchase Receipt", "Purchase Order") => (
                    vec![supplier, schedule], vec![submitted, open, received, company], "",
                ),
                ("Purchase Invoice", "Purchase Order") => (
                    vec![supplier, schedule], vec![submitted, open, ("per_billed", "<", json!(99.99)), company], "",
                ),
                ("Purchase Invoice", "Purchase Receipt") => (
                    vec![supplier, ("posting_date", "Posting Date", "")], vec![submitted,
                        ("status", "not in", json!(["Closed", "Completed", "Return Issued"])),
                        company, ("is_return", "=", json!(0))], "",
                ),
                _ => (Vec::new(), Vec::new(), ""),
            };
        if source == "Sales Order" && target["doctype"] == "Sales Invoice"
            && crate::frappe_core::form::frappe_truthy(target.get("has_subcontracted"))
        {
            filters.push(("is_subcontracted", "=", json!(1)));
        }
        if source == "Delivery Note" && !text("customer").is_empty() {
            filters.push(("customer", "=", json!(text("customer"))));
        }
        Self {
            source: source.into(),
            limit: PAGE,
            query,
            filters: filters.into_iter().filter(|(_, _, value)| !value.is_null() && value != "")
                .map(|(field, op, value)| json!([source, field, op, value])).collect(),
            fields: setters.iter().map(|&(key, label, value)| FrappeDialogField {
                key: key.into(), label: label.into(), value: value.into(),
                fieldtype: match key {
                    "schedule_date" | "valid_till" | "posting_date" | "delivery_date" => "Date",
                    _ => "Link",
                }.into(),
                options: match key {
                    "customer" => "Customer",
                    "supplier" => "Supplier",
                    "party_name" if source == "Opportunity" => text("quotation_to"),
                    "party_name" => "Customer",
                    "opportunity_type" => "Opportunity Type",
                    "sales_order" => "Sales Order",
                    _ => "",
                }.into(),
                read_only: source == "Pick List" && key == "customer",
                ..Default::default()
            }).collect(),
            ..Default::default()
        }
    }

    pub(super) fn link_options(&self, key: &str, doc: &Value) -> Option<Value> {
        self.fields.iter().any(|field| field.key == key && field.fieldtype == "Link" && !field.read_only)
            .then(|| self.direct.map_or_else(|| json!({}), |direct| direct.link_options(key, doc)))
    }

    fn show_filter_columns(&mut self, app: &AppWindow, metadata: &Value) {
        self.filter_columns = vec![FrappeDialogField { key: "name".into(), label: "ID".into(), ..Default::default() }];
        if let Some(meta) = extract_doctype_meta(metadata, &self.source) {
            self.filter_columns.extend(frappe_fields(&meta).iter().filter_map(|field| {
                let key = field["fieldname"].as_str()?;
                let kind = field["fieldtype"].as_str()?;
                if !matches!(kind, "Data" | "Link" | "Dynamic Link" | "Select" | "Date" | "Datetime" | "Check" |
                    "Int" | "Float" | "Currency" | "Percent" | "Small Text" | "Text")
                    || crate::frappe_core::form::frappe_truthy(field.get("hidden"))
                {
                    return None;
                }
                let label = field["label"].as_str().unwrap_or(key);
                Some(FrappeDialogField { key: key.into(), label: label.into(), fieldtype: kind.into(), ..Default::default() })
            }));
        }
        app.set_frappe_source_filter_fields(slint_model(self.filter_columns.iter().map(|field| field.label.clone()).collect()));
    }

    fn add_filter(&mut self) -> Option<()> {
        let column = self.filter_columns.iter().find(|field| field.label == self.filter_column.as_str())?;
        let input = self.filter_value.trim();
        if input.is_empty() { return None; }
        let numeric = matches!(column.fieldtype.as_str(), "Int" | "Float" | "Currency" | "Percent" | "Check");
        let parse = |value: &str| if numeric {
            value.trim().parse::<f64>().ok().filter(|value| value.is_finite()).map(|value| json!(value))
        } else { Some(json!(value.trim())) };
        let operator = match self.filter_operator.as_str() {
            "" => "=", op @ ("=" | "!=" | "<" | "<=" | ">" | ">=" | "like" | "not like" | "in" | "not in" | "between" | "is") => op,
            _ => return None,
        };
        let value = match operator {
            "in" | "not in" | "between" => {
                let values = input.split(',').map(parse).collect::<Option<Vec<_>>>()?;
                if operator == "between" && values.len() != 2 { return None; }
                json!(values)
            }
            "is" if matches!(input, "set" | "not set") => json!(input),
            "is" => return None,
            _ => parse(input)?,
        };
        self.custom_filters.push(json!([self.source, column.key.as_str(), operator, value]));
        Some(())
    }

    fn show_filters(&self, app: &AppWindow) {
        app.set_frappe_source_custom_filters(slint_model(self.custom_filters.iter().map(|filter| {
            let key = filter[1].as_str().unwrap_or_default();
            let label = self.filter_columns.iter().find(|field| field.key == key).map_or(key, |field| field.label.as_str());
            format!("{label} {} {}", filter[2].as_str().unwrap_or_default(),
                filter[3].as_str().map(str::to_owned).unwrap_or_else(|| filter[3].to_string())).into()
        }).collect()));
    }

    fn show_rows(&self, app: &AppWindow) {
        let rows = self.selected.iter().cloned().chain(self.rows.iter()
            .filter(|row| !self.selected.iter().any(|selected| selected.key == row.key)).cloned()).collect();
        app.set_frappe_source_rows(slint_model(rows));
    }
}

pub(super) fn close(app: &AppWindow, desk: &mut FullDeskControllers) {
    desk.source_search.bump();
    if desk.source_picker.take().is_some() && desk.write.state.link_popup.open {
        desk.write.dismiss_link_popup();
        sync_write_dialogs_to_ui(app, desk);
    }
    app.set_frappe_source_type("".into());
    app.set_frappe_source_direct(false);
    app.set_frappe_source_filter_open(false);
    app.set_frappe_source_filter_fields(Default::default());
    app.set_frappe_source_custom_filters(Default::default());
}

pub(super) fn event(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers,
    action: &str, key: &str, value: &str,
) {
    if action == "close" {
        close(app, desk);
        return;
    }
    if action == "open" {
        let Some(doc) = state.frappe_current_document_payload.as_ref().filter(|doc| doc["docstatus"] == 0) else { return };
        let target = doc["doctype"].as_str().unwrap_or_default();
        if !page_head::item_sources(target).iter().any(|(name, _)| *name == key)
            || !page_head::item_source_visible(key, doc, state.frappe_boot.as_ref())
        {
            return;
        }
        let picker = SourcePicker::new(key, doc);
        let direct = picker.direct.is_some();
        app.set_frappe_source_direct(direct);
        app.set_frappe_source_type(key.into());
        app.set_frappe_source_fields(slint_model(picker.fields.clone()));
        app.set_frappe_source_more(false);
        picker.show_rows(app);
        desk.source_picker = Some(picker);
        if direct { return; }
        return search(app, state, desk, false);
    }
    let Some(picker) = desk.source_picker.as_mut() else { return };
    match action {
        "search" => picker.term = value.into(),
        "filter-group" => {
            app.set_frappe_source_filter_open(!app.get_frappe_source_filter_open());
            picker.filter_column.clear();
            picker.filter_operator.clear();
            picker.filter_value.clear();
            if !app.get_frappe_source_filter_open() || !picker.filter_columns.is_empty() { return; }
            if let Some(meta) = state.frappe_metadata.get(&picker.source) {
                return picker.show_filter_columns(app, meta);
            }
            let Some(client) = state.erp_client.clone() else { return };
            let source = picker.source.clone();
            let view = FormView::capture(desk, app.get_current_screen());
            let requested = source.clone();
            return spawn_erp(app.as_weak(), move || crate::frappe_fetch_doctype_metadata(&client, &requested),
                move |app, result| with_desk_state(|_, desk| {
                    if !view.is_current(desk, app.get_current_screen()) { return; }
                    let Some(picker) = desk.source_picker.as_mut().filter(|picker| picker.source == source) else { return };
                    match result {
                        Ok(meta) => picker.show_filter_columns(&app, &meta),
                        Err(error) => show_alert(friendly_message(error.as_ref()), "red"),
                    }
                }));
        }
        "filter-column" => { picker.filter_column = value.into(); return; }
        "filter-operator" => { picker.filter_operator = value.into(); return; }
        "filter-value" => { picker.filter_value = value.into(); return; }
        "filter-add" => {
            if picker.add_filter().is_none() { return show_alert("Choose a field and enter a valid filter value.", "orange"); }
            picker.show_filters(app);
        }
        "filter-remove" => {
            let Some(index) = key.parse::<usize>().ok().filter(|index| *index < picker.custom_filters.len()) else { return };
            picker.custom_filters.remove(index);
            picker.show_filters(app);
        }
        "link" => {
            let Some(field) = picker.fields.iter().find(|field| field.key == key && field.fieldtype == "Link" && !field.read_only).cloned() else { return };
            let Some(client) = state.erp_client.clone() else { return };
            let term = if value.is_empty() { field.value.as_str() } else { value };
            return desk_writes::start_link_search(app, desk, client, key, field.label.as_str(), field.options.as_str(), term, state, None);
        }
        "filter" | "choose-link" => {
            if let Some(field) = picker.fields.iter_mut().find(|field| field.key == key && !field.read_only) {
                field.value = value.into();
                field.checked = field.fieldtype == "Check" && value == "1";
                if action == "choose-link" || field.fieldtype == "Check" {
                    app.set_frappe_source_fields(slint_model(picker.fields.clone()));
                }
            }
        }
        "more" => picker.limit += PAGE,
        "check" => {
            picker.selected.retain(|row| row.key != key);
            if value == "1" {
                if let Some(mut row) = picker.rows.iter().find(|row| row.key == key).cloned() {
                    row.checked = true;
                    picker.selected.push(row);
                }
            }
            return picker.show_rows(app);
        }
        "submit" => {
            if let Some(direct) = picker.direct {
                if let Some(field) = picker.fields.iter().find(|field| field.required && field.value.trim().is_empty()) {
                    return show_alert(format!("{} is required.", field.label), "orange");
                }
                return direct.submit(app, state, desk);
            }
            if picker.selected.is_empty() {
                return show_alert(format!("Please select {}", picker.source), "orange");
            }
            let source = picker.source.clone();
            let names = picker.selected.iter().map(|row| row.key.to_string()).collect::<Vec<_>>();
            close(app, desk);
            return page_head::map_item_sources(app, state, desk, &source, &names, "");
        }
        _ => return,
    }
    if picker.direct.is_none() { search(app, state, desk, action != "more"); }
}

fn search(app: &AppWindow, state: &PilotState, desk: &mut FullDeskControllers, debounce: bool) {
    let Some(client) = state.erp_client.clone() else { return };
    let Some(picker) = desk.source_picker.as_ref() else { return };
    let source = picker.source.clone();
    let term = picker.term.clone();
    let query = picker.query;
    let limit = picker.limit;
    let fields = picker.fields.iter().map(|field| field.key.to_string()).collect::<Vec<_>>();
    let field_args = json!(fields).to_string();
    let mut filters = picker.filters.clone();
    filters.extend(picker.fields.iter().filter(|f| !f.value.is_empty())
        .map(|f| json!([source, f.key.as_str(), "=", f.value.as_str()])));
    filters.extend(picker.custom_filters.iter().cloned());
    let filters = json!(filters).to_string();
    let search = desk.source_search.clone();
    let generation = search.bump();
    let view = FormView::capture(desk, app.get_current_screen());
    let app = app.as_weak();
    slint::Timer::single_shot(std::time::Duration::from_millis(if debounce { 300 } else { 0 }), move || {
        let Some(app) = app.upgrade() else { return };
        if !search.is_current(generation) {
            return;
        }
        spawn_erp(app.as_weak(), move || {
            client.get_method(SEARCH, &[
                ("doctype", &source), ("txt", &term), ("filters", &filters),
                ("filter_fields", &field_args), ("page_length", &(limit + 5).to_string()),
                ("query", query), ("query_filters_as_dict", "true"), ("as_dict", "1"),
            ])
        }, move |app, result| {
            with_desk_state(|_, desk| {
                if !view.is_current(desk, app.get_current_screen()) || !desk.source_search.is_current(generation) {
                    return;
                }
                let Some(picker) = desk.source_picker.as_mut() else { return };
                match result {
                    Ok(rows) => {
                        let rows = rows.as_array().map(Vec::as_slice).unwrap_or_default();
                        app.set_frappe_source_more(rows.len() > limit);
                        picker.rows = rows.iter().take(limit).filter_map(|row| {
                            let key = row["name"].as_str()?;
                            let label = std::iter::once(key)
                                .chain(fields.iter().filter_map(|field| row[field].as_str()))
                                .collect::<Vec<_>>().join(" · ");
                            Some(FrappeDialogField { key: key.into(), label: label.into(), ..Default::default() })
                        }).collect();
                        picker.show_rows(&app);
                    }
                    Err(error) => show_alert(friendly_message(error.as_ref()), "red"),
                }
            });
        });
    });
}
