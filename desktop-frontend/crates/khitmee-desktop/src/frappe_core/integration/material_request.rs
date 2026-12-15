// Web source: erpnext/stock/doctype/material_request/material_request.js.
use crate::frappe_core::{form::frappe_truthy, transaction_totals::TransactionSettings};
use khitmee_erp::{friendly_message, ErpClient};
use serde_json::{json, Map, Value};

pub(super) const DOCTYPE: &str = "Material Request";
const TABLE: &str = "items";
const ITEM_DETAILS: &str = "erpnext.stock.get_item_details.get_item_details";
const DETAIL_FIELDS: [&str; 8] = [
    "actual_qty",
    "projected_qty",
    "min_order_qty",
    "item_name",
    "stock_uom",
    "uom",
    "conversion_factor",
    "stock_qty",
];
const OVERWRITE_FIELDS: [&str; 3] = ["description", "manufacturer", "manufacturer_part_no"];

pub(crate) fn warehouse_label(doc: &Value) -> &'static str {
    match doc["material_request_type"].as_str() {
        Some("Material Transfer") => "Target Warehouse",
        Some("Material Issue") => "From Warehouse",
        _ => "Warehouse",
    }
}

pub(crate) fn customer_required(doc: &Value) -> bool {
    doc["doctype"] == DOCTYPE && doc["material_request_type"] == "Customer Provided"
}

pub(crate) fn apply_default_buying_price_list(client: &ErpClient, boot: Option<&Value>, doc: &mut Value) -> bool {
    if doc["doctype"] != DOCTYPE || frappe_truthy(doc.get("buying_price_list")) {
        return false;
    }
    let Some(price_list) = boot.and_then(|boot| crate::frappe_core::transaction_defaults::user_default(&boot["user"]["defaults"]["buying_price_list"]))
    else { return false };
    let permitted = client.get_method("frappe.client.has_permission", &[
        ("doctype", "Price List"), ("docname", price_list), ("perm_type", "read"),
    ]).ok().is_some_and(|reply| reply["has_permission"] == true || reply == true);
    if permitted {
        doc["buying_price_list"] = json!(price_list);
    }
    permitted
}

pub(super) fn handles_header(doc: &Value, field: &str) -> bool {
    doc["doctype"] == DOCTYPE && matches!(field, "transaction_date" | "schedule_date" | "material_request_type" | "set_from_warehouse" | "company")
}

pub(super) fn apply_company(client: &ErpClient, doc: &mut Value, settings: &TransactionSettings) -> Result<(), String> {
    if doc["doctype"] != DOCTYPE {
        return Ok(());
    }
    let has_letter_head = settings.metadata.and_then(|meta| super::frappe_root_meta(meta, DOCTYPE))
        .is_some_and(|meta| super::frappe_fields(&meta).iter().any(|field| field["fieldname"] == "letter_head"));
    if !has_letter_head {
        return Ok(());
    }
    let Some(company) = doc["company"].as_str().filter(|value| !value.is_empty()).map(str::to_owned)
    else { return Ok(()) };
    let defaults = client.get_method("frappe.client.get_value", &[
        ("doctype", "Company"), ("fieldname", "default_letter_head"), ("filters", &company),
    ]).map_err(|error| friendly_message(error.as_ref()))?;
    if frappe_truthy(defaults.get("default_letter_head")) {
        doc["letter_head"] = defaults["default_letter_head"].clone();
    }
    Ok(())
}

pub(super) fn handles_row(doc: &Value, table: &str, field: &str) -> bool {
    doc["doctype"] == DOCTYPE
        && table == TABLE
        && matches!(field, "item_code" | "qty" | "warehouse" | "from_warehouse" | "conversion_factor" | "rate" | "schedule_date")
}

pub(super) fn initialize_row(doc: &mut Value, table: &str, row_index: usize) {
    if doc["doctype"] != DOCTYPE || table != TABLE {
        return;
    }
    let inherited = if frappe_truthy(doc.get("schedule_date")) {
        Some(doc["schedule_date"].clone())
    } else if row_index > 0 {
        doc[TABLE].as_array()
            .and_then(|rows| rows.first())
            .map(|first| first["schedule_date"].clone())
            .filter(|value| frappe_truthy(Some(value)))
    } else {
        None
    };
    if let Some(date) = inherited {
        if let Some(row) = doc[TABLE].as_array_mut().and_then(|rows| rows.get_mut(row_index)) {
            row["schedule_date"] = date;
        }
    }
}

pub(super) fn apply_header(doc: &mut Value, field: &str) {
    match field {
        "transaction_date" => doc["schedule_date"] = json!(""),
        "schedule_date" => {
            if frappe_truthy(doc.get("schedule_date")) {
                let date = doc["schedule_date"].clone();
                if let Some(rows) = doc[TABLE].as_array_mut() {
                    for row in rows {
                        row["schedule_date"] = date.clone();
                    }
                }
            }
        }
        "material_request_type" => {
            if doc["material_request_type"] != "Material Transfer" {
                doc["set_from_warehouse"] = json!("");
            }
        }
        "set_from_warehouse" => {
            if doc["material_request_type"] == "Material Transfer" && frappe_truthy(doc.get("set_from_warehouse")) {
                let warehouse = doc["set_from_warehouse"].clone();
                if let Some(rows) = doc[TABLE].as_array_mut() {
                    for row in rows {
                        row["from_warehouse"] = warehouse.clone();
                    }
                }
            }
        }
        _ => {}
    }
}

fn copy_schedule_date(doc: &mut Value) {
    if !frappe_truthy(doc.get("schedule_date")) {
        return;
    }
    copy_schedule_date_from(doc, doc["schedule_date"].clone());
}

