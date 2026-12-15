use super::boot::{frappe_fields, frappe_root_meta_ref};
use super::transaction_defaults::company_doc;
use super::transaction_totals::{
    apply_pricing_rule_on_item, calculate_transaction_discounted_totals,
    calculate_transaction_totals, item_tax_map_entries, rounded_field, TransactionPrecision,
    TransactionSettings, NOT_APPLICABLE_TAX,
};
use khitmee_erp::write_path::value_is_truthy;
use khitmee_erp::ErpClient;
use serde_json::{json, Map, Value};
use std::collections::{hash_map::Entry, HashMap};

fn num(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Number(n)) => n.as_f64().unwrap_or_default(),
        Some(Value::String(s)) => s.trim().parse().unwrap_or_default(),
        Some(Value::Bool(v)) => u8::from(*v) as f64,
        _ => 0.0,
    }
}

fn txt(value: Option<&Value>) -> &str {
    value.and_then(Value::as_str).unwrap_or_default()
}

// accounts.js: validate_inclusive_tax
pub(super) fn validate_inclusive_tax(rows: &[Value], index: usize) -> Result<(), String> {
    let tax = &rows[index];
    if !value_is_truthy(tax.get("included_in_print_rate")) {
        return Ok(());
    }
    let idx = index + 1;
    let charge_type = txt(tax.get("charge_type"));
    if charge_type == "Actual" {
        return Err(format!("Actual type tax cannot be included in Item rate in row {idx}"));
    }
    if matches!(charge_type, "On Previous Row Amount" | "On Previous Row Total") {
        let reference = num(tax.get("row_id")) as usize;
        let doctype = txt(tax.get("doctype"));
        if !(1..idx).contains(&reference) {
            return Err(format!("Please specify a valid Row ID for row {idx} in table {doctype}"));
        }
        let first = if charge_type == "On Previous Row Total" { 0 } else { reference - 1 };
        if rows[first..reference].iter().any(|row| !value_is_truthy(row.get("included_in_print_rate"))) {
            let range = if first == 0 && reference > 1 {
                format!("1 - {reference}")
            } else {
                reference.to_string()
            };
            return Err(format!("For row {idx} in {doctype}. To include {charge_type} in Item rate, rows {range} must also be included"));
        }
        if charge_type == "On Previous Row Total" {
            return Ok(());
        }
    }
    if tax["category"] == "Valuation" {
        return Err("Valuation type charges can not marked as Inclusive".to_owned());
    }
    Ok(())
}

fn put(row: &mut Value, field: &str, value: f64) {
    row[field] = json!(if value == 0.0 { 0.0 } else { value });
}

fn item_mut(doc: &mut Value, index: usize) -> Option<&mut Value> {
    doc.get_mut("items")?.as_array_mut()?.get_mut(index)
}

fn copy_response_fields(target: &mut Value, response: &Value) {
    if let Some(fields) = response.as_object() {
        for (key, value) in fields {
            if !matches!(
                key.as_str(),
                "doctype"
                    | "name"
                    | "free_item_data"
                    | "remove_free_item"
                    | "apply_on"
                    | "applied_on_items"
            ) {
                target[key] = value.clone();
            }
        }
    }
}

fn is_mapped_item(doc: &Value, item: &Value) -> bool {
    let fields: &[&str] = match txt(doc.get("doctype")) {
        "Delivery Note" => &["si_detail", "so_detail", "dn_detail"],
        "Sales Invoice" => &["dn_detail", "so_detail", "sales_invoice_item"],
        "Purchase Receipt" => &[
            "purchase_order_item",
            "purchase_invoice_item",
            "purchase_receipt_item",
        ],
        "Purchase Invoice" => &["purchase_order_item", "pr_detail", "po_detail"],
        "Sales Order" => &["prevdoc_docname", "quotation_item"],
        "Purchase Order" => &["supplier_quotation_item"],
        _ => &[],
    };
    fields.iter().any(|field| !txt(item.get(field)).is_empty())
}

fn cint(value: Option<&Value>) -> i64 {
    if value_is_truthy(value) {
        1
    } else {
        0
    }
}

fn copy_present(target: &mut Map<String, Value>, key: &str, value: Option<&Value>) {
    if let Some(value) = value {
        target.insert(key.to_owned(), value.clone());
    }
}

fn pricing_item(row: &Value) -> Option<Value> {
    if txt(row.get("item_code")).is_empty() {
        return None;
    }
    let mut item = Map::new();
    for key in [
        "doctype",
        "name",
        "item_code",
        "item_group",
        "brand",
        "qty",
        "stock_qty",
        "uom",
        "stock_uom",
        "parenttype",
        "parent",
        "pricing_rules",
        "is_free_item",
        "warehouse",
        "serial_no",
        "batch_no",
        "price_list_rate",
        "discount_percentage",
        "discount_amount",
        "margin_type",
        "margin_rate_or_amount",
    ] {
        copy_present(&mut item, key, row.get(key));
    }
    item.insert(
        "child_docname".to_owned(),
        row.get("name").cloned().unwrap_or(Value::Null),
    );
    let conversion = if num(row.get("conversion_factor")) != 0.0 {
        num(row.get("conversion_factor"))
    } else {
        1.0
    };
    item.insert("conversion_factor".to_owned(), json!(conversion));
    Some(Value::Object(item))
}

// transaction.js: _get_args, _get_item_list
fn pricing_args<'a>(doc: &Value, items: impl IntoIterator<Item = &'a Value>) -> Value {
    let mut args = Map::new();
    let rows = items.into_iter().filter_map(pricing_item).collect();
    args.insert("items".to_owned(), Value::Array(rows));
    let customer = doc
        .get("customer")
        .filter(|value| !txt(Some(value)).is_empty())
        .or_else(|| doc.get("party_name"));
    copy_present(&mut args, "customer", customer);
    for key in [
        "quotation_to",
        "customer_group",
        "territory",
        "supplier",
        "supplier_group",
        "currency",
        "conversion_rate",
        "price_list_currency",
        "plc_conversion_rate",
        "company",
        "sales_partner",
        "ignore_pricing_rule",
        "doctype",
        "name",
        "return_against",
        "coupon_code",
        "is_internal_supplier",
        "is_internal_customer",
    ] {
        copy_present(&mut args, key, doc.get(key));
    }
    let price_list = doc
        .get("selling_price_list")
        .filter(|value| !txt(Some(value)).is_empty())
        .or_else(|| doc.get("buying_price_list"));
    copy_present(&mut args, "price_list", price_list);
    let transaction_date = doc
        .get("transaction_date")
        .filter(|value| !txt(Some(value)).is_empty())
        .or_else(|| doc.get("posting_date"));
    copy_present(&mut args, "transaction_date", transaction_date);
    copy_present(&mut args, "campaign", doc.get("utm_campaign"));
    args.insert("is_return".to_owned(), json!(cint(doc.get("is_return"))));
    let update_stock = if matches!(
        txt(doc.get("doctype")),
        "Sales Invoice" | "Purchase Invoice"
    ) {
        cint(doc.get("update_stock"))
    } else {
        0
    };
    args.insert("update_stock".to_owned(), json!(update_stock));
    copy_present(&mut args, "conversion_factor", doc.get("conversion_factor"));
    if txt(doc.get("doctype")) == "Sales Invoice" {
        copy_present(&mut args, "pos_profile", doc.get("pos_profile"));
    } else {
        args.insert("pos_profile".to_owned(), json!(""));
    }
    Value::Object(args)
}

fn apply_pricing_children(doc: &mut Value, children: &Value, settings: &TransactionSettings<'_>) {
    let Some(children) = children.as_array() else {
        return;
    };
    let conversion_rate = num(doc.get("conversion_rate"));
    let precision = settings.precision(doc);
    let Some(rows) = doc.get_mut("items").and_then(Value::as_array_mut) else {
        return;
    };
    for child in children {
        let Some(name) = child["name"].as_str().filter(|name| !name.is_empty()) else {
            continue;
        };
        let Some(row) = rows
            .iter_mut()
            .find(|row| row["name"] == name && row["doctype"] == child["doctype"])
        else {
            continue;
        };
        let previous_rate = num(row.get("rate"));
        if let Some(price) = child.get("price_list_rate") {
            row["price_list_rate"] = price.clone();
            if num(Some(price)) == 0.0 {
                row["rate"] = price.clone();
            }
        }
        let Some(fields) = child.as_object() else {
            continue;
        };
        if fields.contains_key("discount_percentage") {
            put(row, "discount_amount", 0.0);
        } else if fields.contains_key("discount_amount") {
            put(row, "discount_percentage", 0.0);
        }
        if fields.contains_key("margin_type") && txt(child.get("margin_type")).is_empty() {
            put(row, "margin_rate_or_amount", 0.0);
        }
        for (key, value) in fields {
            if !matches!(
                key.as_str(),
                "doctype" | "name" | "free_item_data" | "price_list_rate"
            ) && !(key == "discount_amount" && num(child.get("discount_percentage")) != 0.0)
            {
                row[key] = value.clone();
            }
        }
        if child.get("price_list_rate").is_some()
            || child.get("discount_percentage").is_some()
            || child.get("discount_amount").is_some()
            || child.get("margin_type").is_some()
        {
            if num(row.get("price_list_rate")) != 0.0 {
                apply_pricing_rule_on_item(row, &precision);
            }
            if num(row.get("blanket_order_rate")) == 0.0 || num(row.get("rate")) != previous_rate {
                manual_rate(row, conversion_rate, &precision);
            }
            set_stock_uom_rate(row);
        }
    }
}

