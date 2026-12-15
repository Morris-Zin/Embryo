use super::*;
use khitmee_erp::write_path::extract_doctype_meta;
use serde_json::{Value, json};

mod imports;
use imports::ItemImport;

const PAGE: usize = 20;
const SEARCH: &str = "frappe.desk.search.search_widget";
const REQUEST_PURPOSES: [&str; 3] = ["Material Transfer", "Material Issue", "Customer Provided"];

#[derive(Clone, Copy)]
struct ChildSource {
    doctype: &'static str,
    fieldname: &'static str,
    columns: &'static [&'static str],
}

impl ChildSource {
    fn for_parent(source: &str, target: &Value) -> Option<Self> {
        let pricing = &["item_code", "item_name", "qty", "rate", "amount"][..];
        let billing = &["item_code", "item_name", "qty", "amount", "billed_amt"][..];
        let receiving = &["item_code", "item_name", "qty", "received_qty"][..];
        let (doctype, columns) = match source {
            "Quotation" => ("Quotation Item", pricing),
            "Supplier Quotation" => ("Supplier Quotation Item", pricing),
            "Delivery Note" => ("Delivery Note Item", billing),
            "Purchase Receipt" => ("Purchase Receipt Item", billing),
            "Purchase Invoice" => ("Purchase Invoice Item", receiving),
            "Purchase Order" if target["doctype"] == "Purchase Receipt" => ("Purchase Order Item", receiving),
            "Purchase Order" if target["doctype"] == "Purchase Invoice" => ("Purchase Order Item", billing),
            "Sales Order" if target["doctype"] == "Sales Invoice" => ("Sales Order Item", billing),
            "Sales Order" if target["doctype"] == "Delivery Note" => (
                "Sales Order Item", &["item_code", "item_name", "qty", "delivered_qty"][..],
            ),
            "Material Request" => ("Material Request Item", &["item_code", "item_name", "qty", "ordered_qty"][..]),
            "Pick List" => ("Pick List Item", &["item_code", "item_name", "stock_qty", "delivered_qty"][..]),
            _ => return None,
        };
        Some(Self { doctype, fieldname: if source == "Pick List" { "locations" } else { "items" }, columns })
    }

    fn fetch(self, client: &ErpClient, source: &str, parents: Value, limit: usize) -> khitmee_erp::ErpResult<Value> {
        let names = parents.as_array().into_iter().flatten().filter_map(|row| row["name"].as_str()).collect::<Vec<_>>();
        let fields = ["name", "parent"].into_iter().chain(self.columns.iter().copied()).collect::<Vec<_>>();
        client.post_method("frappe.client.get_list", &json!({
            "doctype": self.doctype, "parent": source, "order_by": "parent",
            "fields": json!(fields).to_string(), "limit_page_length": limit + 5,
            "filters": json!([["parentfield", "=", self.fieldname], ["parent", "in", names]]).to_string(),
        }))
    }
}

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
    child: Option<ChildSource>,
    child_mode: bool,
    child_limit: usize,
    children: Vec<FrappeDialogField>,
    selected_children: Vec<FrappeDialogField>,
    merge_taxes: Option<bool>,
    rows: Vec<FrappeDialogField>,
    selected: Vec<FrappeDialogField>,
}

