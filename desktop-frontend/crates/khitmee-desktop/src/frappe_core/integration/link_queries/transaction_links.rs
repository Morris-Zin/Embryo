use super::*;

const CONTACT: &str = "frappe.contacts.doctype.contact.contact.contact_query";
const ADDRESS: &str = "frappe.contacts.doctype.address.address.address_query";

pub(super) const RULES: &[Rule] = &[
    rule(SELLING, "", "contact_person", |c| selling_party(c, CONTACT)),
    rule(SELLING, "", "company_contact_person", company_contact),
    rule(SELLING, "", "customer_address", |c| selling_party(c, ADDRESS)),
    rule(SELLING, "", "shipping_address_name", |c| selling_party(c, ADDRESS)),
    rule(SELLING, "", "dispatch_address_name", company_address),
    rule(SELLING, "", "company_address", company_address),
    rule(BUYING, "", "contact_person", |c| linked(CONTACT, "Supplier", &c.doc["supplier"])),
    rule(BUYING, "", "supplier_address", supplier_address),
    rule(BUYING, "", "dispatch_address", supplier_address),
    rule(BUYING, "", "billing_address", company_address),
    rule(BUYING, "", "shipping_address", buying_shipping_address),
    rule(&["Delivery Note", "Sales Invoice"], "items", "quality_inspection", |c| quality(c, "Outgoing")),
    rule(&["Purchase Receipt", "Purchase Invoice"], "items", "quality_inspection", |c| quality(c, "Incoming")),
    rule(&["Subcontracting Receipt"], "items", "quality_inspection", subcontracting_quality),
];

fn linked(method: &'static str, doctype: &str, name: &Value) -> Query {
    custom(method, json!({"link_doctype":doctype,"link_name":name}))
}

fn selling_party(c: &Context<'_>, method: &'static str) -> Query {
    if c.doc["doctype"] == "Quotation" {
        custom(method, json!({"link_doctype":c.doc["quotation_to"],"link_name":c.doc["party_name"]}))
    } else {
        linked(method, "Customer", &c.doc["customer"])
    }
}

fn supplier_address(c: &Context<'_>) -> Query {
    linked(ADDRESS, "Supplier", &c.doc["supplier"])
}

fn company_contact(c: &Context<'_>) -> Query {
    if !js_truthy(&c.doc["company"]) {
        return Query::Blocked("Please set Company");
    }
    linked(CONTACT, "Company", &c.doc["company"])
}

fn company_address(c: &Context<'_>) -> Query {
    let drop_ship = c.doc["items"].as_array().into_iter().flatten()
        .any(|row| js_truthy(&row["delivered_by_supplier"]));
    if drop_ship {
        custom(ADDRESS, json!({}))
    } else {
        linked(ADDRESS, "Company", &json!(string(&c.doc["company"])))
    }
}

fn buying_shipping_address(c: &Context<'_>) -> Query {
    if js_truthy(&c.doc["customer"]) {
        linked(ADDRESS, "Customer", &c.doc["customer"])
    } else {
        company_address(c)
    }
}

fn quality(c: &Context<'_>, inspection_type: &str) -> Query {
    filtered(json!({
        "docstatus":["<",2], "inspection_type":inspection_type, "reference_name":c.doc["name"],
        "item_code":c.row["item_code"], "child_row_reference":c.row["name"],
    }))
}

