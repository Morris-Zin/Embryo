use chrono::{DateTime, Utc};
use khitmee_erp::{views::retry_when_busy, write_path::value_is_truthy, ErpClient};
use serde_json::{json, Value};

const SELLING: &[&str] = &["Delivery Note", "Sales Invoice", "Sales Order", "Quotation"];
const BUYING: &[&str] = &[
    "Purchase Invoice",
    "Purchase Order",
    "Purchase Receipt",
    "Supplier Quotation",
];

pub(super) fn supported(doctype: &str) -> bool {
    SELLING.contains(&doctype)
        || BUYING.contains(&doctype)
        || matches!(doctype, "Stock Entry" | "Payment Entry")
}

fn string(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.is_empty())
}

fn single_string(value: &Value) -> Option<&str> {
    match value.as_array().map(Vec::as_slice) {
        Some([one]) => string(one),
        _ => string(value),
    }
}

pub(super) fn user_default(value: &Value) -> Option<&str> {
    string(
        value
            .as_array()
            .and_then(|values| values.first())
            .unwrap_or(value),
    )
}

// Desk's erpnext.utils.get_party_details sends the user's default price list, not the
// document's, then sets every returned field. Picking a party therefore replaces an
// earlier price-list pick with the party's default (else the user default), as on web.
fn party_price_list<'a>(boot: &'a Value, field: &str) -> Option<&'a str> {
    user_default(&boot["user"]["defaults"][field])
}

pub(super) fn company_doc<'a>(boot: &'a Value, name: &str) -> Option<&'a Value> {
    boot["docs"]
        .as_array()?
        .iter()
        .find(|doc| doc["doctype"] == ":Company" && doc["name"] == name)
}

fn rpc(client: &ErpClient, method: &str, args: Value) -> Result<Value, String> {
    retry_when_busy(|| client.post_method(method, &args))
        .map_err(|error| khitmee_erp::friendly_message(error.as_ref()))
}

pub(super) fn new_document_clock() -> DateTime<Utc> {
    if std::env::var("SLINT_BACKEND").is_ok_and(|backend| backend.starts_with("headless-"))
        && std::env::var_os("SLINT_MCP_PORT").is_some()
    {
        if let Some(stamp) = std::env::var("KHITMEE_TAPE_TRANSACTION_CLOCK")
            .ok()
            .and_then(|clock| DateTime::parse_from_rfc3339(&clock).ok())
        {
            return stamp.with_timezone(&Utc);
        }
    }
    std::time::SystemTime::now().into()
}

pub(super) fn initialize(
    client: &ErpClient,
    meta: &Value,
    boot: &Value,
    route_defaults: Option<&Value>,
    doc: &mut Value,
) -> Result<(), String> {
    initialize_fields(meta, boot, route_defaults, doc);
    apply_trigger(client, boot, doc, "company", None)
}