fn apply_product_discount(
    client: &ErpClient,
    doc: &mut Value,
    response: &Value,
) -> Result<(), String> {
    let Some(free_items) = response["free_item_data"]
        .as_array()
        .filter(|items| !items.is_empty())
    else {
        return Ok(());
    };
    let child_doctype = format!("{} Item", txt(doc.get("doctype")));
    let first = doc["items"][0].clone();
    let cost_center = if value_is_truthy(doc.get("is_pos")) {
        let profile = txt(doc.get("pos_profile"));
        let result = client
            .get_method(
                "frappe.client.get_value",
                &[
                    ("doctype", "POS Profile"),
                    ("filters", profile),
                    ("fieldname", "cost_center"),
                ],
            )
            .map_err(|error| khitmee_erp::friendly_message(error.as_ref()))?;
        result
            .get("cost_center")
            .filter(|value| value_is_truthy(Some(value)))
            .cloned()
    } else {
        None
    };
    for free in free_items {
        let existing = doc["items"].as_array().and_then(|items| {
            items.iter().position(|row| {
                value_is_truthy(row.get("is_free_item"))
                    && row["item_code"] == free["item_code"]
                    && row["pricing_rules"] == free["pricing_rules"]
            })
        });
        let index = existing.unwrap_or_else(|| {
            crate::frappe_write::child_table::add_child_row(doc, "items", &child_doctype, None)
        });
        let row = &mut doc["items"][index];
        copy_response_fields(row, free);
        if let Some(center) = &cost_center {
            row["cost_center"] = center.clone();
        }
        if index != 0 {
            for field in ["expense_account", "income_account"] {
                if let Some(value) = first.get(field) {
                    row[field] = value.clone();
                }
            }
        }
    }
    Ok(())
}

fn post(client: &ErpClient, endpoint: &str, payload: &Value) -> Result<Value, String> {
    let mut payload = payload.clone();
    canonicalize_wire_numbers(&mut payload);
    khitmee_erp::views::retry_when_busy(|| client.post_method(endpoint, &payload))
        .map_err(|error| khitmee_erp::friendly_message(error.as_ref()))
}

fn canonicalize_wire_numbers(value: &mut Value) {
    match value {
        Value::Object(fields) => fields.values_mut().for_each(canonicalize_wire_numbers),
        Value::Array(rows) => rows.iter_mut().for_each(canonicalize_wire_numbers),
        Value::Number(number) if number.is_f64() => {
            if let Some(n) = number
                .as_f64()
                .filter(|n| n.fract() == 0.0 && n.abs() < (1_u64 << 53) as f64)
            {
                *value = json!(n as i64);
            }
        }
        _ => {}
    }
}

// taxes_and_totals.js: add_taxes_from_item_tax_template
fn add_taxes_from_item_tax_template(
    doc: &mut Value,
    tax_map: &Value,
    settings: &TransactionSettings<'_>,
) {
    const DEFAULT: &str = "add_taxes_from_item_tax_template";
    let Some(boot) = settings.boot else {
        return;
    };
    let enabled = boot["user"]["defaults"]
        .get(DEFAULT)
        .or_else(|| boot["sysdefaults"].get(DEFAULT));
    if num(enabled) as i64 == 0 && txt(enabled).trim() != "true" {
        return;
    }
    let tax_doctype = if matches!(
        doc["doctype"].as_str(),
        Some("Quotation" | "Sales Order" | "Delivery Note" | "Sales Invoice")
    ) {
        "Sales Taxes and Charges"
    } else {
        "Purchase Taxes and Charges"
    };
    let child_meta = settings
        .metadata
        .and_then(|meta| frappe_root_meta_ref(meta, tax_doctype));
    let cost_center = doc["company"]
        .as_str()
        .and_then(|company| company_doc(boot, company))
        .and_then(|company| company["cost_center"].as_str())
        .filter(|center| !center.is_empty());
    for (account, rate) in item_tax_map_entries(tax_map) {
        if rate == NOT_APPLICABLE_TAX
            || doc["taxes"]
                .as_array()
                .is_some_and(|taxes| taxes.iter().any(|tax| tax["account_head"] == account))
        {
            continue;
        }
        let index =
            crate::frappe_write::child_table::add_child_row(doc, "taxes", tax_doctype, child_meta);
        let row = &mut doc["taxes"][index];
        row["charge_type"] = json!("On Net Total");
        row["rate"] = json!(0);
        row["set_by_item_tax_template"] = json!(true);
        if row["cost_center"] == ":Company" {
            row.as_object_mut().unwrap().remove("cost_center");
        }
        if row.get("cost_center").is_none() {
            if let Some(center) = cost_center {
                row["cost_center"] = json!(center);
            }
        }
        if child_meta.is_none() && tax_doctype == "Purchase Taxes and Charges" {
            row["category"] = json!("Total");
            row["add_deduct_tax"] = json!("Add");
        }
        if txt(row.get("description")).is_empty() {
            let description = account.rsplit_once(" - ").map_or("", |(name, _)| name);
            row["description"] = json!(description);
        }
        row["account_head"] = json!(account);
    }
}

fn update_item_tax_map(
    client: &ErpClient,
    doc: &mut Value,
    index: usize,
    settings: &TransactionSettings<'_>,
) -> Result<(), String> {
    let template = &doc["items"][index]["item_tax_template"];
    let tax_map = if txt(Some(template)).is_empty() {
        json!("{}")
    } else {
        post(
            client,
            "erpnext.stock.get_item_details.get_item_tax_map",
            &json!({"doc": doc, "tax_template": template, "as_json": true}),
        )?
    };
    add_taxes_from_item_tax_template(doc, &tax_map, settings);
    doc["items"][index]["item_tax_rate"] = tax_map;
    *doc = calculate_transaction_totals(doc, settings)?;
    Ok(())
}

fn update_rate_tax_template(
    client: &ErpClient,
    doc: &mut Value,
    index: usize,
    settings: &TransactionSettings<'_>,
) -> Result<(), String> {
    let item = &doc["items"][index];
    if txt(item.get("item_code")).is_empty() || num(item.get("rate")) == 0.0 {
        return Ok(());
    }
    let mut ctx = Map::new();
    for field in ["item_code", "base_net_rate", "item_tax_template"] {
        copy_present(&mut ctx, field, item.get(field));
    }
    for field in [
        "company",
        "tax_category",
        "posting_date",
        "bill_date",
        "transaction_date",
    ] {
        copy_present(&mut ctx, field, doc.get(field));
    }
    let response = post(
        client,
        "erpnext.stock.get_item_details.get_item_tax_template",
        &json!({"ctx": ctx}),
    )?;
    let template = response
        .as_str()
        .filter(|name| !name.is_empty())
        .map_or(Value::Null, |name| json!(name));
    if item["item_tax_template"] == template {
        return Ok(());
    }
    doc["items"][index]["item_tax_template"] = template;
    update_item_tax_map(client, doc, index, settings)
}

fn apply_price_list(
    client: &ErpClient,
    doc: &mut Value,
    index: Option<usize>,
    settings: &TransactionSettings<'_>,
) -> Result<(), String> {
    if index.is_none() {
        doc["plc_conversion_rate"] = json!("");
    }
    let items = doc["items"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let items = index.map_or(items, |index| items.get(index..=index).unwrap_or_default());
    let ctx = pricing_args(doc, items);
    if ctx["items"].as_array().is_some_and(Vec::is_empty) && txt(ctx.get("price_list")).is_empty() {
        return Ok(());
    }
    let payload = json!({"ctx": ctx, "doc": doc});
    let response = post(
        client,
        "erpnext.stock.get_item_details.apply_price_list",
        &payload,
    )?;
    let parent = &response["parent"];
    if !txt(parent.get("price_list_currency")).is_empty() {
        doc["price_list_currency"] = parent["price_list_currency"].clone();
    }
    if num(parent.get("plc_conversion_rate")) != 0.0 {
        doc["plc_conversion_rate"] = parent["plc_conversion_rate"].clone();
    }
    apply_pricing_children(doc, &response["children"], settings);
    for child in response["children"].as_array().into_iter().flatten() {
        apply_product_discount(client, doc, child)?;
    }
    if let Some(rows) = doc.get("items").and_then(Value::as_array) {
        if !rows.is_empty() {
            *doc = calculate_transaction_totals(doc, settings)?;
        }
    }
    Ok(())
}

fn refresh_item_tax_rates(
    client: &ErpClient, doc: &mut Value, source: &TaxTemplateSource,
) -> Result<(), String> {
    let taxes = doc["taxes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|tax| {
            let mut fields = Map::new();
            for field in ["account_head", "rate", "set_by_item_tax_template"] {
                copy_present(&mut fields, field, tax.get(field));
            }
            Value::Object(fields)
        })
        .collect::<Vec<_>>();
    let tax_doc = json!({"company": doc["company"], "taxes": taxes});
    let Some(items) = doc.get_mut("items").and_then(Value::as_array_mut) else {
        return Ok(());
    };
    let mut maps = HashMap::new();
    for item in items {
        if matches!(source, TaxTemplateSource::Address) && txt(item.get("item_code")).is_empty() {
            continue;
        }
        let template = txt(item.get("item_tax_template")).to_owned();
        let map = match maps.entry(template) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let map = post(
                    client,
                    "erpnext.stock.get_item_details.get_item_tax_map",
                    &json!({"doc": tax_doc, "tax_template": entry.key(), "as_json": true}),
                )?;
                entry.insert(map)
            }
        };
        item["item_tax_rate"] = map.clone();
    }
    Ok(())
}