fn subcontracting_quality(c: &Context<'_>) -> Query {
    let can_inspect = c.doc["docstatus"] == 0
        || js_truthy(&c.doc["__onload"]["allow_to_make_qc_after_submission"]);
    if !js_truthy(&c.doc["__islocal"]) && can_inspect && !js_truthy(&c.doc["is_return"]) {
        quality(c, "Incoming")
    } else {
        filtered(Value::Null)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::tests::assert_query;

    #[test]
    fn transaction_contact_and_address_requests_match_desk() {
        let boot = json!({"sysdefaults":{"link_field_results_limit":15}});
        let sales = json!({"doctype":"Sales Order","customer":"Buyer","company":"Co"});
        let quotation = json!({"doctype":"Quotation","quotation_to":"Lead","party_name":"Prospect"});
        let purchase = json!({"doctype":"Purchase Order","supplier":"Vendor","company":"Co"});
        let company = json!({"link_doctype":"Company","link_name":"Co"});
        let customer = json!({"link_doctype":"Customer","link_name":"Buyer"});
        let supplier = json!({"link_doctype":"Supplier","link_name":"Vendor"});
        let lead = json!({"link_doctype":"Lead","link_name":"Prospect"});
        for (doc, field, target, method, filters) in [
            (&sales, "contact_person", "Contact", CONTACT, &customer),
            (&sales, "company_contact_person", "Contact", CONTACT, &company),
            (&sales, "customer_address", "Address", ADDRESS, &customer),
            (&sales, "shipping_address_name", "Address", ADDRESS, &customer),
            (&sales, "dispatch_address_name", "Address", ADDRESS, &company),
            (&sales, "company_address", "Address", ADDRESS, &company),
            (&quotation, "contact_person", "Contact", CONTACT, &lead),
            (&quotation, "customer_address", "Address", ADDRESS, &lead),
            (&quotation, "shipping_address_name", "Address", ADDRESS, &lead),
            (&purchase, "contact_person", "Contact", CONTACT, &supplier),
            (&purchase, "supplier_address", "Address", ADDRESS, &supplier),
            (&purchase, "dispatch_address", "Address", ADDRESS, &supplier),
            (&purchase, "shipping_address", "Address", ADDRESS, &company),
            (&purchase, "billing_address", "Address", ADDRESS, &company),
        ] {
            assert_query(doc.clone(), Value::Null, "", field, target, boot.clone(), Some(method), filters.clone());
        }
    }

    #[test]
    fn address_filters_follow_drop_shipping_and_missing_parties() {
        let boot = json!({"sysdefaults":{"link_field_results_limit":15}});
        let drop_ship = json!({"doctype":"Sales Invoice","company":"Co","items":[
            {"delivered_by_supplier":0},{"delivered_by_supplier":1}
        ]});
        for field in ["company_address", "dispatch_address_name"] {
            assert_query(drop_ship.clone(), Value::Null, "", field, "Address",
                boot.clone(), Some(ADDRESS), json!({}));
        }
        assert_query(json!({"doctype":"Purchase Order","company":"Co","customer":"Buyer"}),
            Value::Null, "", "shipping_address", "Address", boot.clone(), Some(ADDRESS),
            json!({"link_doctype":"Customer","link_name":"Buyer"}));
        assert_query(json!({"doctype":"Sales Order"}), Value::Null, "", "customer_address",
            "Address", boot.clone(), Some(ADDRESS), json!({"link_doctype":"Customer"}));
        assert_query(json!({"doctype":"Sales Order"}), Value::Null, "", "company_address",
            "Address", boot, Some(ADDRESS), json!({"link_doctype":"Company","link_name":""}));
        let doc = json!({"doctype":"Sales Order"});
        assert_eq!(FormLink {
            doc: &doc, row: &Value::Null, boot: &Value::Null, doctype: "Sales Order",
            table: "", reference: "Sales Order", field: "company_contact_person", target: "Contact",
            fields: &[], parent_fields: &[], ignore_user_permissions: None,
        }.request("probe"), Err("Please set Company"));
    }

    #[test]
    fn transaction_quality_inspection_requests_match_desk() {
        for (doctype, reference, direction, return_flag, local, status, allow_after_submission) in [
            ("Delivery Note", "Delivery Note Item", Some("Outgoing"), 0, 0, 0, false),
            ("Sales Invoice", "Sales Invoice Item", Some("Outgoing"), 1, 0, 0, false),
            ("Purchase Receipt", "Purchase Receipt Item", Some("Incoming"), 0, 0, 0, false),
            ("Purchase Invoice", "Purchase Invoice Item", Some("Incoming"), 0, 1, 0, false),
            ("Subcontracting Receipt", "Subcontracting Receipt Item", Some("Incoming"), 0, 0, 0, false),
            ("Subcontracting Receipt", "Subcontracting Receipt Item", Some("Incoming"), 0, 0, 1, true),
            ("Subcontracting Receipt", "Subcontracting Receipt Item", None, 0, 0, 1, false),
            ("Subcontracting Receipt", "Subcontracting Receipt Item", None, 1, 0, 0, false),
            ("Subcontracting Receipt", "Subcontracting Receipt Item", None, 0, 1, 0, false),
            ("POS Invoice", "POS Invoice Item", None, 0, 0, 0, false),
        ] {
            let doc = json!({"doctype":doctype,"name":"Transaction","is_return":return_flag,
                "__islocal":local,"docstatus":status,"__onload":{"allow_to_make_qc_after_submission":allow_after_submission}});
            let row = json!({"name":"Line","item_code":"SKU"});
            let mut expected = json!({"txt":"probe","doctype":"Quality Inspection",
                "reference_doctype":reference,"link_fieldname":"quality_inspection","page_length":10});
            if let Some(direction) = direction {
                expected["filters"] = json!({"docstatus":["<",2],"inspection_type":direction,
                    "reference_name":"Transaction","item_code":"SKU","child_row_reference":"Line"});
            }
            let request = FormLink {
                doc: &doc, row: &row, boot: &Value::Null, doctype, table: "items", reference,
                field: "quality_inspection", target: "Quality Inspection",
                fields: &[], parent_fields: &[], ignore_user_permissions: None,
            }.request("probe").unwrap();
            assert_eq!(request, expected, "{doctype}");
        }
    }
}