fn copy_schedule_date_from(doc: &mut Value, date: Value) {
    if !frappe_truthy(Some(&date)) {
        return;
    }
    if let Some(rows) = doc[TABLE].as_array_mut() {
        for row in rows {
            if !frappe_truthy(row.get("schedule_date")) {
                row["schedule_date"] = date.clone();
            }
        }
    }
}

pub(super) fn refresh_from_warehouse_rows(
    client: &ErpClient,
    boot: &Value,
    doc: &mut Value,
) -> Result<(), String> {
    if doc["material_request_type"] != "Material Transfer" || !frappe_truthy(doc.get("set_from_warehouse")) {
        return Ok(());
    }
    let row_count = doc[TABLE].as_array().map_or(0, Vec::len);
    for row_index in 0..row_count {
        fetch_item_details(client, boot, doc, row_index, false)?;
    }
    Ok(())
}

pub(super) fn edit_row(
    client: &ErpClient,
    boot: &Value,
    doc: &mut Value,
    row_index: usize,
    field: &str,
) -> Result<Option<String>, String> {
    let mut warning = None;
    match field {
        "item_code" => {
            if let Some(row) = doc[TABLE].as_array_mut().and_then(|rows| rows.get_mut(row_index)) {
                row["rate"] = json!(0);
                row["uom"] = json!("");
            }
            copy_schedule_date(doc);
            fetch_item_details(client, boot, doc, row_index, true)?;
        }
        "qty" => {
            let (qty, minimum) = doc[TABLE].as_array().and_then(|rows| rows.get(row_index))
                .map(|row| (number(&row["qty"]), number(&row["min_order_qty"])))
                .unwrap_or_default();
            if qty < minimum {
                warning = Some("Warning: Material Requested Qty is less than Minimum Order Qty".to_owned());
            }
            calculate_amount(doc, row_index);
            fetch_item_details(client, boot, doc, row_index, false)?;
        }
        "warehouse" | "from_warehouse" | "conversion_factor" => {
            fetch_item_details(client, boot, doc, row_index, false)?;
        }
        "rate" => calculate_amount(doc, row_index),
        "schedule_date" => {
            if let Some(date) = doc[TABLE].as_array().and_then(|rows| rows.get(row_index))
                .map(|row| row["schedule_date"].clone())
                .filter(|value| frappe_truthy(Some(value)))
            {
                if frappe_truthy(doc.get("schedule_date")) {
                    copy_schedule_date(doc);
                } else {
                    copy_schedule_date_from(doc, date);
                }
            }
        }
        _ => {}
    }
    Ok(warning)
}

fn calculate_amount(doc: &mut Value, row_index: usize) {
    if let Some(row) = doc[TABLE].as_array_mut().and_then(|rows| rows.get_mut(row_index)) {
        row["amount"] = json!(number(&row["qty"]) * number(&row["rate"]));
    }
}

fn number(value: &Value) -> f64 {
    value.as_f64().or_else(|| value.as_str()?.trim().parse().ok()).unwrap_or_default()
}

fn qty_or_one(value: &Value) -> Value {
    if !frappe_truthy(Some(value)) { json!(1) } else { value.clone() }
}

fn fetch_item_details(
    client: &ErpClient,
    boot: &Value,
    doc: &mut Value,
    row_index: usize,
    overwrite_warehouse: bool,
) -> Result<(), String> {
    let Some(row) = doc[TABLE].as_array().and_then(|rows| rows.get(row_index)).cloned() else {
        return Ok(());
    };
    if row["item_code"].as_str().is_none_or(str::is_empty) {
        return Ok(());
    }
    let mut ctx = Map::new();
    for field in ["item_code", "from_warehouse", "warehouse"] {
        if let Some(value) = row.get(field) {
            ctx.insert(field.into(), value.clone());
        }
    }
    for field in ["doctype", "buying_price_list", "name", "company", "material_request_type"] {
        if let Some(value) = doc.get(field) {
            ctx.insert(field.into(), value.clone());
        }
    }
    if let Some(currency) = boot["user"]["defaults"].get("currency") {
        ctx.insert("currency".into(), currency.as_array().and_then(|values| values.first()).unwrap_or(currency).clone());
    }
    ctx.insert("qty".into(), row.get("qty").map_or(json!(1), qty_or_one));
    for field in ["stock_qty", "rate", "uom", "conversion_factor", "project"] {
        if let Some(value) = row.get(field) {
            ctx.insert(field.into(), value.clone());
        }
    }
    ctx.insert("conversion_rate".into(), json!(1));
    ctx.insert("plc_conversion_rate".into(), json!(1));
    let reply = client.post_method(ITEM_DETAILS, &json!({
        "ctx": Value::Object(ctx),
        "overwrite_warehouse": overwrite_warehouse,
    })).map_err(|error| friendly_message(error.as_ref()))?;

    let mut copyable = Vec::new();
    if let Some(fields) = reply.as_object() {
        for (key, value) in fields {
            copyable.push((key.clone(), value.clone()));
        }
    }
    if let Some(row) = doc[TABLE].as_array_mut().and_then(|rows| rows.get_mut(row_index)) {
        for (key, value) in copyable {
            let allowed = DETAIL_FIELDS.contains(&key.as_str())
                || (overwrite_warehouse && OVERWRITE_FIELDS.contains(&key.as_str()));
            if !frappe_truthy(row.get(&key)) || allowed {
                row[key] = value;
            }
        }
        if row["price_list_rate"] != reply["price_list_rate"] {
            row["rate"] = json!(0.0);
            row["price_list_rate"] = reply["price_list_rate"].clone();
            row["rate"] = reply["price_list_rate"].clone();
            row["amount"] = json!(number(&row["qty"]) * number(&row["rate"]));
        }
    }
    Ok(())
}