pub(super) fn initialize_fields(meta: &Value, boot: &Value, route_defaults: Option<&Value>, doc: &mut Value) {
    let doctype = doc["doctype"].as_str().unwrap_or_default().to_owned();
    let user = &boot["user"];
    let defaults = &user["defaults"];
    let now = new_document_clock();
    let timezone = |key: &str| {
        boot["time_zone"][key]
            .as_str()
            .and_then(|zone| zone.parse::<chrono_tz::Tz>().ok())
    };
    let system_zone = timezone("system").unwrap_or(chrono_tz::UTC);
    let system_now = now.with_timezone(&system_zone);
    let user_now = now.with_timezone(&timezone("user").unwrap_or(system_zone));
    if let Some(owner) = string(&user["name"]) {
        doc["owner"] = json!(owner);
    }
    for field in super::boot::frappe_fields(meta) {
        let key = field["fieldname"].as_str().unwrap_or_default();
        let kind = field["fieldtype"].as_str().unwrap_or_default();
        let options = field["options"].as_str().unwrap_or_default();
        let default = string(&field["default"]);
        if key.is_empty() || value_is_truthy(field.get("no_default")) {
            continue;
        }
        let value = match (kind, default) {
            (_, Some("Today")) => Some(json!(user_now.format("%Y-%m-%d").to_string())),
            ("Time", None) => Some(json!(system_now.format("%H:%M:%S").to_string())),
            ("Time", Some(value)) if value.eq_ignore_ascii_case("now") => {
                Some(json!(system_now.format("%H:%M:%S").to_string()))
            }
            ("Datetime", Some(value)) if value.eq_ignore_ascii_case("now") => {
                Some(json!(system_now.format("%Y-%m-%d %H:%M:%S").to_string()))
            }
            ("Select", None) if !matches!(options, "" | "[Select]" | "Loading...") => {
                Some(json!(options
                    .split('\n')
                    .next()
                    .unwrap_or_default()
                    .trim_end_matches('\r')))
            }
            ("Link", None) if options != "User" && !value_is_truthy(field.get("read_only")) => {
                let permitted = user["user_permissions"][options]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|entry| {
                        string(&entry["applicable_for"]).is_none_or(|target| target == doctype)
                    })
                    .collect::<Vec<_>>();
                let permission_default = permitted
                    .iter()
                    .find(|entry| value_is_truthy(entry.get("is_default")))
                    .or_else(|| (permitted.len() == 1).then(|| &permitted[0]))
                    .and_then(|entry| string(&entry["doc"]));
                let ignore_permissions = value_is_truthy(field.get("ignore_user_permissions"));
                permission_default
                    .filter(|_| !ignore_permissions)
                    .or_else(|| single_string(&defaults[options]).filter(|_| !ignore_permissions))
                    .or_else(|| user_default(&defaults[key]))
                    .or_else(|| {
                        string(&user["last_selected_values"][options])
                            .filter(|_| value_is_truthy(field.get("remember_last_selected_value")))
                    })
                    .filter(|value| {
                        ignore_permissions
                            || permitted.is_empty()
                            || permitted.iter().any(|entry| entry["doc"] == *value)
                    })
                    .map(|value| json!(value))
            }
            (_, Some("__user" | "User" | "user")) => string(&user["name"]).map(|name| json!(name)),
            (_, Some("user_fullname")) => string(&user["full_name"]).map(|name| json!(name)),
            (_, Some(value)) if value.starts_with(':') => Some(Value::Null),
            _ => None,
        };
        if let Some(value) = value {
            doc[key] = value;
        }
    }
    if let (Some(fields), Some(overrides)) = (
        doc.as_object_mut(),
        route_defaults.and_then(Value::as_object),
    ) {
        fields.extend(overrides.clone());
    }
    if string(&doc["company"]).is_none() {
        let companies = boot["docs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|doc| doc["doctype"] == ":Company")
            .collect::<Vec<_>>();
        if let [company] = companies.as_slice() {
            doc["company"] = company["name"].clone();
        }
    }
    if let Some(company) = string(&doc["company"]).and_then(|name| company_doc(boot, name)) {
        for field in super::boot::frappe_fields(meta).iter().filter(|field| {
            field["default"] == ":Company" && !value_is_truthy(field.get("no_default"))
        }) {
            if let Some((key, value)) = string(&field["fieldname"])
                .and_then(|key| company.get(key).map(|value| (key, value)))
            {
                doc[key] = value.clone();
            }
        }
    }
    if SELLING.contains(&doctype.as_str()) || BUYING.contains(&doctype.as_str()) {
        let list = if SELLING.contains(&doctype.as_str()) {
            "selling_price_list"
        } else {
            "buying_price_list"
        };
        if string(&doc[list]).is_none() {
            doc[list] = user_default(&defaults[list]).map_or(Value::Null, |list| json!(list));
        }
        if let Some(currency) = user_default(&defaults["currency"]) {
            for field in ["currency", "price_list_currency"] {
                if string(&doc[field]).is_none() {
                    doc[field] = json!(currency);
                }
            }
        }
        if string(&doc["status"]).is_none() {
            doc["status"] = json!("Draft");
        }
    }
}