impl SourcePicker {
    fn new(source: &str, target: &Value) -> Self {
        if let Some(direct) = ItemImport::for_source(source, target) {
            return Self { source: source.into(), direct: Some(direct), fields: direct.fields(target), ..Default::default() };
        }
        let doctype = page_head::item_source_doctype(source);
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
                ("Stock Entry", "Purchase Invoice") => (
                    vec![supplier, ("posting_date", "Posting Date", "")], vec![submitted], "",
                ),
                ("Stock Entry", "Purchase Order") => (
                    vec![supplier], vec![submitted, ("is_old_subcontracting_flow", "=", json!(1)), company], "",
                ),
                ("Stock Entry", "Subcontracting Order") => (
                    vec![supplier], vec![submitted, company, ("status", "not in", json!(["Completed", "Closed"]))], "",
                ),
                ("Stock Entry", "Material Request") => (
                    vec![("material_request_type", "Purpose", REQUEST_PURPOSES[0]), schedule],
                    vec![submitted, ("material_request_type", "in", json!(REQUEST_PURPOSES)),
                        ("status", "not in", json!(["Transferred", "Issued", "Cancelled", "Stopped"]))], "",
                ),
                ("Stock Entry", "Transit Entry") => (
                    vec![("stock_entry_type", "Stock Entry Type", "Material Transfer"),
                        ("purpose", "Purpose", "Material Transfer"), ("add_to_transit", "Add to Transit", "1"),
                        ("posting_date", "Posting Date", "")],
                    vec![submitted, ("purpose", "=", json!("Material Transfer")), ("add_to_transit", "=", json!(1)),
                        ("per_transferred", "<", json!(100))], "",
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
            child_limit: PAGE,
            child: (target["doctype"] != "Stock Entry").then(|| ChildSource::for_parent(source, target)).flatten(),
            query,
            filters: filters.into_iter().filter(|(_, _, value)| !value.is_null() && value != "")
                .map(|(field, op, value)| json!([doctype, field, op, value])).collect(),
            fields: setters.iter().map(|&(key, label, value)| FrappeDialogField {
                key: key.into(), label: label.into(), value: value.into(),
                fieldtype: match key {
                    "schedule_date" | "valid_till" | "posting_date" | "delivery_date" => "Date",
                    "material_request_type" => "Select",
                    "stock_entry_type" | "purpose" | "add_to_transit" => "Data",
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
                select_options: if key == "material_request_type" {
                    slint_model(REQUEST_PURPOSES.into_iter().map(SharedString::from).collect())
                } else { Default::default() },
                read_only: (source == "Pick List" && key == "customer") ||
                    (source == "Transit Entry" && key != "posting_date"),
                required: (source == "Pick List" && key == "customer") || key == "material_request_type",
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
        if let Some(meta) = extract_doctype_meta(metadata, page_head::item_source_doctype(&self.source)) {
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
        self.custom_filters.push(json!([page_head::item_source_doctype(&self.source), column.key.as_str(), operator, value]));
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
        let (selected, rows) = if self.child_mode {
            (&self.selected_children, &self.children)
        } else {
            (&self.selected, &self.rows)
        };
        let rows = selected.iter().cloned().chain(rows.iter()
            .filter(|row| !selected.iter().any(|checked| checked.key == row.key)).cloned()).collect();
        app.set_frappe_source_rows(slint_model(rows));
    }

    fn mapper_args(&self) -> Option<Value> {
        self.child?;
        let mut args = json!({
            "allow_child_item_selection": u8::from(self.child_mode),
            "filtered_children": self.selected_children.iter().filter(|_| self.child_mode)
                .map(|row| row.key.as_str()).collect::<Vec<_>>(),
        });
        for field in self.fields.iter().filter(|field| !field.value.is_empty()) {
            args[field.key.as_str()] = json!(field.value.as_str());
        }
        if !self.term.is_empty() {
            args["search_term"] = json!(self.term);
        }
        if let Some(merge_taxes) = self.merge_taxes {
            args["merge_taxes"] = json!(u8::from(merge_taxes));
        }
        Some(args)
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
        if key == page_head::EXPIRED_BATCHES {
            return page_head::map_item_sources(app, state, desk, key, &[], "", None);
        }
        let mut picker = SourcePicker::new(key, doc);
        if matches!(key, "Delivery Note" | "Purchase Receipt" | "Purchase Invoice")
            && desk_writes::grid_fields(state, "taxes").is_some()
        {
            picker.merge_taxes = Some(false);
        }
        let direct = picker.direct.is_some();
        app.set_frappe_source_direct(direct);
        app.set_frappe_source_child_type(picker.child.map(|child| child.doctype).unwrap_or_default().into());
        app.set_frappe_source_can_merge_taxes(picker.merge_taxes.is_some());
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
            let doctype = page_head::item_source_doctype(&picker.source);
            if let Some(meta) = state.frappe_metadata.get(doctype) {
                return picker.show_filter_columns(app, meta);
            }
            let Some(client) = state.erp_client.clone() else { return };
            let source = picker.source.clone();
            let view = FormView::capture(desk, app.get_current_screen());
            let requested = page_head::item_source_doctype(&source).to_owned();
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
            let Some(field) = picker.fields.iter_mut().find(|field| field.key == key && !field.read_only) else { return };
            if field.fieldtype == "Select" {
                let Some(index) = field.select_options.iter().position(|option| option == value) else { return };
                field.select_index = index as i32;
            }
            field.value = value.into();
            let checkbox = field.fieldtype == "Check";
            field.checked = checkbox && value == "1";
            if key == "material_request_type" {
                picker.fields.retain(|field| field.key != "customer");
                if value == REQUEST_PURPOSES[2] {
                    picker.fields.insert(1, FrappeDialogField {
                        key: "customer".into(), label: "Customer".into(), fieldtype: "Link".into(),
                        options: "Customer".into(), required: true, ..Default::default()
                    });
                }
            }
            if action == "choose-link" || checkbox || key == "material_request_type" {
                app.set_frappe_source_fields(slint_model(picker.fields.clone()));
            }
        }
        "more" => {
            picker.limit += PAGE;
            if picker.child_mode { picker.child_limit += PAGE; }
        }
        "children" if picker.child.is_some() => {
            picker.child_mode = value == "1";
            picker.children.clear();
            picker.show_rows(app);
            app.set_frappe_source_more(false);
        }
        "merge-taxes" if picker.merge_taxes.is_some() => {
            picker.merge_taxes = Some(value == "1");
            return;
        }
        "check" => {
            let (selected, rows) = if picker.child_mode {
                (&mut picker.selected_children, &picker.children)
            } else {
                (&mut picker.selected, &picker.rows)
            };
            if value == "1" {
                if !selected.iter().any(|row| row.key == key) {
                    if let Some(mut row) = rows.iter().find(|row| row.key == key).cloned() {
                        row.checked = true;
                        selected.push(row);
                    }
                }
            } else {
                selected.retain(|row| row.key != key);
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
            if let Some(field) = picker.fields.iter().find(|field| field.required && field.value.is_empty()) {
                return show_alert(format!("{} is required.", field.label), "orange");
            }
            let mut names = picker.selected.iter().map(|row| row.key.to_string()).collect::<Vec<_>>();
            for row in picker.selected_children.iter().filter(|_| picker.child_mode) {
                let parent = row.value.to_string();
                if !names.contains(&parent) { names.push(parent); }
            }
            if names.is_empty() {
                return show_alert(format!("Please select {}", picker.source), "orange");
            }
            let source = picker.source.clone();
            let args = picker.mapper_args();
            close(app, desk);
            return page_head::map_item_sources(app, state, desk, &source, &names, "", args.as_ref());
        }
        _ => return,
    }
    if picker.direct.is_none() { search(app, state, desk, action != "more"); }
}

fn search(app: &AppWindow, state: &PilotState, desk: &mut FullDeskControllers, debounce: bool) {
    let Some(client) = state.erp_client.clone() else { return };
    let Some(picker) = desk.source_picker.as_ref() else { return };
    let source = page_head::item_source_doctype(&picker.source).to_owned();
    let term = picker.term.clone();
    let query = picker.query;
    let limit = picker.limit;
    let child = picker.child.filter(|_| picker.child_mode);
    let child_limit = picker.child_limit;
    let fields = picker.fields.iter().map(|field| field.key.to_string()).collect::<Vec<_>>();
    let field_args = if child.is_some() { r#"["name"]"#.to_owned() } else { json!(fields).to_string() };
    let mut filters = picker.filters.clone();
    filters.extend(picker.fields.iter().filter(|f| !f.value.is_empty())
        .map(|f| {
            let value = if f.key == "add_to_transit" { json!(1) } else { json!(f.value.as_str()) };
            json!([source, f.key.as_str(), "=", value])
        }));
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
            let parents = client.get_method(SEARCH, &[
                ("doctype", &source), ("txt", &term), ("filters", &filters),
                ("filter_fields", &field_args), ("page_length", &(limit + 5).to_string()),
                ("query", query), ("query_filters_as_dict", "true"), ("as_dict", "1"),
            ])?;
            let parent_more = parents.as_array().is_some_and(|rows| rows.len() > limit);
            match child {
                Some(child) => child.fetch(&client, &source, parents, child_limit)
                    .map(|rows| (rows, parent_more)),
                None => Ok((parents, parent_more)),
            }
        }, move |app, result| {
            with_desk_state(|_, desk| {
                if !view.is_current(desk, app.get_current_screen()) || !desk.source_search.is_current(generation) {
                    return;
                }
                let Some(picker) = desk.source_picker.as_mut() else { return };
                match result {
                    Ok((rows, parent_more)) => {
                        let rows = rows.as_array().map(Vec::as_slice).unwrap_or_default();
                        if let Some(child) = child {
                            app.set_frappe_source_more(parent_more || rows.len() > child_limit);
                            picker.children = rows.iter().take(child_limit).filter_map(|row| {
                                let key = row["name"].as_str()?;
                                let parent = row["parent"].as_str()?;
                                let label = std::iter::once(parent.to_owned()).chain(child.columns.iter().filter_map(|field| {
                                    let value = &row[*field];
                                    if value.is_null() { return None; }
                                    Some(value.as_str().map(str::to_owned).unwrap_or_else(|| value.to_string()))
                                })).collect::<Vec<_>>().join(" · ");
                                Some(FrappeDialogField { key: key.into(), value: parent.into(), label: label.into(), ..Default::default() })
                            }).collect();
                            return picker.show_rows(&app);
                        }
                        app.set_frappe_source_more(parent_more);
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
