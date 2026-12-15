use super::*;
use chrono::Utc;
use khitmee_erp::{ErpClient, ErpResult};

const ENTRY: &[&str] = &["Stock Entry"];
const MATERIAL: &[&str] = &["Material Request"];
const RECONCILIATION: &[&str] = &["Stock Reconciliation"];
const ITEM_PRICE: &[&str] = &["Item Price"];
const PRICING: &[&str] = &["Pricing Rule"];
const BATCH_QUERY: &str = "erpnext.controllers.queries.get_batch_no";
const UOM_QUERY: &str = "erpnext.controllers.queries.get_item_uom_query";
const TRANSACTIONS: &[&str] = &[
    "Quotation", "Sales Order", "Delivery Note", "Sales Invoice", "POS Invoice",
    "Request for Quotation", "Supplier Quotation", "Purchase Order", "Purchase Receipt",
    "Purchase Invoice", "Material Request",
];

pub(super) const RULES: &[Rule] = &[
    rule(TRANSACTIONS, "items", "uom", |c| custom(UOM_QUERY, json!({"item_code":c.row["item_code"]}))),
    rule(TRANSACTIONS, "items", "batch_no", transaction_batch),
    rule(SELLING, "packed_items", "batch_no", transaction_batch),
    rule(TRANSACTIONS, "items", "serial_and_batch_bundle", serial_bundle),
    rule(&["Quotation"], "packed_items", "serial_and_batch_bundle", serial_bundle),
    rule(ITEM_PRICE, "", "item_code", |_| filtered(json!({"has_variants":0}))),
    rule(ITEM_PRICE, "", "batch_no", |c| filtered(json!({"item":c.doc["item_code"]}))),
    rule(ITEM_PRICE, "", "price_list", |_| filtered(json!({}))),
    rule(PRICING, "", "for_price_list", |c| filtered(json!({
        "selling":c.doc["selling"],"buying":c.doc["buying"],"currency":c.doc["currency"],
    }))),
    rule(PRICING, "items", "uom", pricing_uom),
    rule(PRICING, "item_groups", "uom", pricing_uom),
    rule(PRICING, "brands", "uom", pricing_uom),
    rule(MATERIAL, "items", "item_code", material_item),
    rule(MATERIAL, "items", "bom_no", |c| filtered(json!({"item":c.row["item_code"]}))),
    rule(MATERIAL, "items", "warehouse", company_leaf),
    rule(MATERIAL, "items", "from_warehouse", company_leaf),
    rule(MATERIAL, "", "set_warehouse", company_leaf),
    rule(MATERIAL, "", "set_from_warehouse", company_leaf),
    rule(MATERIAL, "", "buying_price_list", |_| filtered(json!({"buying":1,"enabled":1}))),
    rule(&["Stock Entry", "Stock Reconciliation"], "items", "item_code", |c| {
        custom(ITEM_QUERY, json!({"is_stock_item":1,"company":c.doc["company"]}))
    }),
    rule(ENTRY, "items", "uom", |c| match nonempty(&c.row["item_code"]) {
        Some(item) => custom(UOM_QUERY, json!({"item_code":item})),
        None => filtered(Value::Null),
    }),
    rule(ENTRY, "items", "batch_no", stock_batch),
    rule(&["Stock Entry", "Stock Reconciliation"], "items", "serial_and_batch_bundle", serial_bundle),
    rule(ENTRY, "", "to_warehouse", target_warehouse),
    rule(ENTRY, "items", "t_warehouse", target_warehouse),
    rule(ENTRY, "", "bom_no", |_| filtered(json!({"docstatus":1,"is_active":1}))),
    rule(ENTRY, "items", "expense_account", perpetual_account),
    rule(ENTRY, "additional_costs", "expense_account", |c| filtered(json!({
        "company": c.doc["company"], "account_type": ["in", ["Tax", "Chargeable", "Income Account",
            "Expenses Included In Valuation", "Expenses Included In Asset Valuation", "Expense Account",
            "Direct Expense", "Indirect Expense", "Stock Received But Not Billed"]],
    }))),
    rule(RECONCILIATION, "", "expense_account", perpetual_account),
    rule(RECONCILIATION, "items", "batch_no", |c| filtered(json!({"item":c.row["item_code"]}))),
    rule(ENTRY, "", "project", stock_project),
    rule(ENTRY, "items", "project", stock_project),
    rule(ENTRY, "", "work_order", |c| custom(
        "erpnext.stock.doctype.stock_entry.stock_entry.get_pending_work_orders", json!({"company":c.doc["company"]}),
    )),
    rule(ENTRY, "", "outgoing_stock_entry", |_| filtered(json!([
        ["Stock Entry","docstatus","=",1],["Stock Entry","per_transferred","<","100"],
    ]))),
    rule(ENTRY, "", "source_stock_entry", |c| filtered(json!({
        "purpose":"Manufacture","docstatus":1,"work_order":nonempty(&c.doc["work_order"]),
    }))),
    rule(ENTRY, "", "source_warehouse_address", |c| warehouse_address(&c.doc["from_warehouse"])),
    rule(ENTRY, "", "target_warehouse_address", |c| warehouse_address(&c.doc["to_warehouse"])),
    rule(ENTRY, "", "purchase_order", |c| filtered(json!({
        "docstatus":1,"is_old_subcontracting_flow":1,"company":c.doc["company"],
    }))),
    rule(ENTRY, "", "subcontracting_order", |c| filtered(json!({
        "docstatus":1,"company":c.doc["company"],"status":["not in",["Completed","Closed"]],
    }))),
    rule(ENTRY, "", "stock_entry_type", |c| {
        let operator = if nonempty(&c.doc["subcontracting_inward_order"]).is_some() { "in" } else { "not in" };
        filtered(json!({"purpose":[operator,["Receive from Customer","Return Raw Material to Customer",
            "Subcontracting Delivery","Subcontracting Return"]]}))
    }),
    rule(ENTRY, "items", "against_fg", |c| {
        if c.doc["purpose"] != "Receive from Customer" {
            return filtered(Value::Null);
        }
        custom("erpnext.controllers.subcontracting_inward_controller.get_fg_reference_names",
            json!({"parent":c.doc["subcontracting_inward_order"]}))
    }),
    rule(ENTRY, "items", "quality_inspection", |c| {
        if !value_is_truthy(c.doc.get("inspection_required")) {
            return filtered(Value::Null);
        }
        custom("erpnext.stock.doctype.quality_inspection.quality_inspection.quality_inspection_query",
            json!({"item_code":c.row["item_code"],"reference_name":c.doc["name"],"child_row_reference":c.row["name"]}))
    }),
    rule(&["Warehouse"], "", "parent_warehouse", |c| filtered(json!({"company":c.doc["company"],"is_group":1}))),
    rule(&["Warehouse"], "", "default_in_transit_warehouse", |c| {
        filtered(json!({"company":c.doc["company"],"is_group":0,"warehouse_type":"Transit"}))
    }),
    rule(&["Warehouse"], "", "account", |c| filtered(json!({"company":c.doc["company"],"is_group":0,"account_type":"Stock"}))),
    rule(&["Item"], "item_defaults", "default_warehouse", |c| filtered(json!({"company":c.row["company"],"is_group":0}))),
    rule(&["Item"], "reorder_levels", "warehouse_group", |c| custom(
        "erpnext.stock.doctype.warehouse.warehouse.get_warehouses_for_reorder", json!({"warehouse":c.row["warehouse"]}),
    )),
    rule(&["Item"], "reorder_levels", "warehouse", |c| {
        let mut filters = json!({"is_group":0});
        if nonempty(&c.row["parent_warehouse"]).is_some() {
            filters["parent_warehouse"] = c.row["warehouse_group"].clone();
        }
        filtered(filters)
    }),
];