fn address_display(doctype: &str, field: &str) -> Option<&'static str> {
    let selling = matches!(doctype, "Quotation" | "Sales Order" | "Delivery Note" | "Sales Invoice");
    match (selling, field) {
        (true, "customer_address") | (false, "supplier_address") => Some("address_display"),
        (true, "shipping_address_name") => Some("shipping_address"),
        (true, "company_address") => Some("company_address_display"),
        (true, "dispatch_address_name") => Some("dispatch_address"),
        (false, "dispatch_address") => Some("dispatch_address_display"),
        (false, "shipping_address") => Some("shipping_address_display"),
        (false, "billing_address") => Some("billing_address_display"),
        _ => None,
    }
}

fn has_taxes(doc: &Value, settings: &TransactionSettings<'_>) -> bool {
    settings.metadata
        .and_then(|payload| frappe_root_meta_ref(payload, txt(doc.get("doctype"))))
        .map_or(doc.get("taxes").is_some(), |meta| {
            frappe_fields(meta).iter().any(|field| field["fieldname"] == "taxes")
        })
}

pub(super) fn refresh_address_display(
    client: &ErpClient, doc: &mut Value, field: &str, display: &str,
) -> Result<(), String> {
    let address = txt(doc.get(field));
    if address.is_empty() {
        doc[display] = json!("");
    } else {
        let response = post(client, "frappe.contacts.doctype.address.address.get_address_display",
            &json!({"address_dict": address}))?;
        if let Some(value) = response.as_str().filter(|value| !value.is_empty()) {
            doc[display] = if field == "company_address" {
                json!(crate::frappe_report::format::strip_html_tags(value))
            } else {
                json!(value)
            };
        }
    }
    Ok(())
}

fn refresh_address(
    client: &ErpClient,
    doc: &mut Value,
    field: &str,
    display: &str,
    settings: &TransactionSettings<'_>,
) -> Result<(), String> {
    refresh_address_display(client, doc, field, display)?;
    let (billing, shipping) = match field {
        "customer_address" | "shipping_address_name" => ("customer_address", "shipping_address_name"),
        "supplier_address" => ("supplier_address", "supplier_address"),
        _ => return Ok(()),
    };
    if !has_taxes(doc, settings) {
        return Ok(());
    }
    tax_party_and_date(doc)?;
    let category = post(client, "erpnext.accounts.party.get_address_tax_category", &json!({
        "tax_category": wire_field(doc, "tax_category"),
        "billing_address": wire_field(doc, billing),
        "shipping_address": wire_field(doc, shipping),
    }))?;
    let item_taxes_changed = if category.is_string() && category != doc["tax_category"] {
        doc["tax_category"] = category;
        update_document_item_tax_map(client, doc, settings)?
    } else {
        false
    };
    let template_changed = set_party_taxes(client, doc, settings)?;
    if item_taxes_changed && !template_changed {
        *doc = calculate_transaction_totals(doc, settings)?;
    }
    Ok(())
}

fn wire_field<'a>(doc: &'a Value, field: &str) -> &'a Value {
    static EMPTY: std::sync::LazyLock<Value> = std::sync::LazyLock::new(|| json!(""));
    doc.get(field).filter(|value| !value.is_null()).unwrap_or(&EMPTY)
}

pub(super) fn tax_category_prerequisite(
    doc: &Value,
    settings: &TransactionSettings<'_>,
) -> Option<String> {
    if !has_taxes(doc, settings) {
        return None;
    }
    let doctype = txt(doc.get("doctype"));
    let meta = settings.metadata.and_then(|payload| frappe_root_meta_ref(payload, doctype));
    let definition = |key| meta.and_then(|meta| frappe_fields(meta).iter()
        .find(|field| field["fieldname"].as_str() == Some(key)));
    let label = |key, fallback: &'static str| definition(key).and_then(|field| field["label"].as_str()).unwrap_or(fallback);
    let prerequisite = if txt(doc.get("company")).is_empty() {
        label("company", "Company")
    } else if ["customer", "supplier", "lead", "party_name"].iter().all(|key| txt(doc.get(*key)).is_empty()) {
        match doctype {
            "Quotation" => doc["quotation_to"].as_str().filter(|kind| !kind.is_empty()).unwrap_or("Party"),
            "Supplier Quotation" | "Purchase Order" | "Purchase Receipt" | "Purchase Invoice" => label("supplier", "Supplier"),
            _ => label("customer", "Customer"),
        }
    } else if ["posting_date", "transaction_date"].iter().all(|key| txt(doc.get(*key)).is_empty()) {
        if definition("posting_date").is_some() || doc.get("posting_date").is_some() {
            label("posting_date", "Posting Date")
        } else {
            label("transaction_date", "Transaction Date")
        }
    } else {
        return None;
    };
    let category = label("tax_category", "Tax Category");
    Some(format!("{prerequisite} is required to apply taxes. Set {prerequisite}, then select {category} again."))
}

fn tax_party_and_date(doc: &Value) -> Result<(&str, &str, &str), String> {
    let (party_type, party) = [("Lead", "lead"), ("Customer", "customer"), ("Supplier", "supplier"),
        (txt(doc.get("quotation_to")), "party_name")]
        .into_iter().find_map(|(kind, field)| {
            let party = txt(doc.get(field));
            (!party.is_empty()).then_some((kind, party))
        }).ok_or("Select the party before applying taxes.")?;
    let date = ["posting_date", "transaction_date"].into_iter().map(|field| txt(doc.get(field)))
        .find(|date| !date.is_empty()).ok_or("Set the transaction date before applying taxes.")?;
    Ok((party_type, party, date))
}

fn set_party_taxes(client: &ErpClient, doc: &mut Value, settings: &TransactionSettings<'_>) -> Result<bool, String> {
    let company = txt(doc.get("company"));
    if company.is_empty() {
        return Err("Set Company before applying taxes.".into());
    }
    let (party_type, party, posting_date) = tax_party_and_date(doc)?;
    let billing = if !txt(doc.get("customer")).is_empty() || !txt(doc.get("lead")).is_empty() {
        "customer_address"
    } else {
        "supplier_address"
    };
    let template = post(client, "erpnext.accounts.party.set_taxes", &json!({
        "party": party, "party_type": party_type, "posting_date": posting_date, "company": company,
        "customer_group": wire_field(doc, "customer_group"), "supplier_group": wire_field(doc, "supplier_group"),
        "tax_category": wire_field(doc, "tax_category"), "billing_address": wire_field(doc, billing),
        "shipping_address": wire_field(doc, "shipping_address_name"),
    }))?;
    if !txt(Some(&template)).is_empty() && template != doc["taxes_and_charges"] {
        doc["taxes_and_charges"] = template;
        apply_tax_template(client, doc, settings, TaxTemplateSource::Address)?;
        return Ok(true);
    }
    Ok(false)
}

pub(super) fn restore_item_template_taxes(doc: &mut Value, settings: &TransactionSettings<'_>) {
    let maps: Vec<_> = doc["items"].as_array().into_iter().flatten()
        .filter(|item| !txt(item.get("item_tax_template")).is_empty())
        .filter_map(|item| item.get("item_tax_rate").cloned())
        .collect();
    for map in maps {
        add_taxes_from_item_tax_template(doc, &map, settings);
    }
}