pub(crate) fn triggers(doc: &Value, field: &str) -> bool {
    let doctype = doc["doctype"].as_str().unwrap_or_default();
    match doctype {
        "Payment Entry" => matches!(field, "payment_type" | "party" | "company"),
        "Stock Entry" => field == "company",
        _ => {
            (SELLING.contains(&doctype) || BUYING.contains(&doctype))
                && matches!(
                    field,
                    "company"
                        | "customer"
                        | "supplier"
                        | "party_name"
                        | "currency"
                        | "selling_price_list"
                        | "buying_price_list"
                )
        }
    }
}

pub(super) fn contact_trigger(doc: &Value, field: &str) -> bool {
    let doctype = doc["doctype"].as_str().unwrap_or_default();
    field == "contact_person"
        && (SELLING.contains(&doctype) || BUYING.contains(&doctype) || doctype == "Payment Entry")
}

fn refresh_contact(client: &ErpClient, doc: &mut Value) -> Result<(), String> {
    const DETAILS: &[&str] = &[
        "contact_display", "contact_email", "contact_mobile", "contact_phone",
        "contact_designation", "contact_department",
    ];
    if doc["doctype"] == "Payment Entry" {
        doc["contact_email"] = json!("");
    }
    if let Some(contact) = string(&doc["contact_person"]) {
        let details = rpc(client, "frappe.contacts.doctype.contact.contact.get_contact_details",
            json!({"contact": contact}))?;
        for &field in DETAILS {
            if let Some(value) = details.get(field) {
                doc[field] = value.clone();
            }
        }
    } else {
        for &field in DETAILS {
            doc[field] = json!("");
        }
    }
    Ok(())
}