fn date_or_now(c: &Context<'_>, field: &str, format: &str) -> String {
    if let Some(value) = nonempty(&c.doc[field]) {
        return value.to_owned();
    }
    let zone = nonempty(&c.boot["time_zone"]["user"])
        .or_else(|| nonempty(&c.boot["time_zone"]["system"]))
        .or_else(|| nonempty(&c.boot["sysdefaults"]["time_zone"]))
        .and_then(|zone| zone.parse().ok()).unwrap_or(chrono_tz::UTC);
    Utc::now().with_timezone(&zone).format(format).to_string()
}

fn transaction_batch(c: &Context<'_>) -> Query {
    let Some(item) = nonempty(&c.row["item_code"]) else {
        return Query::Blocked("Please enter Item Code to get batch no");
    };
    let doctype = string(&c.doc["doctype"]);
    if doctype == "Purchase Receipt" || doctype == "Purchase Invoice" && value_is_truthy(c.doc.get("update_stock")) {
        return filtered(json!({"item":item}));
    }
    let mut filters = json!({
        "item_code":item,"posting_date":date_or_now(c, "posting_date", "%Y-%m-%d"),
        "warehouse":nonempty(&c.row["warehouse"]),
    });
    if value_is_truthy(c.doc.get("is_return")) {
        filters["is_return"] = json!(1);
        if matches!(doctype, "Sales Invoice" | "Delivery Note") {
            filters["is_inward"] = json!(1);
        }
    }
    custom(BATCH_QUERY, filters)
}