pub(super) fn update_document_item_tax_map(
    client: &ErpClient,
    doc: &mut Value,
    settings: &TransactionSettings<'_>,
) -> Result<bool, String> {
    use super::list::frappe_js_truthy;

    if has_return_source(doc) {
        return Ok(false);
    }
    let mut item_codes = Vec::new();
    let mut item_rates = Map::new();
    let mut item_tax_templates = Map::new();
    for item in doc["items"].as_array().into_iter().flatten() {
        if !frappe_js_truthy(&item["item_code"]) {
            continue;
        }
        let name = item["name"].as_str().unwrap_or_else(|| {
            if item.get("name").is_some() {
                "null"
            } else {
                "undefined"
            }
        });
        item_codes.push(json!([item["item_code"], item["name"]]));
        copy_present(&mut item_rates, name, item.get("base_net_rate"));
        copy_present(&mut item_tax_templates, name, item.get("item_tax_template"));
    }
    if item_codes.is_empty() {
        return Ok(false);
    }
    doc["__unsaved"] = json!(1);
    let response = post(
        client,
        "erpnext.stock.get_item_details.get_item_tax_info",
        &json!({
            "doc": doc,
            "tax_category": txt(doc.get("tax_category")),
            "item_codes": item_codes,
            "item_rates": item_rates,
            "item_tax_templates": item_tax_templates,
        }),
    )?;
    let count = doc["items"].as_array().map_or(0, Vec::len);
    let tax_rows = doc["taxes"].as_array().map_or(0, Vec::len);
    let mut items_changed = false;
    for index in 0..count {
        let item = &mut doc["items"][index];
        let Some(name) = item["name"].as_str().filter(|name| !name.is_empty()) else {
            continue;
        };
        let tax = &response[name];
        if frappe_js_truthy(&tax["item_tax_template"]) {
            items_changed |= item["item_tax_template"] != tax["item_tax_template"]
                || item["item_tax_rate"] != tax["item_tax_rate"];
            item["item_tax_template"] = tax["item_tax_template"].clone();
            item["item_tax_rate"] = tax["item_tax_rate"].clone();
            add_taxes_from_item_tax_template(doc, &tax["item_tax_rate"], settings);
        }
    }
    Ok(items_changed || doc["taxes"].as_array().map_or(0, Vec::len) != tax_rows)
}

pub(super) fn header_triggers(doctype: &str, field: &str) -> bool {
    matches!(
        field,
        "selling_price_list"
            | "buying_price_list"
            | "taxes_and_charges"
            | "company"
            | "tax_category"
            | "shipping_rule"
    ) || address_display(doctype, field).is_some()
}

pub(super) fn apply_header_trigger(
    client: &ErpClient,
    doc: &mut Value,
    field: &str,
    settings: &TransactionSettings<'_>,
) -> Result<(), String> {
    if let Some(display) = address_display(txt(doc.get("doctype")), field) {
        return refresh_address(client, doc, field, display, settings);
    }
    if field == "tax_category" {
        let maps_updated = update_document_item_tax_map(client, doc, settings)?;
        let template_changed = has_taxes(doc, settings) && set_party_taxes(client, doc, settings)?;
        if !template_changed && maps_updated {
            *doc = calculate_transaction_totals(doc, settings)?;
        }
        return Ok(());
    }
    if field == "company" {
        return apply_company_header(client, doc, settings);
    }
    if field != "taxes_and_charges" {
        let previous_rates = doc["items"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|item| num(item.get("rate")))
            .collect::<Vec<_>>();
        apply_price_list(client, doc, None, settings)?;
        for (index, previous_rate) in previous_rates.into_iter().enumerate() {
            if num(doc["items"][index].get("rate")) != previous_rate {
                update_rate_tax_template(client, doc, index, settings)?;
            }
        }
        return Ok(());
    }
    apply_tax_template(client, doc, settings, TaxTemplateSource::Header)
}

enum TaxTemplateSource {
    Header,
    Address,
}

fn has_return_source(doc: &Value) -> bool {
    use super::list::frappe_js_truthy;

    frappe_js_truthy(&doc["is_return"]) && frappe_js_truthy(&doc["return_against"])
}

pub(super) fn refresh_company_shipping_address(
    client: &ErpClient,
    doc: &mut Value,
    settings: &TransactionSettings<'_>,
) -> Result<(), String> {
    let doctype = txt(doc.get("doctype"));
    if matches!(doctype, "Purchase Order" | "Purchase Receipt" | "Purchase Invoice")
        && txt(doc.get("shipping_address")).is_empty()
        && settings.metadata.and_then(|payload| frappe_root_meta_ref(payload, doctype))
            .map_or(doc.get("shipping_address").is_some(), |meta| {
                frappe_fields(meta).iter().any(|field| field["fieldname"] == "shipping_address")
            })
        && ["inter_company_order_reference", "internal_invoice_reference", "internal_order_reference"]
            .iter().all(|field| !value_is_truthy(doc.get(*field)))
        && !doc["items"].as_array().into_iter().flatten()
            .any(|item| value_is_truthy(item.get("delivered_by_supplier")))
    {
        let address = post(client, "erpnext.accounts.custom.address.get_shipping_address", &json!({
            "company": doc["company"], "address": wire_field(doc, "shipping_address"),
        }))?;
        if let Some(address) = address.as_array().filter(|values| values.len() >= 2) {
            doc["shipping_address"] = address[0].clone();
            doc["shipping_address_display"] = address[1].clone();
        }
    }
    Ok(())
}

// transaction.js: company
fn apply_company_header(
    client: &ErpClient,
    doc: &mut Value,
    settings: &TransactionSettings<'_>,
) -> Result<(), String> {
    let company = txt(doc.get("company")).to_owned();
    if company.is_empty() {
        return Ok(());
    }
    refresh_company_shipping_address(client, doc, settings)?;
    let doctype = txt(doc.get("doctype"));
    let selling = matches!(doctype, "Quotation" | "Sales Order" | "Delivery Note" | "Sales Invoice");
    let defaults = settings.boot.and_then(|boot| company_doc(boot, &company));
    let loaded_from_mapping = value_is_truthy(doc["__onload"].get("load_after_mapping"));
    if let Some((kind, party_field, account_field)) = match txt(doc.get("doctype")) {
        "Sales Invoice" => Some(("Customer", "customer", "debit_to")),
        "Purchase Invoice" => Some(("Supplier", "supplier", "credit_to")),
        _ => None,
    } {
        let party = txt(doc.get(party_field));
        if !party.is_empty() && (!loaded_from_mapping || txt(doc.get(account_field)).is_empty()) {
            let account = post(client, "erpnext.accounts.party.get_party_account", &json!({
                "company": company, "party_type": kind, "party": party,
            }))?;
            if txt(Some(&account)).is_empty() {
                return Ok(());
            }
            doc[account_field] = account;
        }
    }
    let doctype = txt(doc.get("doctype"));
    let mapped = doc["items"].get(0).is_some_and(|item| is_mapped_item(doc, item));
    if !mapped && !loaded_from_mapping {
        let (party_type, party) = match doctype {
            "Quotation" if doc["quotation_to"] == "Customer" => ("Customer", txt(doc.get("party_name"))),
            _ if selling => ("Customer", txt(doc.get("customer"))),
            _ => ("Supplier", txt(doc.get("supplier"))),
        };
        let party_currency = if party.is_empty() {
            Value::Null
        } else {
            post(client, "frappe.client.get_value", &json!({
                "doctype": party_type, "filters": {"name": party}, "fieldname": "default_currency",
            }))?
        };
        let company_currency = defaults.and_then(|company| company["default_currency"].as_str())
            .filter(|currency| !currency.is_empty())
            .map(str::to_owned).or_else(|| client.company_currency(&company));
        if let Some(company_currency) = company_currency {
            let currency = party_currency["default_currency"].as_str()
                .filter(|currency| !currency.is_empty()).unwrap_or(&company_currency);
            doc["currency"] = json!(currency);
            if currency == company_currency {
                doc["conversion_rate"] = 1.into();
            } else {
                let date = doc.get("transaction_date").filter(|date| !txt(Some(date)).is_empty())
                    .or_else(|| doc.get("posting_date"));
                doc["conversion_rate"] = post(client, "erpnext.setup.utils.get_exchange_rate", &json!({
                    "transaction_date": date, "from_currency": currency, "to_currency": company_currency,
                    "args": if selling { "for_selling" } else { "for_buying" },
                }))?;
            }
            if doc["price_list_currency"] == currency {
                doc["plc_conversion_rate"] = doc["conversion_rate"].clone();
            } else if doc["price_list_currency"] == company_currency {
                doc["plc_conversion_rate"] = 1.into();
            }
        }
    }

    let has_existing_taxes = doc["taxes"].as_array().is_some_and(|rows| !rows.is_empty());
    update_document_item_tax_map(client, doc, settings)?;
    if !(value_is_truthy(doc.get("is_return")) && !txt(doc.get("return_against")).is_empty()) {
        let current_template = txt(doc.get("taxes_and_charges"));
        if !current_template.is_empty() || !has_existing_taxes {
            let master = if selling { "Sales Taxes and Charges Template" } else { "Purchase Taxes and Charges Template" };
            let response = post(client, "erpnext.controllers.accounts_controller.get_default_taxes_and_charges", &json!({
                "master_doctype": master, "tax_template": current_template, "company": company,
            }))?;
            if !txt(response.get("taxes_and_charges")).is_empty() {
                doc["taxes_and_charges"] = response["taxes_and_charges"].clone();
            }
            if let Some(taxes) = response["taxes"].as_array() {
                let child = if selling { "Sales Taxes and Charges" } else { "Purchase Taxes and Charges" };
                doc["taxes"] = json!([]);
                for tax in taxes {
                    let index = crate::frappe_write::child_table::add_child_row(doc, "taxes", child, None);
                    copy_response_fields(&mut doc["taxes"][index], tax);
                }
                restore_item_template_taxes(doc, settings);
            }
        }
        *doc = calculate_transaction_totals(doc, settings)?;
    }
    let args = pricing_args(doc, doc["items"].as_array().into_iter().flatten());
    if !loaded_from_mapping && args["items"].as_array().is_some_and(|items| !items.is_empty()) {
        let children = post(client, "erpnext.accounts.doctype.pricing_rule.pricing_rule.apply_pricing_rule",
            &json!({"args": args, "doc": doc}))?;
        apply_pricing_children(doc, &children, settings);
        for child in children.as_array().into_iter().flatten() {
            apply_product_discount(client, doc, child)?;
        }
        *doc = calculate_transaction_totals(doc, settings)?;
    }
    if let Some(defaults) = defaults {
        let terms = if selling { "default_selling_terms" } else { "default_buying_terms" };
        if txt(doc.get("tc_name")).is_empty() && !txt(defaults.get(terms)).is_empty() {
            doc["tc_name"] = defaults[terms].clone();
        }
        if !txt(defaults.get("default_letter_head")).is_empty() {
            doc["letter_head"] = defaults["default_letter_head"].clone();
        }
    }
    Ok(())
}