pub(crate) fn apply_trigger(
    client: &ErpClient,
    boot: &Value,
    doc: &mut Value,
    field: &str,
    item_tax_settings: Option<&super::transaction_totals::TransactionSettings<'_>>,
) -> Result<(), String> {
    if contact_trigger(doc, field) {
        return refresh_contact(client, doc);
    }
    let doctype = doc["doctype"].as_str().unwrap_or_default().to_owned();
    if doctype == "Payment Entry" {
        return payment_defaults(client, boot, doc);
    }
    let Some(company) = string(&doc["company"]).map(str::to_owned) else {
        return Ok(());
    };
    let company_defaults = company_doc(boot, &company).unwrap_or(&Value::Null);
    if field == "company" {
        if let Some(letter_head) = string(&company_defaults["default_letter_head"]) {
            doc["letter_head"] = json!(letter_head);
        }
    }
    if doctype == "Stock Entry" {
        return Ok(());
    }
    let selling = SELLING.contains(&doctype.as_str());
    let list = if selling {
        "selling_price_list"
    } else {
        "buying_price_list"
    };
    let (party_field, party_type) = match doctype.as_str() {
        "Quotation" => (
            "party_name",
            doc["quotation_to"].as_str().unwrap_or("Customer"),
        ),
        _ if selling => ("customer", "Customer"),
        _ => ("supplier", "Supplier"),
    };
    let party_type = party_type.to_owned();
    let party = string(&doc[party_field]).map(str::to_owned);
    let company_currency = string(&company_defaults["default_currency"])
        .map(str::to_owned)
        .or_else(|| client.company_currency(&company))
        .ok_or_else(|| format!("Could not determine the currency for {company}."))?;
    let date = string(&doc["transaction_date"])
        .or_else(|| string(&doc["posting_date"]))
        .map(str::to_owned);
    if field == "company" {
        doc["currency"] = json!(company_currency);
        if let Some(settings) = item_tax_settings {
            super::transaction_triggers::refresh_company_shipping_address(client, doc, settings)?;
            super::transaction_triggers::update_document_item_tax_map(client, doc, settings)?;
        }
        let terms = if selling {
            "default_selling_terms"
        } else {
            "default_buying_terms"
        };
        if string(&doc["tc_name"]).is_none() && string(&company_defaults[terms]).is_some() {
            doc["tc_name"] = company_defaults[terms].clone();
        }
        let tax_template = if selling {
            "Sales Taxes and Charges Template"
        } else {
            "Purchase Taxes and Charges Template"
        };
        let taxes = rpc(
            client,
            "erpnext.controllers.accounts_controller.get_default_taxes_and_charges",
            json!({
                "master_doctype": tax_template, "tax_template": doc["taxes_and_charges"], "company": company,
            }),
        )?;
        for key in ["taxes_and_charges", "taxes"] {
            if let Some(value) = taxes.get(key) {
                doc[key] = value.clone();
            }
        }
        if doctype == "Purchase Invoice" && party.is_none() && string(&doc["credit_to"]).is_none() {
            let account = rpc(
                client,
                "erpnext.accounts.party.get_party_account",
                json!({
                    "company": company, "party_type": "Supplier",
                }),
            )?;
            if account.is_string() {
                doc["credit_to"] = account;
            }
        }
    }
    if matches!(field, "company" | "customer" | "supplier" | "party_name") {
        if let Some(party) = party {
            let details = rpc(
                client,
                "erpnext.accounts.party.get_party_details",
                json!({
                    "party": party, "party_type": party_type, "company": company,
                    "posting_date": date, "bill_date": doc["bill_date"],
                    "price_list": party_price_list(boot, list),
                    "currency": doc["currency"],
                    "fetch_payment_terms_template": !value_is_truthy(doc.get("ignore_default_payment_terms_template")),
                    "company_address": if selling { &doc["company_address"] } else { &doc["billing_address"] },
                    "shipping_address": doc["shipping_address"], "dispatch_address": doc["dispatch_address"],
                    "doctype": doctype,
                }),
            )?;
            if let Some(details) = details.as_object() {
                for (key, value) in details {
                    if key != party_field {
                        doc[key] = value.clone();
                    }
                }
            }
            let internal = if selling {
                "is_internal_customer"
            } else {
                "is_internal_supplier"
            };
            if value_is_truthy(doc.get(internal)) && doc["represents_company"] == company {
                let warehouse = rpc(
                    client,
                    "frappe.client.get_value",
                    json!({
                        "doctype": "Company", "filters": company, "fieldname": "default_in_transit_warehouse",
                    }),
                )?;
                let target = match doctype.as_str() {
                    "Delivery Note" => Some("set_target_warehouse"),
                    "Purchase Receipt" => Some("set_from_warehouse"),
                    "Sales Invoice" if value_is_truthy(doc.get("update_stock")) => {
                        Some("set_target_warehouse")
                    }
                    "Purchase Invoice" if value_is_truthy(doc.get("update_stock")) => {
                        Some("set_from_warehouse")
                    }
                    _ => None,
                };
                if let Some(target) = target {
                    doc[target] = warehouse["default_in_transit_warehouse"].clone();
                }
            }
        }
    }
    if let Some(currency) = string(&doc["currency"]) {
        doc["conversion_rate"] = if currency == company_currency {
            json!(1)
        } else if let Some(date) = &date {
            rpc(
                client,
                "erpnext.setup.utils.get_exchange_rate",
                json!({
                    "transaction_date": date, "from_currency": currency, "to_currency": company_currency,
                    "args": if selling { "for_selling" } else { "for_buying" },
                }),
            )?
        } else {
            Value::Null
        };
    } else {
        doc["conversion_rate"] = Value::Null;
    }
    if let Some(price_list) = string(&doc[list]) {
        let result = rpc(
            client,
            "erpnext.stock.get_item_details.apply_price_list",
            json!({
                "ctx": {
                    "doctype": doctype, "name": doc["name"], "company": company, "transaction_date": date,
                    "currency": doc["currency"], "conversion_rate": doc["conversion_rate"], "price_list": price_list,
                    "customer": doc["customer"], "supplier": doc["supplier"], "items": [],
                },
                "doc": doc,
            }),
        )?;
        doc["price_list_currency"] = result["parent"]["price_list_currency"].clone();
        doc["plc_conversion_rate"] = result["parent"]["plc_conversion_rate"].clone();
    } else {
        doc["price_list_currency"] = Value::Null;
        doc["plc_conversion_rate"] = Value::Null;
    }
    if field == "company" {
        if let Some(settings) = item_tax_settings {
            super::transaction_triggers::restore_item_template_taxes(doc, settings);
            if doc["items"].as_array().is_some_and(|items| !items.is_empty()) {
                *doc = super::transaction_totals::calculate_transaction_totals(doc, settings)?;
            }
        }
    }
    Ok(())
}