fn stock_batch(c: &Context<'_>) -> Query {
    let Some(item) = nonempty(&c.row["item_code"]) else {
        return Query::Blocked("Please enter Item Code to get Batch Number");
    };
    let purpose = string(&c.doc["purpose"]);
    let source = nonempty(&c.row["s_warehouse"]);
    let target = nonempty(&c.row["t_warehouse"]);
    let mut filters = json!({
        "item_code":item,"posting_date":date_or_now(c,"posting_date","%Y-%m-%d"),
        "posting_time":date_or_now(c,"posting_time","%H:%M:%S"),
    });
    if purpose != "Material Receipt" {
        filters["warehouse"] = json!(source.or(target));
    }
    if source.is_none() && target.is_some() {
        filters["is_inward"] = json!(1);
    }
    if matches!(purpose, "Material Receipt" | "Material Transfer" | "Material Issue") {
        filters["include_expired_batches"] = json!(1);
    }
    custom(BATCH_QUERY, filters)
}

fn serial_bundle(c: &Context<'_>) -> Query {
    filtered(json!({
        "item_code":c.row["item_code"],"voucher_type":c.doc["doctype"],"voucher_no":["in",[c.doc["name"],""]],
        "is_cancelled":0,
    }))
}

fn pricing_uom(c: &Context<'_>) -> Query {
    let selector = string(&c.doc["apply_on"]).to_lowercase().replace(' ', "_");
    custom("erpnext.accounts.doctype.pricing_rule.pricing_rule.get_item_uoms",
        json!({"value":c.row[selector],"apply_on":c.doc["apply_on"]}))
}

fn material_item(c: &Context<'_>) -> Query {
    let mut filters = json!({"is_stock_item":1,"company":c.doc["company"]});
    match c.doc["material_request_type"].as_str() {
        Some("Customer Provided") => filters["customer"] = c.doc["customer"].clone(),
        Some("Purchase") => filters = json!({"is_purchase_item":1}),
        Some("Subcontracting") => filters = json!({"is_stock_item":1,"is_sub_contracted_item":1}),
        Some("Manufacture") => filters["include_item_in_manufacturing"] = json!(1),
        _ => {}
    }
    custom(ITEM_QUERY, filters)
}

fn target_warehouse(c: &Context<'_>) -> Query {
    let mut filters = json!({"is_group":0,"company":c.doc["company"]});
    if c.doc["purpose"] == "Material Transfer" && value_is_truthy(c.doc.get("add_to_transit")) {
        filters["warehouse_type"] = json!("Transit");
    }
    filtered(filters)
}

fn perpetual_account(c: &Context<'_>) -> Query {
    if value_is_truthy(c.company().get("enable_perpetual_inventory")) {
        company_leaf(c)
    } else {
        filtered(Value::Null)
    }
}

fn stock_project(c: &Context<'_>) -> Query {
    custom("erpnext.controllers.queries.get_project_name", json!({"company":c.doc["company"]}))
}

fn warehouse_address(warehouse: &Value) -> Query {
    custom("erpnext.controllers.queries.get_warehouse_address", json!({"warehouse":warehouse}))
}

pub(in super::super) enum Lookup {
    PriceList(String),
    SourceWarehouse(String),
}

impl Lookup {
    pub(super) fn for_form(form: &FormLink<'_>) -> Option<Self> {
        match (form.doctype, form.table, form.field) {
            ("Item Price", "", "price_list") => nonempty(&form.doc["item_code"])
                .map(|item| Self::PriceList(item.to_owned())),
            ("Stock Entry", "", "from_warehouse") | ("Stock Entry", "items", "s_warehouse") => {
                nonempty(&form.doc["company"]).map(|company| Self::SourceWarehouse(company.to_owned()))
            }
            _ => None,
        }
    }

