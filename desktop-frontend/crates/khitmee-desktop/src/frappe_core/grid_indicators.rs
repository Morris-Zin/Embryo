use serde_json::Value;

use super::list::{frappe_js_number, frappe_js_truthy};

type IndicatorColor = fn(&Value, &Value) -> Option<&'static str>;

struct GridIndicatorRule {
    doctype: &'static str,
    table: &'static str,
    field: &'static str,
    color: IndicatorColor,
}

const fn rule(
    doctype: &'static str,
    table: &'static str,
    field: &'static str,
    color: IndicatorColor,
) -> GridIndicatorRule {
    GridIndicatorRule { doctype, table, field, color }
}

const PRICING_RULE_DOCTYPES: &[&str] = &[
    "Delivery Note",
    "POS Invoice",
    "Purchase Invoice",
    "Purchase Order",
    "Purchase Receipt",
    "Quotation",
    "Sales Invoice",
    "Sales Order",
    "Supplier Quotation",
];

const RULES: &[GridIndicatorRule] = &[
    rule("Stock Entry", "items", "item_code", stock_entry_item),
    rule("Material Request", "items", "item_code", material_request_item),
    rule("Sales Order", "items", "item_code", sales_order_item),
    rule("Delivery Note", "items", "item_code", delivery_note_item),
    rule("Purchase Order", "items", "item_code", purchase_order_item),
    rule("Purchase Invoice", "items", "item_code", purchase_invoice_item),
    rule("Quotation", "items", "item_code", unit_price_item),
    rule("Request for Quotation", "items", "item_code", unit_price_item),
    rule("Supplier Quotation", "items", "item_code", unit_price_item),
    rule("Pick List", "locations", "item_code", pick_list_item),
    rule("Subcontracting Order", "items", "item_code", subcontracting_order_item),
];

// erpnext doctype scripts call frappe/form/form.js set_indicator_formatter.
pub(crate) fn grid_indicator_color(
    parent: &Value,
    table: &str,
    row: &Value,
    field: &str,
) -> Option<&'static str> {
    if table == "pricing_rules" && field == "pricing_rule" {
        let doctype = parent["doctype"].as_str().unwrap_or_default();
        if PRICING_RULE_DOCTYPES.contains(&doctype) && indicator_value(row, field) {
            return pricing_rule(row);
        }
        return None;
    }
    let rule = RULES.iter().find(|rule| {
        rule.doctype == parent["doctype"].as_str().unwrap_or_default()
            && rule.table == table
            && rule.field == field
    })?;
    if !indicator_value(row, field) {
        return None;
    }
    (rule.color)(parent, row)
}

fn indicator_value(row: &Value, field: &str) -> bool {
    row.get(field).is_some_and(frappe_js_truthy)
}

fn truthy(value: Option<&Value>) -> bool {
    value.is_some_and(frappe_js_truthy)
}

fn number(value: Option<&Value>) -> f64 {
    value.map(frappe_js_number).unwrap_or(f64::NAN)
}

fn stock_entry_item(_: &Value, row: &Value) -> Option<&'static str> {
    if !truthy(row.get("s_warehouse")) {
        Some("blue")
    } else if number(row.get("qty")) <= number(row.get("actual_qty")) {
        Some("green")
    } else {
        Some("orange")
    }
}

fn material_request_item(_: &Value, row: &Value) -> Option<&'static str> {
    Some(if number(row.get("stock_qty")) <= number(row.get("ordered_qty")) { "green" } else { "orange" })
}

fn sales_order_item(parent: &Value, row: &Value) -> Option<&'static str> {
    if !truthy(row.get("qty")) && truthy(parent.get("has_unit_price_items")) {
        Some("yellow")
    } else if number(row.get("stock_qty")) - number(row.get("delivered_qty")) <= number(row.get("actual_qty")) {
        Some("green")
    } else {
        Some("orange")
    }
}

fn delivery_note_item(_: &Value, row: &Value) -> Option<&'static str> {
    Some(if number(row.get("docstatus")) == 1.0 || number(row.get("qty")) <= number(row.get("actual_qty")) {
        "green"
    } else {
        "orange"
    })
}

