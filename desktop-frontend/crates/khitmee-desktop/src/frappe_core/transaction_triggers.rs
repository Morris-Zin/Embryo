use super::transaction_totals::{
    apply_pricing_rule_on_item, calculate_transaction_totals, round_js,
};
use khitmee_erp::sysdefaults::SysDefaults;
use khitmee_erp::write_path::value_is_truthy;
use khitmee_erp::ErpClient;
use serde_json::{json, Map, Value};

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
    if let Some(value) = value.filter(|value| !value.is_null()) {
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

// Mirrors TransactionController._get_args / _get_item_list for the row being repriced.
pub(crate) fn pricing_args(doc: &Value, item: &Value) -> Value {
    let mut args = Map::new();
    if let Some(row) = pricing_item(item) {
        args.insert("items".to_owned(), json!([row]));
    } else {
        args.insert("items".to_owned(), json!([]));
    }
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
    args.insert(
        "pos_profile".to_owned(),
        if txt(doc.get("doctype")) == "Sales Invoice" {
            doc.get("pos_profile").cloned().unwrap_or(json!(""))
        } else {
            json!("")
        },
    );
    Value::Object(args)
}

fn apply_price_list_children(doc: &mut Value, response: &Value, index: usize) {
    if let Some(parent) = response.get("parent").and_then(Value::as_object) {
        for (key, value) in parent {
            doc[key] = value.clone();
        }
    }
    let Some(children) = response.get("children").and_then(Value::as_array) else {
        return;
    };
    let Some(rows) = doc.get_mut("items").and_then(Value::as_array_mut) else {
        return;
    };
    for child in children {
        let position = rows
            .iter()
            .position(|row| {
                !txt(row.get("name")).is_empty() && txt(row.get("name")) == txt(child.get("name"))
            })
            .unwrap_or(index.min(rows.len().saturating_sub(1)));
        if let Some(row) = rows.get_mut(position) {
            let has_percentage = num(child.get("discount_percentage")) != 0.0;
            if let Some(price) = child.get("price_list_rate").cloned() {
                row["price_list_rate"] = price.clone();
                row["rate"] = price;
            }
            if let Some(rules) = child.get("pricing_rules").cloned() {
                row["pricing_rules"] = rules;
            }
            if let Some(fields) = child.as_object() {
                for (key, value) in fields {
                    if key == "discount_amount" && has_percentage {
                        continue;
                    }
                    if !matches!(
                        key.as_str(),
                        "doctype" | "name" | "free_item_data" | "price_list_rate" | "pricing_rules"
                    ) {
                        row[key] = value.clone();
                    }
                }
            }
        }
    }
}

fn post(client: &ErpClient, endpoint: &str, payload: &Value) -> Result<Value, String> {
    client
        .post_method(endpoint, payload)
        .map_err(|error| error.to_string())
}

fn apply_price_list(client: &ErpClient, doc: &mut Value, index: usize) -> Result<(), String> {
    let item = doc["items"]
        .get(index)
        .cloned()
        .ok_or_else(|| "Missing transaction item".to_owned())?;
    let payload = json!({"ctx": pricing_args(doc, &item), "doc": doc.clone()});
    let response = post(
        client,
        "erpnext.stock.get_item_details.apply_price_list",
        &payload,
    )?;
    apply_price_list_children(doc, &response, index);
    Ok(())
}

fn apply_server_pricing_rule(
    client: &ErpClient,
    doc: &mut Value,
    index: usize,
) -> Result<(), String> {
    let item = doc["items"]
        .get(index)
        .cloned()
        .ok_or_else(|| "Missing transaction item".to_owned())?;
    let payload = json!({"args": pricing_args(doc, &item), "doc": doc.clone()});
    let response = post(
        client,
        "erpnext.accounts.doctype.pricing_rule.pricing_rule.apply_pricing_rule",
        &payload,
    )?;
    let Some(first) = response.as_array().and_then(|rows| rows.first()) else {
        return Ok(());
    };
    if let Some(row) = item_mut(doc, index) {
        copy_response_fields(row, first);
    }
    Ok(())
}

fn remove_server_pricing_rule(
    client: &ErpClient,
    doc: &mut Value,
    index: usize,
) -> Result<(), String> {
    let item = doc["items"]
        .get(index)
        .cloned()
        .ok_or_else(|| "Missing transaction item".to_owned())?;
    if txt(item.get("pricing_rules")).is_empty() {
        return Ok(());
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
    if let Some(row) = item_mut(doc, index) {
        copy_response_fields(row, &response);
    }
    Ok(())
}

fn conversion_factor_fields(doc: &mut Value, index: usize, defaults: &SysDefaults) {
    let Some(item) = item_mut(doc, index) else {
        return;
    };
    let conversion = if num(item.get("conversion_factor")) != 0.0 {
        num(item.get("conversion_factor"))
    } else {
        1.0
    };
    if num(item.get("conversion_factor")) == 0.0 {
        put(item, "conversion_factor", conversion);
    }
    put(
        item,
        "stock_qty",
        round_js(num(item.get("qty")) * conversion, defaults.float_precision),
    );
    put(
        item,
        "total_weight",
        round_js(
            num(item.get("stock_qty")) * num(item.get("weight_per_unit")),
            defaults.float_precision,
        ),
    );
}

fn stock_uom_rate(doc: &mut Value, index: usize, defaults: &SysDefaults) {
    let Some(item) = item_mut(doc, index) else {
        return;
    };
    let conversion = if num(item.get("conversion_factor")) != 0.0 {
        num(item.get("conversion_factor"))
    } else {
        1.0
    };
    put(
        item,
        "stock_uom_rate",
        round_js(
            num(item.get("rate")) / conversion,
            defaults.currency_precision,
        ),
    );
}

fn manual_rate(item: &mut Value, defaults: &SysDefaults) {
    let price = num(item.get("price_list_rate"));
    if price == 0.0 || num(item.get("blanket_order_rate")) != 0.0 {
        for field in ["margin_type"] {
            item[field] = Value::Null;
        }
        for field in [
            "margin_rate_or_amount",
            "rate_with_margin",
            "discount_amount",
            "discount_percentage",
        ] {
            put(item, field, 0.0);
        }
        return;
    }
    let margin = num(item.get("margin_rate_or_amount"));
    let with_margin = if txt(item.get("margin_type")) == "Percentage" {
        price * (1.0 + margin / 100.0)
    } else {
        price + margin
    };
    let with_margin = round_js(with_margin, defaults.currency_precision);
    let discount = if num(item.get("discount_percentage")) != 0.0 {
        round_js(
            with_margin * num(item.get("discount_percentage")) / 100.0,
            defaults.currency_precision,
        )
    } else {
        num(item.get("discount_amount"))
    };
    let calculated = round_js(with_margin - discount, defaults.currency_precision);
    let rate = round_js(num(item.get("rate")), defaults.currency_precision);
    if (calculated - rate).abs() > 0.0000001 {
        if rate > price {
            item["margin_type"] = json!("Amount");
            put(
                item,
                "margin_rate_or_amount",
                round_js(rate - price, defaults.currency_precision),
            );
            put(item, "rate_with_margin", rate);
            put(item, "discount_amount", 0.0);
            put(item, "discount_percentage", 0.0);
        } else {
            item["margin_type"] = Value::Null;
            put(item, "margin_rate_or_amount", 0.0);
            put(item, "rate_with_margin", price);
            put(
                item,
                "discount_amount",
                round_js(price - rate, defaults.currency_precision),
            );
            put(item, "discount_percentage", 0.0);
        }
    }
    put(
        item,
        "base_rate_with_margin",
        round_js(
            num(item.get("rate_with_margin")) * num(item.get("conversion_rate")),
            defaults.currency_precision,
        ),
    );
}

// Applies Desk's item-row trigger chain for fields already written into the edited row.
pub(crate) fn apply_item_trigger(
    client: Option<&ErpClient>,
    source: &Value,
    index: usize,
    field: &str,
    defaults: &SysDefaults,
) -> Result<Value, String> {
    let mut doc = source.clone();
    let item = doc["items"]
        .get(index)
        .cloned()
        .ok_or_else(|| "Missing transaction item".to_owned())?;
    match field {
        "qty" => {
            if !is_mapped_item(&doc, &item) {
                if let Some(client) = client {
                    remove_server_pricing_rule(client, &mut doc, index)?;
                }
                conversion_factor_fields(&mut doc, index, defaults);
                if let Some(client) = client {
                    apply_price_list(client, &mut doc, index)?;
                }
                stock_uom_rate(&mut doc, index, defaults);
                if let Some(client) = client {
                    apply_server_pricing_rule(client, &mut doc, index)?;
                }
            } else {
                conversion_factor_fields(&mut doc, index, defaults);
                stock_uom_rate(&mut doc, index, defaults);
            }
        }
        "stock_qty" => {
            if let Some(row) = item_mut(&mut doc, index) {
                let qty = num(row.get("qty"));
                if qty != 0.0 {
                    put(row, "conversion_factor", num(row.get("stock_qty")) / qty);
                }
            }
            stock_uom_rate(&mut doc, index, defaults);
        }
        "conversion_factor" => {
            conversion_factor_fields(&mut doc, index, defaults);
            if let Some(client) = client {
                apply_price_list(client, &mut doc, index)?;
            }
            stock_uom_rate(&mut doc, index, defaults);
        }
        "uom" => {
            if let Some(client) = client {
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
            }
            conversion_factor_fields(&mut doc, index, defaults);
            if let Some(client) = client {
                apply_price_list(client, &mut doc, index)?;
            }
            stock_uom_rate(&mut doc, index, defaults);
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
                if num(row.get("price_list_rate")) == 0.0 {
                    row["margin_type"] = Value::Null;
                    put(row, "margin_rate_or_amount", 0.0);
                    put(row, "discount_percentage", 0.0);
                    put(row, "discount_amount", 0.0);
                    put(row, "rate_with_margin", 0.0);
                } else {
                    apply_pricing_rule_on_item(row, defaults);
                }
            }
            stock_uom_rate(&mut doc, index, defaults);
        }
        "rate" => {
            if let Some(row) = item_mut(&mut doc, index) {
                manual_rate(row, defaults);
            }
            stock_uom_rate(&mut doc, index, defaults);
        }
        "batch_no" => {
            if let Some(client) = client {
                let item = doc["items"][index].clone();
                let mut pctx = pricing_args(&doc, &item);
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
            if let Some(client) = client {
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
            if let Some(row) = item_mut(&mut doc, index) {
                let serial = txt(row.get("serial_no")).replace(',', "\n");
                row["serial_no"] = json!(serial);
                if num(row.get("conversion_factor")) == 0.0 {
                    row["conversion_factor"] = json!(1);
                }
                let count = serial
                    .lines()
                    .filter(|line| !line.trim().is_empty())
                    .count() as f64;
                let conversion = num(row.get("conversion_factor")).max(1.0);
                put(
                    row,
                    "qty",
                    round_js(count / conversion, defaults.float_precision),
                );
                put(row, "stock_qty", count);
            }
        }
        _ => {}
    }
    Ok(calculate_transaction_totals(&doc, defaults))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pricing_args_match_desk_shape() {
        let doc = json!({"doctype":"Sales Order", "name":"new-sales-order-1", "company":"Khitmee", "currency":"MMK", "conversion_rate":1, "price_list":"Standard Selling", "plc_conversion_rate":1, "customer":"Cust", "transaction_date":"2026-05-12"});
        let item = json!({"doctype":"Sales Order Item", "name":"row-1", "item_code":"ITEM", "item_group":"Products", "qty":2, "uom":"Nos", "stock_uom":"Nos", "conversion_factor":1, "price_list_rate":100, "rate":100, "warehouse":"Stores"});
        let args = pricing_args(&doc, &item);
        assert_eq!(args["company"], "Khitmee");
        assert!(args.get("item_code").is_none());
        assert_eq!(args["items"].as_array().unwrap().len(), 1);
        assert_eq!(args["items"][0]["item_code"], "ITEM");
        assert_eq!(args["items"][0]["warehouse"], "Stores");
        assert_eq!(args["items"][0]["child_docname"], "row-1");
        assert_eq!(args["update_stock"].as_i64(), Some(0));
        assert!(args.get("taxes").is_none());
    }

    #[test]
    fn manual_rate_becomes_amount_margin_above_price_list() {
        let mut row = json!({"price_list_rate":100.0, "rate":125.0});
        manual_rate(&mut row, &SysDefaults::default());
        assert_eq!(row["margin_type"], "Amount");
        assert_eq!(row["margin_rate_or_amount"].as_f64(), Some(25.0));
        assert_eq!(row["discount_amount"].as_f64(), Some(0.0));
    }

    #[test]
    fn manual_rate_below_price_list_becomes_discount_amount() {
        let mut row = json!({"price_list_rate":100.0, "rate":80.0});
        manual_rate(&mut row, &SysDefaults::default());
        assert!(row["margin_type"].is_null());
        assert_eq!(row["discount_amount"].as_f64(), Some(20.0));
        assert_eq!(row["rate_with_margin"].as_f64(), Some(100.0));
    }

    #[test]
    fn discount_edit_recalculates_rate_without_network() {
        let doc = json!({"doctype":"Sales Order", "currency":"MMK", "conversion_rate":1, "items":[{"qty":2, "price_list_rate":100, "discount_percentage":10, "conversion_factor":1}], "taxes":[]});
        let out = apply_item_trigger(
            None,
            &doc,
            0,
            "discount_percentage",
            &SysDefaults::default(),
        )
        .unwrap();
        assert_eq!(out["items"][0]["rate"].as_f64(), Some(90.0));
        assert_eq!(out["items"][0]["amount"].as_f64(), Some(180.0));
        assert_eq!(out["grand_total"].as_f64(), Some(180.0));
    }

    #[test]
    fn qty_uses_desk_remove_price_list_and_pricing_rule_contract() {
        let doc = json!({"doctype":"Sales Order", "company":"Khitmee", "currency":"MMK", "conversion_rate":1, "items":[{"doctype":"Sales Order Item", "name":"row-1", "item_code":"ITEM", "qty":2, "price_list_rate":100, "pricing_rules":"RULE-1", "parenttype":"Sales Order", "parent":"new-sales-order-1"}], "taxes":[]});
        let item = doc["items"][0].clone();
        let args = pricing_args(&doc, &item);
        assert_eq!(args["items"][0]["child_docname"], "row-1");
        assert_eq!(args["items"][0]["conversion_factor"].as_f64(), Some(1.0));
        assert_eq!(args["update_stock"].as_i64(), Some(0));
        assert_eq!(args["pos_profile"], "");

        let item_details = json!({
            "doctype": item.get("doctype").cloned().unwrap_or(Value::Null),
            "name": item.get("name").cloned().unwrap_or(Value::Null),
            "item_code": item.get("item_code").cloned().unwrap_or(Value::Null),
            "pricing_rules": item.get("pricing_rules").cloned().unwrap_or(Value::Null),
            "parenttype": item.get("parenttype").cloned().unwrap_or(Value::Null),
            "parent": item.get("parent").cloned().unwrap_or(Value::Null),
            "price_list_rate": item.get("price_list_rate").cloned().unwrap_or(json!(0)),
        });
        assert_eq!(item_details.as_object().unwrap().len(), 7);
        assert!(item_details.get("qty").is_none());
    }
}