fn apply_tax_template(
    client: &ErpClient,
    doc: &mut Value,
    settings: &TransactionSettings<'_>,
    source: TaxTemplateSource,
) -> Result<(), String> {
    let Some(template) = doc["taxes_and_charges"].as_str().filter(|template| !template.is_empty()) else {
        return Ok(());
    };
    let (template_doctype, tax_doctype) = if matches!(
        doc["doctype"].as_str(),
        Some("Quotation" | "Sales Order" | "Delivery Note" | "Sales Invoice")
    ) {
        (
            "Sales Taxes and Charges Template",
            "Sales Taxes and Charges",
        )
    } else {
        (
            "Purchase Taxes and Charges Template",
            "Purchase Taxes and Charges",
        )
    };
    let response = post(
        client,
        "erpnext.controllers.accounts_controller.get_taxes_and_charges",
        &json!({"master_doctype": template_doctype, "master_name": template}),
    )?;
    let taxes = response
        .as_array()
        .ok_or("Invalid taxes and charges response")?;
    let replaces_tax_rows = txt(doc.get("shipping_rule")).is_empty();
    if replaces_tax_rows {
        doc["taxes"] = json!([]);
    }
    let cost_center = doc
        .get("cost_center")
        .filter(|value| !txt(Some(value)).is_empty())
        .cloned();
    for tax in taxes {
        let index =
            crate::frappe_write::child_table::add_child_row(doc, "taxes", tax_doctype, None);
        let row = &mut doc["taxes"][index];
        copy_response_fields(row, tax);
        canonicalize_wire_numbers(row);
        if txt(row.get("cost_center")).is_empty() {
            if let Some(center) = &cost_center {
                row["cost_center"] = center.clone();
            }
        }
    }
    let address_change = matches!(source, TaxTemplateSource::Address);
    if replaces_tax_rows && address_change && has_return_source(doc) {
        restore_item_template_taxes(doc, settings);
    } else if replaces_tax_rows {
        refresh_item_tax_rates(client, doc, &source)?;
        if address_change {
            let item_tax_rates = doc["items"].as_array().into_iter().flatten()
                .filter(|item| !txt(item.get("item_code")).is_empty())
                .filter_map(|item| item.get("item_tax_rate").cloned()).collect::<Vec<_>>();
            for rates in item_tax_rates {
                add_taxes_from_item_tax_template(doc, &rates, settings);
            }
        }
    }
    *doc = calculate_transaction_totals(doc, settings)?;
    Ok(())
}

// transaction.js: shipping_rule
pub(super) fn apply_shipping_rule(
    client: &ErpClient,
    doc: &mut Value,
    settings: &TransactionSettings<'_>,
) -> Option<String> {
    if txt(doc.get("shipping_rule")).is_empty() {
        return None;
    }
    doc["__unsaved"] = json!(1);
    let failure = match khitmee_erp::views::retry_when_busy(|| client.apply_shipping_rule(doc)) {
        Ok(Some(mut updated)) if updated["doctype"] == doc["doctype"] => {
            for field in ["__islocal", "__onload", "__unsaved"] {
                if let Some(value) = doc.get(field) {
                    updated[field] = value.clone();
                }
            }
            *doc = calculate_transaction_discounted_totals(&updated, settings);
            return None;
        }
        Ok(_) => "The server did not return the updated transaction.".to_owned(),
        Err(error) => khitmee_erp::friendly_message(error.as_ref()),
    };
    doc["shipping_rule"] = "".into();
    Some(failure)
}

fn apply_server_pricing_rule(
    client: &ErpClient,
    doc: &mut Value,
    index: usize,
    settings: &TransactionSettings<'_>,
) -> Result<(), String> {
    let item = doc["items"]
        .get(index)
        .cloned()
        .ok_or_else(|| "Missing transaction item".to_owned())?;
    if txt(item.get("item_code")).is_empty()
        || value_is_truthy(doc["__onload"].get("load_after_mapping"))
    {
        return Ok(());
    }
    let payload = json!({"args": pricing_args(doc, [&item]), "doc": doc});
    let response = post(
        client,
        "erpnext.accounts.doctype.pricing_rule.pricing_rule.apply_pricing_rule",
        &payload,
    )?;
    apply_pricing_children(doc, &response, settings);
    for child in response.as_array().into_iter().flatten() {
        apply_product_discount(client, doc, child)?;
    }
    Ok(())
}