fn purchase_order_item(parent: &Value, row: &Value) -> Option<&'static str> {
    if !truthy(row.get("qty")) && truthy(parent.get("has_unit_price_items")) {
        Some("yellow")
    } else if number(row.get("qty")) <= number(row.get("received_qty")) {
        Some("green")
    } else {
        Some("orange")
    }
}

fn purchase_invoice_item(parent: &Value, row: &Value) -> Option<&'static str> {
    if !truthy(parent.get("update_stock")) {
        return None;
    }
    Some(if number(row.get("qty")) <= number(row.get("received_qty")) { "green" } else { "orange" })
}

fn unit_price_item(parent: &Value, row: &Value) -> Option<&'static str> {
    if !truthy(row.get("qty")) && truthy(parent.get("has_unit_price_items")) {
        Some("yellow")
    } else {
        None
    }
}

fn pick_list_item(_: &Value, row: &Value) -> Option<&'static str> {
    let zero = matches!(row.get("stock_qty"), Some(Value::Number(number)) if number.as_f64() == Some(0.0));
    Some(if zero { "red" } else { "green" })
}

fn subcontracting_order_item(_: &Value, row: &Value) -> Option<&'static str> {
    Some(if number(row.get("qty")) <= number(row.get("received_qty")) { "green" } else { "orange" })
}