    pub(in super::super) fn apply(&self, client: &ErpClient, request: &mut Value) -> ErpResult<()> {
        let data = match self {
            Self::PriceList(item) => item_sale_purchase_flags(client, item)?,
            Self::SourceWarehouse(company) => client.get_method("frappe.client.get_value", &[
                ("doctype", "Company"), ("filters", company), ("fieldname", "sample_retention_warehouse"),
            ])?,
        };
        self.apply_value(request, &data);
        Ok(())
    }

    fn apply_value(&self, request: &mut Value, data: &Value) {
        let filters = &mut request["filters"];
        match self {
            Self::PriceList(_) => {
                *filters = super::super::item_prices::filters_for_item(data);
            }
            Self::SourceWarehouse(_) => {
                if let Some(warehouse) = nonempty(&data["sample_retention_warehouse"]) {
                    filters.as_array_mut().unwrap().push(json!(["Warehouse","name","!=",warehouse]));
                }
            }
        }
    }
}

pub(in crate::frappe_core::integration) fn item_sale_purchase_flags(client: &ErpClient, item: &str) -> ErpResult<Value> {
    client.get_method("frappe.client.get_value", &[
        ("doctype", "Item"), ("filters", item),
        ("fieldname", r#"["is_sales_item","is_purchase_item"]"#),
    ])
}

#[cfg(test)]
mod tests {
    use super::super::tests::assert_query;
    use super::*;

    #[test]
    fn item_pricing_and_stock_requests_match_desk() {
        let boot = json!({"sysdefaults":{"link_field_results_limit":15},
            "docs":[{"doctype":":Company","name":"Co","enable_perpetual_inventory":1}]});
        let row = json!({"name":"Line","item_code":"SKU","item_group":"Drinks","brand":"Brand",
            "warehouse":"Shop","s_warehouse":"Shop","t_warehouse":"Transit","company":"Row Co"});
        let company_leaves = json!({"company":"Co","is_group":0});
        let warehouse = warehouse_filters(&json!({"company":"Co"}));
        let source = "erpnext.controllers.queries.get_warehouse_address";
        let project = "erpnext.controllers.queries.get_project_name";
        let pricing = "erpnext.accounts.doctype.pricing_rule.pricing_rule.get_item_uoms";
        let uom = Some(UOM_QUERY);
        let stock_item = json!({"company":"Co","is_stock_item":1});
        for (doctype, table, field, target, additions, method, filters) in [
            ("Sales Invoice","items","uom","UOM",json!({}),uom,json!({"item_code":"SKU"})),
            ("Sales Invoice","items","batch_no","Batch",json!({"is_return":1}),Some(BATCH_QUERY),json!({"item_code":"SKU","posting_date":"2026-12-08","warehouse":"Shop","is_inward":1,"is_return":1})),
            ("Delivery Note","packed_items","batch_no","Batch",json!({}),Some(BATCH_QUERY),json!({"item_code":"SKU","posting_date":"2026-12-08","warehouse":"Shop"})),
            ("Purchase Receipt","items","batch_no","Batch",json!({}),None,json!({"item":"SKU"})),
            ("Purchase Invoice","items","batch_no","Batch",json!({"update_stock":1}),None,json!({"item":"SKU"})),
            ("Sales Invoice","items","serial_and_batch_bundle","Serial and Batch Bundle",json!({}),None,json!({"item_code":"SKU","voucher_type":"Sales Invoice","voucher_no":["in",["Doc",""]],"is_cancelled":0})),
            ("Quotation","packed_items","serial_and_batch_bundle","Serial and Batch Bundle",json!({}),None,json!({"item_code":"SKU","voucher_type":"Quotation","voucher_no":["in",["Doc",""]],"is_cancelled":0})),
            ("Item Price","","item_code","Item",json!({}),None,json!({"has_variants":0})),
            ("Item Price","","batch_no","Batch",json!({"item_code":"SKU"}),None,json!({"item":"SKU"})),
            ("Item Price","","price_list","Price List",json!({}),None,json!({})),
            ("Pricing Rule","","for_price_list","Price List",json!({"buying":0,"selling":1,"currency":"MMK"}),None,json!({"buying":0,"selling":1,"currency":"MMK"})),
            ("Pricing Rule","items","uom","UOM",json!({"apply_on":"Item Code"}),Some(pricing),json!({"apply_on":"Item Code","value":"SKU"})),
            ("Pricing Rule","item_groups","uom","UOM",json!({"apply_on":"Item Group"}),Some(pricing),json!({"apply_on":"Item Group","value":"Drinks"})),
            ("Pricing Rule","brands","uom","UOM",json!({"apply_on":"Brand"}),Some(pricing),json!({"apply_on":"Brand","value":"Brand"})),
            ("Material Request","items","item_code","Item",json!({"material_request_type":"Purchase"}),Some(ITEM_QUERY),json!({"is_purchase_item":1})),
            ("Material Request","items","item_code","Item",json!({"material_request_type":"Subcontracting"}),Some(ITEM_QUERY),json!({"is_stock_item":1,"is_sub_contracted_item":1})),
            ("Material Request","items","item_code","Item",json!({"material_request_type":"Manufacture"}),Some(ITEM_QUERY),json!({"company":"Co","is_stock_item":1,"include_item_in_manufacturing":1})),
            ("Material Request","items","item_code","Item",json!({"material_request_type":"Customer Provided","customer":"Buyer"}),Some(ITEM_QUERY),json!({"company":"Co","is_stock_item":1,"customer":"Buyer"})),
            ("Material Request","items","bom_no","BOM",json!({}),None,json!({"item":"SKU"})),
            ("Material Request","items","warehouse","Warehouse",json!({}),None,company_leaves.clone()),
            ("Material Request","items","from_warehouse","Warehouse",json!({}),None,company_leaves.clone()),
            ("Material Request","","set_warehouse","Warehouse",json!({}),None,company_leaves.clone()),
            ("Material Request","","set_from_warehouse","Warehouse",json!({}),None,company_leaves.clone()),
            ("Material Request","","buying_price_list","Price List",json!({}),None,json!({"buying":1,"enabled":1})),
            ("Stock Entry","items","item_code","Item",json!({}),Some(ITEM_QUERY),stock_item.clone()),
            ("Stock Reconciliation","items","item_code","Item",json!({}),Some(ITEM_QUERY),stock_item),
            ("Stock Entry","items","uom","UOM",json!({}),uom,json!({"item_code":"SKU"})),
            ("Stock Entry","items","batch_no","Batch",json!({"purpose":"Material Transfer"}),Some(BATCH_QUERY),json!({"item_code":"SKU","posting_date":"2026-12-08","posting_time":"13:30:00","warehouse":"Shop","include_expired_batches":1})),
            ("Stock Reconciliation","items","batch_no","Batch",json!({}),None,json!({"item":"SKU"})),
            ("Stock Entry","items","serial_and_batch_bundle","Serial and Batch Bundle",json!({}),None,json!({"item_code":"SKU","voucher_type":"Stock Entry","voucher_no":["in",["Doc",""]],"is_cancelled":0})),
            ("Stock Entry","items","t_warehouse","Warehouse",json!({"purpose":"Material Transfer","add_to_transit":1}),None,json!({"company":"Co","is_group":0,"warehouse_type":"Transit"})),
            ("Stock Entry","","to_warehouse","Warehouse",json!({}),None,company_leaves.clone()),
            ("Stock Entry","","from_warehouse","Warehouse",json!({}),None,warehouse.clone()),
            ("Stock Entry","items","s_warehouse","Warehouse",json!({}),None,warehouse),
            ("Stock Entry","","bom_no","BOM",json!({}),None,json!({"docstatus":1,"is_active":1})),
            ("Stock Entry","items","expense_account","Account",json!({}),None,company_leaves.clone()),
            ("Stock Entry","additional_costs","expense_account","Account",json!({}),None,json!({
                "company":"Co","account_type":["in",["Tax","Chargeable","Income Account","Expenses Included In Valuation",
                    "Expenses Included In Asset Valuation","Expense Account","Direct Expense","Indirect Expense","Stock Received But Not Billed"]],
            })),
            ("Stock Reconciliation","","expense_account","Account",json!({}),None,company_leaves),
            ("Stock Entry","","project","Project",json!({}),Some(project),json!({"company":"Co"})),
            ("Stock Entry","items","project","Project",json!({}),Some(project),json!({"company":"Co"})),
            ("Stock Entry","","work_order","Work Order",json!({}),Some("erpnext.stock.doctype.stock_entry.stock_entry.get_pending_work_orders"),json!({"company":"Co"})),
            ("Stock Entry","","outgoing_stock_entry","Stock Entry",json!({}),None,json!([["Stock Entry","docstatus","=",1],["Stock Entry","per_transferred","<","100"]])),
            ("Stock Entry","","source_stock_entry","Stock Entry",json!({"work_order":"WO"}),None,json!({"purpose":"Manufacture","docstatus":1,"work_order":"WO"})),
            ("Stock Entry","","source_warehouse_address","Address",json!({"from_warehouse":"Shop"}),Some(source),json!({"warehouse":"Shop"})),
            ("Stock Entry","","target_warehouse_address","Address",json!({"to_warehouse":"Transit"}),Some(source),json!({"warehouse":"Transit"})),
            ("Stock Entry","","purchase_order","Purchase Order",json!({}),None,json!({"docstatus":1,"is_old_subcontracting_flow":1,"company":"Co"})),
            ("Stock Entry","","subcontracting_order","Subcontracting Order",json!({}),None,json!({"docstatus":1,"company":"Co","status":["not in",["Completed","Closed"]]})),
            ("Stock Entry","","supplier_address","Address",json!({"supplier":"Vendor"}),Some("frappe.contacts.doctype.address.address.address_query"),json!({"link_doctype":"Supplier","link_name":"Vendor"})),
            ("Stock Entry","","stock_entry_type","Stock Entry Type",json!({}),None,json!({"purpose":["not in",["Receive from Customer","Return Raw Material to Customer","Subcontracting Delivery","Subcontracting Return"]]})),
            ("Stock Entry","items","against_fg","Subcontracting Inward Order Received Item",json!({"purpose":"Receive from Customer","subcontracting_inward_order":"SIO"}),Some("erpnext.controllers.subcontracting_inward_controller.get_fg_reference_names"),json!({"parent":"SIO"})),
            ("Stock Entry","items","quality_inspection","Quality Inspection",json!({"inspection_required":1}),Some("erpnext.stock.doctype.quality_inspection.quality_inspection.quality_inspection_query"),json!({"item_code":"SKU","reference_name":"Doc","child_row_reference":"Line"})),
            ("Warehouse","","parent_warehouse","Warehouse",json!({}),None,json!({"company":"Co","is_group":1})),
            ("Warehouse","","default_in_transit_warehouse","Warehouse",json!({}),None,json!({"company":"Co","is_group":0,"warehouse_type":"Transit"})),
            ("Warehouse","","account","Account",json!({}),None,json!({"company":"Co","is_group":0,"account_type":"Stock"})),
            ("Item","item_defaults","default_warehouse","Warehouse",json!({}),None,json!({"company":"Row Co","is_group":0})),
            ("Item","reorder_levels","warehouse_group","Warehouse",json!({}),Some("erpnext.stock.doctype.warehouse.warehouse.get_warehouses_for_reorder"),json!({"warehouse":"Shop"})),
            ("Item","reorder_levels","warehouse","Warehouse",json!({}),None,json!({"is_group":0})),
        ] {
            let mut doc = additions;
            doc["doctype"] = json!(doctype);
            doc["company"] = json!("Co");
            doc["name"] = json!("Doc");
            doc["posting_date"] = json!("2026-12-08");
            doc["posting_time"] = json!("13:30:00");
            assert_query(doc, row.clone(), table, field, target, boot.clone(), method, filters);
        }
    }

    #[test]
    fn link_lookup_applies_item_flags_and_excludes_sample_warehouse() {
        let mut price_request = json!({"filters":{}});
        Lookup::PriceList("SKU".into()).apply_value(&mut price_request,
            &json!({"is_sales_item":0,"is_purchase_item":1}));
        assert_eq!(price_request["filters"], json!({"buying":1}));
        let mut warehouse_request = json!({"filters":warehouse_filters(&json!({"company":"Co"}))});
        Lookup::SourceWarehouse("Co".into()).apply_value(&mut warehouse_request,
            &json!({"sample_retention_warehouse":"Samples"}));
        assert_eq!(warehouse_request["filters"], json!([
            ["Warehouse","company","in",["","Co"]],["Warehouse","is_group","=",0],["Warehouse","name","!=","Samples"],
        ]));
    }

    #[test]
    fn batch_search_requires_an_item() {
        for doctype in ["Sales Invoice", "Stock Entry"] {
            let doc = json!({"doctype":doctype,"company":"Co"});
            let form = FormLink {
                doc: &doc, row: &json!({}), boot: &Value::Null, doctype, table: "items",
                reference: "Child", field: "batch_no", target: "Batch", parent_fields: &[],
                fields: &[], ignore_user_permissions: None,
            };
            assert!(form.request("batch").unwrap_err().contains("Please enter Item Code"));
        }
    }
}