fn payment_defaults(client: &ErpClient, boot: &Value, doc: &mut Value) -> Result<(), String> {
    if doc["payment_type"] == "Internal Transfer" {
        for key in [
            "party",
            "party_type",
            "party_name",
            "paid_from",
            "paid_to",
            "paid_from_account_currency",
            "paid_to_account_currency",
        ] {
            doc[key] = Value::Null;
        }
        doc["references"] = json!([]);
        doc["total_allocated_amount"] = json!(0);
        return Ok(());
    }
    let (party_type, account, account_currency, rate) = match doc["payment_type"].as_str() {
        Some("Receive") => (
            "Customer",
            "paid_from",
            "paid_from_account_currency",
            "source_exchange_rate",
        ),
        Some("Pay") => (
            "Supplier",
            "paid_to",
            "paid_to_account_currency",
            "target_exchange_rate",
        ),
        _ => return Ok(()),
    };
    let Some(party) = string(&doc["party"]) else {
        doc["party_type"] = json!(party_type);
        return Ok(());
    };
    let (Some(company), Some(date), Some(party_type)) = (
        string(&doc["company"]),
        string(&doc["posting_date"]),
        string(&doc["party_type"]),
    ) else {
        return Ok(());
    };
    let details = rpc(
        client,
        "erpnext.accounts.doctype.payment_entry.payment_entry.get_party_details",
        json!({
            "company": company, "party_type": party_type, "party": party, "date": date,
            "cost_center": doc["cost_center"],
        }),
    )?;
    let company_currency = company_doc(boot, company)
        .and_then(|doc| string(&doc["default_currency"]))
        .map(str::to_owned)
        .or_else(|| client.company_currency(company));
    let exchange_rate = match (string(&details["party_account_currency"]), company_currency) {
        (Some(currency), Some(company_currency)) if currency == company_currency => json!(1),
        (Some(currency), Some(company_currency)) => rpc(
            client,
            "erpnext.setup.utils.get_exchange_rate",
            json!({
                "from_currency": currency, "to_currency": company_currency, "transaction_date": date,
            }),
        )?,
        _ => Value::Null,
    };
    doc[account] = details["party_account"].clone();
    doc[account_currency] = details["party_account_currency"].clone();
    doc[rate] = exchange_rate;
    for key in ["party_name", "party_bank_account", "bank_account"] {
        if string(&details[key]).is_some() {
            doc[key] = details[key].clone();
        }
    }
    doc["references"] = json!([]);
    doc["tax_withholding_entries"] = json!([]);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn party_details_send_the_user_default_price_list_like_desk() {
        let boot = json!({"user": {"defaults": {
            "selling_price_list": "Standard Selling",
            "buying_price_list": ["Standard Buying"]
        }}});

        assert_eq!(party_price_list(&boot, "selling_price_list"), Some("Standard Selling"));
        assert_eq!(party_price_list(&boot, "buying_price_list"), Some("Standard Buying"));
        assert_eq!(party_price_list(&json!({}), "selling_price_list"), None);
    }
}