fn pricing_rule(row: &Value) -> Option<&'static str> {
    Some(if truthy(row.get("rule_applied")) { "green" } else { "red" })
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::grid_indicator_color;

    fn color(parent: &Value, table: &str, row: &Value, field: &str) -> Option<&'static str> {
        grid_indicator_color(parent, table, row, field)
    }

    #[test]
    fn formatter_is_scoped_to_doctype_table_field_and_present_value() {
        let parent = json!({"doctype": "Stock Entry"});
        let row = json!({"item_code": "SKU"});
        assert_eq!(color(&parent, "items", &row, "item_code"), Some("blue"));
        assert_eq!(color(&parent, "additional_costs", &row, "item_code"), None);
        assert_eq!(color(&json!({"doctype": "Material Request"}), "items", &row, "item_code"), Some("orange"));
        assert_eq!(color(&parent, "items", &json!({"item_code": ""}), "item_code"), None);
    }

    #[test]
    fn stock_entry_item_indicator_matches_desk() {
        let parent = json!({"doctype": "Stock Entry"});
        let cases = [
            (json!({"item_code": "SKU"}), "blue"),
            (json!({"item_code": "SKU", "s_warehouse": "Stores", "qty": 2, "actual_qty": 2}), "green"),
            (json!({"item_code": "SKU", "s_warehouse": "Stores", "qty": 3, "actual_qty": 2}), "orange"),
        ];
        for (row, expected) in cases {
            assert_eq!(color(&parent, "items", &row, "item_code"), Some(expected));
        }
    }

    #[test]
    fn material_request_item_indicator_matches_desk() {
        let parent = json!({"doctype": "Material Request"});
        let cases = [
            (json!({"item_code": "SKU", "stock_qty": 4, "ordered_qty": 4}), "green"),
            (json!({"item_code": "SKU", "stock_qty": 5, "ordered_qty": 4}), "orange"),
        ];
        for (row, expected) in cases {
            assert_eq!(color(&parent, "items", &row, "item_code"), Some(expected));
        }
    }

    #[test]
    fn sales_order_item_indicator_matches_desk() {
        let parent = json!({"doctype": "Sales Order", "has_unit_price_items": 1});
        let cases = [
            (json!({"item_code": "SKU", "qty": 0}), "yellow"),
            (json!({"item_code": "SKU", "qty": 2, "stock_qty": 4, "delivered_qty": 2, "actual_qty": 2}), "green"),
            (json!({"item_code": "SKU", "qty": 2, "stock_qty": 5, "delivered_qty": 2, "actual_qty": 2}), "orange"),
        ];
        for (row, expected) in cases {
            assert_eq!(color(&parent, "items", &row, "item_code"), Some(expected));
        }
    }

    #[test]
    fn delivery_note_item_indicator_matches_desk() {
        let parent = json!({"doctype": "Delivery Note"});
        let cases = [
            (json!({"item_code": "SKU", "docstatus": 1, "qty": 5, "actual_qty": 0}), "green"),
            (json!({"item_code": "SKU", "docstatus": 0, "qty": 2, "actual_qty": 2}), "green"),
            (json!({"item_code": "SKU", "docstatus": 0, "qty": 3, "actual_qty": 2}), "orange"),
        ];
        for (row, expected) in cases {
            assert_eq!(color(&parent, "items", &row, "item_code"), Some(expected));
        }
    }

    #[test]
    fn purchase_order_item_indicator_matches_desk() {
        let parent = json!({"doctype": "Purchase Order", "has_unit_price_items": 1});
        let cases = [
            (json!({"item_code": "SKU", "qty": 0}), "yellow"),
            (json!({"item_code": "SKU", "qty": 2, "received_qty": 2}), "green"),
            (json!({"item_code": "SKU", "qty": 3, "received_qty": 2}), "orange"),
        ];
        for (row, expected) in cases {
            assert_eq!(color(&parent, "items", &row, "item_code"), Some(expected));
        }
    }

    #[test]
    fn purchase_invoice_item_indicator_requires_update_stock() {
        let row = json!({"item_code": "SKU", "qty": 2, "received_qty": 2});
        assert_eq!(color(&json!({"doctype": "Purchase Invoice", "update_stock": 0}), "items", &row, "item_code"), None);
        assert_eq!(color(&json!({"doctype": "Purchase Invoice", "update_stock": 1}), "items", &row, "item_code"), Some("green"));
        let short = json!({"item_code": "SKU", "qty": 3, "received_qty": 2});
        assert_eq!(color(&json!({"doctype": "Purchase Invoice", "update_stock": 1}), "items", &short, "item_code"), Some("orange"));
    }

    #[test]
    fn quotation_unit_price_item_indicators_match_desk() {
        let row = json!({"item_code": "SKU", "qty": 0});
        for doctype in ["Quotation", "Request for Quotation", "Supplier Quotation"] {
            assert_eq!(color(&json!({"doctype": doctype, "has_unit_price_items": 1}), "items", &row, "item_code"), Some("yellow"));
            assert_eq!(color(&json!({"doctype": doctype, "has_unit_price_items": 0}), "items", &row, "item_code"), None);
        }
    }

    #[test]
    fn pick_list_item_indicator_matches_desk() {
        let parent = json!({"doctype": "Pick List"});
        assert_eq!(color(&parent, "locations", &json!({"item_code": "SKU", "stock_qty": 0}), "item_code"), Some("red"));
        assert_eq!(color(&parent, "locations", &json!({"item_code": "SKU", "stock_qty": 2}), "item_code"), Some("green"));
    }

    #[test]
    fn subcontracting_order_item_indicator_matches_desk() {
        let parent = json!({"doctype": "Subcontracting Order"});
        assert_eq!(color(&parent, "items", &json!({"item_code": "SKU", "qty": 2, "received_qty": 2}), "item_code"), Some("green"));
        assert_eq!(color(&parent, "items", &json!({"item_code": "SKU", "qty": 3, "received_qty": 2}), "item_code"), Some("orange"));
    }

    #[test]
    fn pricing_rule_indicator_applies_to_transaction_pricing_tables() {
        let applied = json!({"pricing_rule": "PROMO", "rule_applied": 1});
        assert_eq!(color(&json!({"doctype": "Sales Invoice"}), "pricing_rules", &applied, "pricing_rule"), Some("green"));
        let unapplied = json!({"pricing_rule": "PROMO", "rule_applied": 0});
        assert_eq!(color(&json!({"doctype": "Purchase Receipt"}), "pricing_rules", &unapplied, "pricing_rule"), Some("red"));
        assert_eq!(color(&json!({"doctype": "Stock Entry"}), "pricing_rules", &applied, "pricing_rule"), None);
        let empty = json!({"pricing_rule": "", "rule_applied": 1});
        assert_eq!(color(&json!({"doctype": "Sales Invoice"}), "pricing_rules", &empty, "pricing_rule"), None);
    }
}