fn remove_server_pricing_rule(
    client: &ErpClient,
    doc: &mut Value,
    index: usize,
) -> Result<Option<usize>, String> {
    let item = doc["items"]
        .get(index)
        .cloned()
        .ok_or_else(|| "Missing transaction item".to_owned())?;
    let rules = txt(item.get("pricing_rules"));
    if rules.is_empty() {
        return Ok(Some(index));
    }
    let item_details = json!({
        "doctype": item.get("doctype").cloned().unwrap_or(Value::Null),
        "name": item.get("name").cloned().unwrap_or(Value::Null),
        "item_code": item.get("item_code").cloned().unwrap_or(Value::Null),
        "pricing_rules": item.get("pricing_rules").cloned().unwrap_or(Value::Null),
        "parenttype": item.get("parenttype").cloned().unwrap_or(Value::Null),
        "parent": item.get("parent").cloned().unwrap_or(Value::Null),
        "price_list_rate": item.get("price_list_rate").cloned().unwrap_or(json!(0)),
    });
    let payload = json!({
        "pricing_rules": item["pricing_rules"],
        "item_details": item_details,
        "item_code": item.get("item_code").cloned().unwrap_or(Value::Null),
        "rate": item.get("price_list_rate").cloned().unwrap_or(json!(0)),
    });
    let response = post(
        client,
        "erpnext.accounts.doctype.pricing_rule.pricing_rule.remove_pricing_rule_for_item",
        &payload,
    )?;
    if let Some(free_item) = response["remove_free_item"]
        .as_str()
        .filter(|item| !item.is_empty())
    {
        let removed: Vec<_> = doc["items"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
            .filter_map(|(position, row)| {
                let rule = txt(row.get("pricing_rules"));
                (row["item_code"] == free_item
                    && value_is_truthy(row.get("is_free_item"))
                    && rules.contains(rule))
                .then_some(position)
            })
            .collect();
        for &position in removed.iter().rev() {
            crate::frappe_write::child_table::delete_child_row(doc, "items", position);
        }
        return Ok((!removed.contains(&index))
            .then(|| index - removed.iter().filter(|&&position| position < index).count()));
    }
    if let Some(row) = item_mut(doc, index) {
        copy_response_fields(row, &response);
    }
    Ok(Some(index))
}

// transaction.js: process_item_selection
pub(super) fn select_item(
    client: &ErpClient,
    mut doc: Value,
    table: &str,
    index: usize,
    legacy: bool,
    settings: &TransactionSettings<'_>,
) -> Result<Option<Value>, String> {
    if !legacy {
        return khitmee_erp::views::retry_when_busy(|| {
            client.process_transaction_item(&doc, table, index + 1)
        })
        .map_err(|error| khitmee_erp::friendly_message(error.as_ref()));
    }
    if table != "items" {
        return Ok(None);
    }
    let parent = doc["name"].as_str().unwrap_or_default().to_owned();
    let Some(row) = item_mut(&mut doc, index) else {
        return Err("Missing transaction item".into());
    };
    if row.get("name").is_none() {
        row["name"] = json!(format!("new-item-{parent}-{}", index + 1));
    }
    row["weight_per_unit"] = json!(0);
    row["weight_uom"] = json!("");
    row["uom"] = Value::Null;
    row["conversion_factor"] = json!(0);
    row["barcode"] = Value::Null;
    row["pricing_rules"] = json!("");
    let dropped_discount = num(row.get("mapped_additional_discount_amount")) != 0.0;
    if dropped_discount {
        row["mapped_additional_discount_amount"] = json!(0);
    }
    let row = row.clone();
    if dropped_discount
        && !doc["items"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|item| num(item.get("mapped_additional_discount_amount")) != 0.0)
    {
        doc["discount_amount"] = json!(0);
    }
    let mut ctx = Map::new();
    for field in [
        "item_code",
        "barcode",
        "serial_no",
        "batch_no",
        "warehouse",
        "base_net_rate",
        "stock_qty",
        "conversion_factor",
        "weight_per_unit",
        "uom",
        "weight_uom",
        "manufacturer",
        "stock_uom",
        "cost_center",
        "item_tax_template",
        "use_serial_batch_fields",
        "serial_and_batch_bundle",
    ] {
        copy_present(&mut ctx, field, row.get(field));
    }
    for field in [
        "set_warehouse",
        "quotation_to",
        "supplier",
        "currency",
        "is_internal_supplier",
        "is_internal_customer",
        "conversion_rate",
        "price_list_currency",
        "plc_conversion_rate",
        "company",
        "order_type",
        "return_against",
        "is_subcontracted",
        "ignore_pricing_rule",
        "doctype",
        "name",
        "tax_category",
        "is_old_subcontracting_flow",
    ] {
        copy_present(&mut ctx, field, doc.get(field));
    }
    for (field, value) in [
        (
            "customer",
            doc.get("customer")
                .filter(|v| !txt(Some(v)).is_empty())
                .or_else(|| doc.get("party_name")),
        ),
        (
            "price_list",
            doc.get("selling_price_list")
                .filter(|v| !txt(Some(v)).is_empty())
                .or_else(|| doc.get("buying_price_list")),
        ),
        (
            "project",
            row.get("project")
                .filter(|v| !txt(Some(v)).is_empty())
                .or_else(|| doc.get("project")),
        ),
        ("net_rate", row.get("rate")),
        ("child_doctype", row.get("doctype")),
        ("child_docname", row.get("name")),
    ] {
        copy_present(&mut ctx, field, value);
    }
    let qty = row
        .get("qty")
        .filter(|v| value_is_truthy(Some(v)))
        .cloned()
        .unwrap_or(json!(1));
    ctx.insert("qty".into(), qty);
    ctx.insert("is_return".into(), json!(cint(doc.get("is_return"))));
    let pos = cint(doc.get("is_pos"));
    ctx.insert("is_pos".into(), json!(pos));
    if pos == 0 {
        ctx.insert("pos_profile".into(), json!(""));
    } else {
        copy_present(&mut ctx, "pos_profile", doc.get("pos_profile"));
    }
    if matches!(
        doc["doctype"].as_str(),
        Some("Sales Invoice" | "Purchase Invoice")
    ) {
        copy_present(&mut ctx, "update_stock", doc.get("update_stock"));
    } else {
        ctx.insert("update_stock".into(), json!(0));
    }
    let fields = post(
        client,
        "erpnext.stock.get_item_details.get_item_details",
        &json!({"ctx": ctx, "doc": doc}),
    )?;
    let conversion_rate = num(doc.get("conversion_rate"));
    let precision = settings.precision(&doc);
    if let Some(row) = item_mut(&mut doc, index) {
        copy_response_fields(row, &fields);
        apply_pricing_rule_on_item(row, &precision);
        manual_rate(row, conversion_rate, &precision);
    }
    let tax_map = doc["items"][index]["item_tax_rate"].clone();
    add_taxes_from_item_tax_template(&mut doc, &tax_map, settings);
    apply_product_discount(client, &mut doc, &fields)?;
    conversion_factor_fields(Some(client), &mut doc, index, &precision, settings, &mut None);
    stock_uom_rate(&mut doc, index);
    calculate_transaction_totals(&doc, settings).map(Some)
}

fn conversion_factor_fields(
    client: Option<&ErpClient>,
    doc: &mut Value,
    index: usize,
    precision: &TransactionPrecision<'_>,
    settings: &TransactionSettings<'_>,
    warning: &mut Option<String>,
) {
    let Some(item) = item_mut(doc, index) else {
        return;
    };
    let conversion = rounded_field(
        num(item.get("conversion_factor")),
        "conversion_factor",
        item,
        precision,
    );
    let qty = rounded_field(num(item.get("qty")), "qty", item, precision);
    put(item, "conversion_factor", conversion);
    put(item, "qty", qty);
    let stock_qty = rounded_field(qty * conversion, "stock_qty", item, precision);
    put(item, "stock_qty", stock_qty);
    put(
        item,
        "total_weight",
        num(item.get("stock_qty")) * num(item.get("weight_per_unit")),
    );
    if let Some(message) = refresh_shipping_for_weight(client, doc, settings) {
        match warning {
            Some(previous) => {
                previous.push('\n');
                previous.push_str(&message);
            }
            None => *warning = Some(message),
        }
    }
}

pub(super) fn refresh_shipping_for_weight(
    client: Option<&ErpClient>,
    doc: &mut Value,
    settings: &TransactionSettings<'_>,
) -> Option<String> {
    let total_weight = doc["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|row| num(row.get("total_weight")))
        .sum();
    let weight_changed = num(doc.get("total_net_weight")) != total_weight;
    put(doc, "total_net_weight", total_weight);
    client.filter(|_| weight_changed).and_then(|client| apply_shipping_rule(client, doc, settings))
}

fn calculate_received_qty(
    doc: &mut Value,
    index: usize,
    precision: &TransactionPrecision<'_>,
) -> Result<(), String> {
    let is_return = value_is_truthy(doc.get("is_return"));
    let row = &mut doc["items"][index];
    let qty = rounded_field(num(row.get("qty")), "qty", row, precision);
    let rejected = rounded_field(num(row.get("rejected_qty")), "rejected_qty", row, precision);
    put(row, "qty", qty);
    put(row, "rejected_qty", rejected);
    if !is_return && (qty < 0.0 || rejected < 0.0) {
        let label = if qty < 0.0 { "Accepted Quantity" } else { "Rejected Quantity" };
        return Err(format!(
            "Row #{}: {label} can not be negative for item {}",
            row["idx"],
            txt(row.get("item_code"))
        ));
    }
    let received = rounded_field(qty + rejected, "received_qty", row, precision);
    let conversion = rounded_field(num(row.get("conversion_factor")), "conversion_factor", row, precision);
    put(row, "received_qty", received);
    put(row, "received_stock_qty", received * conversion);
    Ok(())
}

fn stock_uom_rate(doc: &mut Value, index: usize) {
    if let Some(item) = item_mut(doc, index) {
        set_stock_uom_rate(item);
    }
}

fn set_stock_uom_rate(item: &mut Value) {
    let conversion = num(item.get("conversion_factor"));
    let rate = num(item.get("rate"));
    if rate != 0.0 && conversion != 0.0 {
        put(item, "stock_uom_rate", rate / conversion);
    }
}

fn set_gross_profit(
    doctype: &str,
    row: &mut Value,
    conversion_rate: f64,
    precision: &TransactionPrecision<'_>,
) {
    let valuation_rate = num(row.get("valuation_rate"));
    if matches!(doctype, "Sales Order" | "Quotation") && valuation_rate != 0.0 {
        let conversion_rate = if conversion_rate == 0.0 {
            1.0
        } else {
            conversion_rate
        };
        let profit =
            (num(row.get("rate")) * conversion_rate - valuation_rate) * num(row.get("stock_qty"));
        put(
            row,
            "gross_profit",
            rounded_field(profit, "amount", row, precision),
        );
    }
}

fn manual_rate(item: &mut Value, conversion_rate: f64, defaults: &TransactionPrecision<'_>) {
    let price = num(item.get("price_list_rate"));
    if price == 0.0 || num(item.get("blanket_order_rate")) != 0.0 {
        item["margin_type"] = json!("");
        for field in [
            "margin_rate_or_amount",
            "rate_with_margin",
            "discount_amount",
            "discount_percentage",
        ] {
            put(item, field, 0.0);
        }
    } else {
        let margin = num(item.get("margin_rate_or_amount"));
        let with_margin = if txt(item.get("margin_type")) == "Percentage" {
            price * (1.0 + margin / 100.0)
        } else {
            price + margin
        };
        let with_margin = rounded_field(with_margin, "rate_with_margin", item, defaults);
        if num(item.get("discount_percentage")) != 0.0 {
            let discount = rounded_field(
                with_margin * num(item.get("discount_percentage")) / 100.0,
                "discount_amount",
                item,
                defaults,
            );
            put(item, "discount_amount", discount);
        }
        let calculated = rounded_field(
            with_margin - num(item.get("discount_amount")),
            "rate",
            item,
            defaults,
        );
        let rate = rounded_field(num(item.get("rate")), "rate", item, defaults);
        if (calculated - rate).abs() > 0.0000001 {
            if rate > price {
                item["margin_type"] = json!("Amount");
                let margin = rounded_field(rate - price, "margin_rate_or_amount", item, defaults);
                put(item, "margin_rate_or_amount", margin);
                put(item, "rate_with_margin", rate);
                put(item, "discount_amount", 0.0);
                put(item, "discount_percentage", 0.0);
            } else {
                item["margin_type"] = json!("");
                put(item, "margin_rate_or_amount", 0.0);
                put(item, "rate_with_margin", price);
                let discount = rounded_field(price - rate, "discount_amount", item, defaults);
                put(item, "discount_amount", discount);
                put(item, "discount_percentage", 0.0);
            }
        }
    }
    let base_rate = rounded_field(
        num(item.get("rate_with_margin")) * conversion_rate,
        "base_rate_with_margin",
        item,
        defaults,
    );
    put(item, "base_rate_with_margin", base_rate);
}

// transaction.js: qty, conversion_factor, uom and rate
pub(crate) fn apply_item_trigger(
    client: Option<&ErpClient>,
    source: &Value,
    index: usize,
    field: &str,
    settings: &TransactionSettings<'_>,
) -> Result<Value, String> {
    apply_item_trigger_with_feedback(client, source, index, field, settings, &mut None).map(|(doc, _)| doc)
}

pub(super) fn apply_item_trigger_with_row(
    client: Option<&ErpClient>,
    source: &Value,
    index: usize,
    field: &str,
    settings: &TransactionSettings<'_>,
) -> Result<(Value, Option<usize>), String> {
    apply_item_trigger_with_feedback(client, source, index, field, settings, &mut None)
}

pub(super) fn apply_item_trigger_with_feedback(
    client: Option<&ErpClient>,
    source: &Value,
    index: usize,
    field: &str,
    settings: &TransactionSettings<'_>,
    warning: &mut Option<String>,
) -> Result<(Value, Option<usize>), String> {
    let mut doc = source.clone();
    let precision = settings.precision(source);
    let conversion_rate = num(doc.get("conversion_rate"));
    let item = doc["items"]
        .get(index)
        .cloned()
        .ok_or_else(|| "Missing transaction item".to_owned())?;
    match field {
        "rejected_qty" => {
            if matches!(txt(doc.get("doctype")), "Purchase Invoice" | "Purchase Receipt") {
                calculate_received_qty(&mut doc, index, &precision)?;
            }
            return Ok((doc, Some(index)));
        }
        "item_tax_template" => {
            if let Some(client) = client {
                update_item_tax_map(client, &mut doc, index, settings)?;
            }
            return Ok((doc, Some(index)));
        }
        "qty" => {
            let doctype = txt(doc.get("doctype"));
            if doctype == "Purchase Receipt"
                || (doctype == "Purchase Invoice" && value_is_truthy(doc.get("update_stock")))
            {
                *warning = calculate_received_qty(&mut doc, index, &precision).err();
            }
            if !is_mapped_item(&doc, &item) {
                let index = if let Some(client) = client {
                    let Some(index) = remove_server_pricing_rule(client, &mut doc, index)? else {
                        return calculate_transaction_totals(&doc, settings).map(|doc| (doc, None));
                    };
                    index
                } else {
                    index
                };
                conversion_factor_fields(client, &mut doc, index, &precision, settings, warning);
                if let Some(client) = client {
                    apply_price_list(client, &mut doc, Some(index), settings)?;
                }
                stock_uom_rate(&mut doc, index);
                if let Some(client) = client {
                    apply_server_pricing_rule(client, &mut doc, index, settings)?;
                    stock_uom_rate(&mut doc, index);
                    if !txt(item.get("item_code")).is_empty()
                        && !value_is_truthy(doc["__onload"].get("load_after_mapping"))
                    {
                        let conversion_rate = num(doc.get("conversion_rate"));
                        set_gross_profit(
                            txt(source.get("doctype")),
                            &mut doc["items"][index],
                            conversion_rate,
                            &precision,
                        );
                    }
                }
                return calculate_transaction_totals(&doc, settings).map(|doc| (doc, Some(index)));
            } else {
                conversion_factor_fields(client, &mut doc, index, &precision, settings, warning);
                stock_uom_rate(&mut doc, index);
            }
        }
        "stock_qty" => {
            if let Some(row) = item_mut(&mut doc, index) {
                let qty = num(row.get("qty"));
                let stock_qty = num(row.get("stock_qty"));
                let conversion = if qty != 0.0 && stock_qty != 0.0 {
                    rounded_field(stock_qty / qty, "conversion_factor", row, &precision)
                } else {
                    1.0
                };
                put(row, "conversion_factor", conversion);
            }
            return Ok((doc, Some(index)));
        }
        "conversion_factor" => {
            conversion_factor_fields(client, &mut doc, index, &precision, settings, warning);
            if let Some(client) = client {
                apply_price_list(client, &mut doc, Some(index), settings)?;
            }
            stock_uom_rate(&mut doc, index);
        }
        "uom" => {
            doc["items"][index]["pricing_rules"] = json!("");
            if let Some(client) = client.filter(|_| {
                !txt(item.get("item_code")).is_empty() && !txt(item.get("uom")).is_empty()
            }) {
                let item = doc["items"][index].clone();
                let response = post(
                    client,
                    "erpnext.stock.get_item_details.get_conversion_factor",
                    &json!({
                        "item_code": item.get("item_code").cloned().unwrap_or(Value::Null),
                        "uom": item.get("uom").cloned().unwrap_or(Value::Null),
                    }),
                )?;
                if let Some(row) = item_mut(&mut doc, index) {
                    row["conversion_factor"] = response
                        .get("conversion_factor")
                        .cloned()
                        .unwrap_or(json!(1));
                }
                conversion_factor_fields(Some(client), &mut doc, index, &precision, settings, warning);
                apply_price_list(client, &mut doc, Some(index), settings)?;
            }
            stock_uom_rate(&mut doc, index);
        }
        "price_list_rate"
        | "margin_type"
        | "margin_rate_or_amount"
        | "discount_percentage"
        | "discount_amount" => {
            if let Some(row) = item_mut(&mut doc, index) {
                if field == "discount_percentage" {
                    put(row, "discount_amount", 0.0);
                } else if field == "discount_amount" {
                    put(row, "discount_percentage", 0.0);
                }
                if field == "margin_type" && txt(row.get("margin_type")).is_empty() {
                    put(row, "margin_rate_or_amount", 0.0);
                }
                let selling = matches!(
                    txt(source.get("doctype")),
                    "Quotation" | "Sales Order" | "Delivery Note" | "Sales Invoice"
                );
                let discount_edit = field.starts_with("discount_");
                let previous_rate = num(row.get("rate"));
                if selling
                    && discount_edit
                    && num(row.get("price_list_rate")) == 0.0
                {
                    put(row, field, 0.0);
                } else {
                    apply_pricing_rule_on_item(row, &precision);
                    if previous_rate != num(row.get("rate")) {
                        manual_rate(row, conversion_rate, &precision);
                    }
                }
                if discount_edit || previous_rate != num(row.get("rate")) {
                    set_gross_profit(
                        txt(source.get("doctype")),
                        row,
                        conversion_rate,
                        &precision,
                    );
                }
            }
            stock_uom_rate(&mut doc, index);
        }
        "rate" => {
            if let Some(row) = item_mut(&mut doc, index) {
                let rate = rounded_field(num(row.get("rate")), "rate", row, &precision);
                put(row, "rate", rate);
                manual_rate(row, conversion_rate, &precision);
                set_gross_profit(txt(source.get("doctype")), row, conversion_rate, &precision);
            }
            stock_uom_rate(&mut doc, index);
        }
        "batch_no" => {
            if let Some(client) = client.filter(|_| !txt(item.get("batch_no")).is_empty()) {
                doc["items"][index]["use_serial_batch_fields"] = json!(1);
                let item = doc["items"][index].clone();
                let mut pctx = pricing_args(&doc, [&item]);
                pctx["batch_no"] = item.get("batch_no").cloned().unwrap_or(Value::Null);
                pctx["uom"] = item.get("uom").cloned().unwrap_or(Value::Null);
                let response = post(
                    client,
                    "erpnext.stock.get_item_details.get_batch_based_item_price",
                    &json!({
                        "pctx": pctx,
                        "item_code": item.get("item_code").cloned().unwrap_or(Value::Null),
                    }),
                )?;
                if let Some(row) = item_mut(&mut doc, index) {
                    if num(Some(&response)) != 0.0 {
                        row["price_list_rate"] = response.clone();
                        row["rate"] = response;
                    }
                }
            }
        }
        "warehouse" => {
            let buying = matches!(
                txt(doc.get("doctype")),
                "Supplier Quotation" | "Purchase Order" | "Purchase Receipt" | "Purchase Invoice"
            );
            if let Some(client) = client.filter(|_| {
                buying
                    && !txt(item.get("item_code")).is_empty()
                    && !txt(item.get("warehouse")).is_empty()
            }) {
                let item = doc["items"][index].clone();
                let response = post(
                    client,
                    "erpnext.stock.get_item_details.get_bin_details",
                    &json!({
                        "item_code": item.get("item_code").cloned().unwrap_or(Value::Null),
                        "warehouse": item.get("warehouse").cloned().unwrap_or(Value::Null),
                        "company": doc.get("company").cloned().unwrap_or(Value::Null),
                        "include_child_warehouses": true,
                    }),
                )?;
                if let Some(row) = item_mut(&mut doc, index) {
                    copy_response_fields(row, &response);
                }
            }
        }
        "serial_no" => {
            let is_return = value_is_truthy(doc.get("is_return"));
            let serial = txt(item.get("serial_no"));
            if serial.is_empty() || item["doctype"] == "Purchase Receipt Item Supplied" {
                return Ok((doc, Some(index)));
            }
            let row = &mut doc["items"][index];
            row["use_serial_batch_fields"] = json!(1);
            let serial = serial.replace(',', "\n");
            row["serial_no"] = json!(serial);
            let mut conversion = num(row.get("conversion_factor"));
            if conversion == 0.0 {
                conversion = 1.0;
                put(row, "conversion_factor", conversion);
            }
            if is_return {
                return Ok((doc, Some(index)));
            }
            let count = serial
                .split('\n')
                .filter(|serial| !serial.is_empty())
                .count() as f64;
            let qty = count / conversion;
            put(row, "qty", qty);
            put(row, "stock_qty", count);
            if qty != num(item.get("qty")) {
                return apply_item_trigger_with_feedback(client, &doc, index, "qty", settings, warning);
            }
            return Ok((doc, Some(index)));
        }
        _ => {}
    }
    doc = calculate_transaction_totals(&doc, settings)?;
    if let Some(client) = client {
        if field == "rate"
            || (matches!(
                field,
                "price_list_rate"
                    | "margin_type"
                    | "margin_rate_or_amount"
                    | "discount_percentage"
                    | "discount_amount"
            ) && num(item.get("rate")) != num(doc["items"][index].get("rate")))
        {
            update_rate_tax_template(client, &mut doc, index, settings)?;
        }
    }
    Ok((doc, Some(index)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use khitmee_erp::sysdefaults::SysDefaults;

    fn settings(defaults: &SysDefaults) -> TransactionSettings<'_> {
        TransactionSettings {
            defaults,
            boot: None,
            metadata: None,
        }
    }

    #[test]
    fn foreign_rate_edit_requires_conversion_and_domestic_defaults_to_one() {
        let defaults = SysDefaults {
            default_currency: "JPY".into(),
            ..SysDefaults::default()
        };
        let settings = settings(&defaults);
        let mut doc = json!({"doctype": "Sales Order", "currency": "USD",
            "items": [{"qty": 1, "rate": 100}]});
        for rate in [Value::Null, json!(0)] {
            doc["conversion_rate"] = rate;
            assert_eq!(
                apply_item_trigger(None, &doc, 0, "rate", &settings).unwrap_err(),
                "Exchange Rate is mandatory. Maybe Currency Exchange record is not created for USD to JPY"
            );
        }
        doc["currency"] = json!("JPY");
        let result = apply_item_trigger(None, &doc, 0, "rate", &settings).unwrap();
        assert_eq!(result["conversion_rate"].as_f64(), Some(1.0));
        assert_eq!(result["base_grand_total"].as_f64(), Some(100.0));
    }

    #[test]
    fn pricing_args_match_desk_shape() {
        let doc = json!({"doctype":"Sales Order", "name":"new-sales-order-1", "company":"Khitmee", "currency":"MMK", "conversion_rate":1, "selling_price_list":"Standard Selling", "plc_conversion_rate":1, "customer":"Cust", "transaction_date":"2026-05-12"});
        let item = json!({"doctype":"Sales Order Item", "name":"row-1", "item_code":"ITEM", "item_group":"Products", "qty":2, "uom":"Nos", "stock_uom":"Nos", "conversion_factor":1, "price_list_rate":100, "rate":100, "warehouse":"Stores"});
        let args = pricing_args(&doc, [&item]);
        assert_eq!(args["company"], "Khitmee");
        assert!(args.get("item_code").is_none());
        assert_eq!(args["items"].as_array().unwrap().len(), 1);
        assert_eq!(args["items"][0]["item_code"], "ITEM");
        assert_eq!(args["items"][0]["warehouse"], "Stores");
        assert_eq!(args["items"][0]["child_docname"], "row-1");
        assert_eq!(args["price_list"], "Standard Selling");
        assert_eq!(args["update_stock"].as_i64(), Some(0));
        assert!(args.get("taxes").is_none());
    }

    #[test]
    fn manual_rate_becomes_amount_margin_above_price_list() {
        let mut row = json!({"price_list_rate":100.0, "rate":125.0});
        manual_rate(
            &mut row,
            1.0,
            &settings(&SysDefaults::default()).precision(&Value::Null),
        );
        assert_eq!(row["margin_type"], "Amount");
        assert_eq!(row["margin_rate_or_amount"].as_f64(), Some(25.0));
        assert_eq!(row["discount_amount"].as_f64(), Some(0.0));
    }

    #[test]
    fn manual_rate_below_price_list_becomes_discount_amount() {
        let mut row = json!({"price_list_rate":100.0, "rate":80.0});
        manual_rate(
            &mut row,
            1.0,
            &settings(&SysDefaults::default()).precision(&Value::Null),
        );
        assert_eq!(row["margin_type"], "");
        assert_eq!(row["discount_amount"].as_f64(), Some(20.0));
        assert_eq!(row["rate_with_margin"].as_f64(), Some(100.0));
    }

    #[test]
    fn blanket_order_discount_survives_repricing_at_the_same_rate() {
        let mut doc = json!({"doctype": "Sales Order", "conversion_rate": 1,
            "items": [{"doctype": "Sales Order Item", "parenttype": "Sales Order", "name": "row",
                       "rate": 72, "price_list_rate": 100, "blanket_order_rate": 40,
                       "conversion_factor": 2, "discount_percentage": 10}]});
        let response =
            json!([{"doctype": "Sales Order Item", "name": "row", "price_list_rate": 100}]);
        apply_pricing_children(&mut doc, &response, &settings(&SysDefaults::default()));
        let item = &doc["items"][0];
        assert_eq!(item["rate"].as_f64(), Some(72.0));
        assert_eq!(item["discount_percentage"].as_f64(), Some(10.0));
        assert_eq!(item["discount_amount"].as_f64(), Some(8.0));
        assert_eq!(item["rate_with_margin"].as_f64(), Some(80.0));

        doc["items"][0]["rate"] = json!(75);
        apply_pricing_children(&mut doc, &response, &settings(&SysDefaults::default()));
        let item = &doc["items"][0];
        assert_eq!(item["rate"].as_f64(), Some(72.0));
        assert_eq!(item["discount_percentage"].as_f64(), Some(0.0));
        assert_eq!(item["discount_amount"].as_f64(), Some(0.0));
    }

    #[test]
    fn discount_edit_recalculates_rate_without_network() {
        let doc = json!({"doctype":"Sales Order", "currency":"MMK", "conversion_rate":1, "items":[{"qty":2, "price_list_rate":100, "discount_percentage":10, "conversion_factor":1}], "taxes":[]});
        let out = apply_item_trigger(
            None,
            &doc,
            0,
            "discount_percentage",
            &settings(&SysDefaults::default()),
        )
        .unwrap();
        assert_eq!(out["items"][0]["rate"].as_f64(), Some(90.0));
        assert_eq!(out["items"][0]["amount"].as_f64(), Some(180.0));
        assert_eq!(out["grand_total"].as_f64(), Some(180.0));
    }

    #[test]
    fn repricing_preserves_a_manual_discount_unless_the_server_replaces_it() {
        let mut doc = json!({"conversion_rate": 1, "items": [{
            "doctype": "Sales Invoice Item", "name": "row-1", "conversion_factor": 1,
            "price_list_rate": 125, "rate": 111.25, "discount_percentage": 11,
            "discount_amount": 13.75, "rate_with_margin": 125,
        }]});
        let mut prices =
            json!([{"doctype": "Sales Invoice Item", "name": "row-1", "price_list_rate": 130}]);
        let defaults = SysDefaults::default();
        apply_pricing_children(&mut doc, &prices, &settings(&defaults));
        assert_eq!(doc["items"][0]["rate"].as_f64(), Some(115.7));
        assert_eq!(doc["items"][0]["discount_amount"].as_f64(), Some(14.3));
        assert_eq!(doc["items"][0]["stock_uom_rate"].as_f64(), Some(115.7));

        prices[0]["discount_percentage"] = json!(0);
        apply_pricing_children(&mut doc, &prices, &settings(&defaults));
        assert_eq!(doc["items"][0]["rate"].as_f64(), Some(130.0));
        assert_eq!(doc["items"][0]["discount_amount"].as_f64(), Some(0.0));
    }
}
