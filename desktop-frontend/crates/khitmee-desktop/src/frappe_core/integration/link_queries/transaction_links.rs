use super::*;

const CONTACT: &str = "frappe.contacts.doctype.contact.contact.contact_query";
const ADDRESS: &str = "frappe.contacts.doctype.address.address.address_query";
const SUBCONTRACTING: &[&str] = &["Subcontracting Order", "Subcontracting Receipt"];
const CUSTOMER_CONTACTS: &[&str] = &[
    "Dunning", "Installation Note", "Maintenance Schedule", "Maintenance Visit", "Warranty Claim",
];

pub(super) const RULES: &[Rule] = &[
    rule(SELLING, "", "contact_person", |c| selling_party(c, CONTACT)),
    rule(SELLING, "", "company_contact_person", company_contact),
    rule(SELLING, "", "customer_address", |c| selling_party(c, ADDRESS)),
    rule(SELLING, "", "shipping_address_name", |c| selling_party(c, ADDRESS)),
    rule(SELLING, "", "dispatch_address_name", |c| company_addresses(c, None)),
    rule(SELLING, "", "company_address", company_address),
    rule(BUYING, "", "contact_person", supplier_contact),
    rule(BUYING, "", "supplier_address", supplier_address),
    rule(BUYING, "", "dispatch_address", supplier_address),
    rule(BUYING, "", "billing_address", company_address),
    rule(BUYING, "", "shipping_address", buying_shipping_address),
    rule(SUBCONTRACTING, "", "contact_person", supplier_contact),
    rule(SUBCONTRACTING, "", "supplier_address", supplier_address),
    rule(SUBCONTRACTING, "", "billing_address", company_address),
    rule(SUBCONTRACTING, "", "shipping_address", company_address),
    rule(CUSTOMER_CONTACTS, "", "contact_person", |c| dynamic_link(c, CONTACT, "Customer", "customer")),
    rule(CUSTOMER_CONTACTS, "", "customer_address", |c| dynamic_link(c, ADDRESS, "Customer", "customer")),
    rule(&["Opportunity"], "", "contact_person", |c| opportunity_party(c, CONTACT)),
    rule(&["Opportunity"], "", "customer_address", |c| opportunity_party(c, ADDRESS)),
    rule(&["Dunning"], "", "company_address", company_address),
    rule(&["Stock Entry"], "", "supplier_address", supplier_address),
    rule(&["Payment Entry"], "", "contact_person", payment_contact),
    rule(&["POS Profile"], "", "company_address", |c| required_company(c, ADDRESS)),
    rule(&["Delivery Note", "Sales Invoice"], "items", "quality_inspection", |c| quality(c, "Outgoing")),
    rule(&["Purchase Receipt", "Purchase Invoice"], "items", "quality_inspection", |c| quality(c, "Incoming")),
    rule(&["Subcontracting Receipt"], "items", "quality_inspection", subcontracting_quality),
];

fn linked(method: &'static str, doctype: &str, name: &Value) -> Query {
    custom(method, json!({"link_doctype":doctype,"link_name":name}))
}

fn selling_party(c: &Context<'_>, method: &'static str) -> Query {
    if c.doc["doctype"] == "Quotation" {
        let filters = json!({"link_doctype":c.doc["quotation_to"],"link_name":c.doc["party_name"]});
        let warning = if method == CONTACT {
            missing_party(c, "party_name", string(&c.doc["quotation_to"]))
        } else {
            None
        };
        Query::Search(Some(method), filters, warning)
    } else {
        dynamic_link(c, method, "Customer", "customer")
    }
}

fn dynamic_link(c: &Context<'_>, method: &'static str, target: &str, field: &'static str) -> Query {
    Query::Search(Some(method), json!({"link_doctype":target,"link_name":c.doc[field]}),
        missing_party(c, field, target))
}

fn opportunity_party(c: &Context<'_>, method: &'static str) -> Query {
    match c.doc["opportunity_from"].as_str() {
        Some(target @ ("Customer" | "Lead" | "Prospect")) => dynamic_link(c, method, target, "party_name"),
        _ => filtered(Value::Null),
    }
}

fn missing_party(c: &Context<'_>, field: &'static str, target: &str) -> Option<LinkWarning> {
    (!js_truthy(&c.doc[field])).then(|| {
        let label = if field == "party_name" && !target.is_empty() {
            target
        } else {
            c.parent_fields.iter().find(|df| df["fieldname"] == field)
                .and_then(|df| nonempty(&df["label"]))
                .unwrap_or(if target.is_empty() { "Party" } else { target })
        };
        LinkWarning { field, message: format!("Please set {label} first.") }
    })
}

fn supplier_contact(c: &Context<'_>) -> Query {
    dynamic_link(c, CONTACT, "Supplier", "supplier")
}

fn supplier_address(c: &Context<'_>) -> Query {
    dynamic_link(c, ADDRESS, "Supplier", "supplier")
}

fn company_contact(c: &Context<'_>) -> Query {
    required_company(c, CONTACT)
}

fn required_company(c: &Context<'_>, method: &'static str) -> Query {
    if !js_truthy(&c.doc["company"]) {
        return Query::Blocked("Please set Company");
    }
    linked(method, "Company", &c.doc["company"])
}

fn company_address(c: &Context<'_>) -> Query {
    company_addresses(c, missing_party(c, "company", "Company"))
}

fn company_addresses(c: &Context<'_>, warning: Option<LinkWarning>) -> Query {
    let drop_ship = c.doc["items"].as_array().into_iter().flatten()
        .any(|row| js_truthy(&row["delivered_by_supplier"]));
    let filters = if drop_ship { json!({}) }
        else { json!({"link_doctype":"Company", "link_name":string(&c.doc["company"])}) };
    Query::Search(Some(ADDRESS), filters, warning)
}

fn payment_contact(c: &Context<'_>) -> Query {
    if js_truthy(&c.doc["party"]) {
        custom(CONTACT, json!({"link_doctype":c.doc["party_type"],"link_name":c.doc["party"]}))
    } else {
        filtered(Value::Null)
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
    use super::super::super::desktop_test_support::{run_ui, DeskFixture, DeskReply, DeskServer};
    use crate::frappe_core::router::Route;
    use crate::Theme;
    use slint::{ComponentHandle, Model};

    #[test]
    fn transaction_party_picker_warns_and_searches_with_desk_filters() {
        run_ui(|events| {
            for (kind, field, target, party, query, missing_filters) in [
                ("Sales Order", "customer_address", "Address", "Customer", ADDRESS, "%7B%22link_doctype%22%3A%22Customer%22%7D"),
                ("Purchase Order", "contact_person", "Contact", "Supplier", CONTACT, "%7B%22link_doctype%22%3A%22Supplier%22%7D"),
                ("Sales Invoice", "company_address", "Address", "Company", ADDRESS, "%7B%22link_doctype%22%3A%22Company%22%2C%22link_name%22%3A%22%22%7D"),
            ] {
                let server = DeskServer::new(|request| {
                    if request.route == "POST /api/method/frappe.client.validate_link_and_fetch" {
                        return DeskReply::json(json!({"message": {"name":"Match"}}));
                    }
                    DeskReply::json(json!({"message": [{"value":"Match"}]}))
                });
                let fixture = DeskFixture::signed_in(&server.url, Route::Form { doctype: kind.into(), name: "TX-1".into() });
                let app = &fixture.app;
                crate::runtime::services::alerts::install(app);
                let party_field = party.to_ascii_lowercase();
                {
                    let mut state = fixture.state.borrow_mut();
                    state.frappe_doctypes[0] = kind.into();
                    state.frappe_current_document = "TX-1".into();
                    state.frappe_current_document_payload = Some(json!({"doctype":kind,"name":"TX-1","docstatus":0}));
                    state.frappe_boot = Some(json!({"user":{"name":"Administrator","can_read":[kind]}}));
                    state.frappe_metadata.insert(kind.into(), json!({"docs": [{"name":kind,"fields": [
                        {"fieldname":"details_tab","fieldtype":"Tab Break","label":"Details"},
                        {"fieldname":"party_section","fieldtype":"Section Break","label":"Party","collapsible":1},
                        {"fieldname":party_field,"fieldtype":"Link","options":party,"label":party},
                        {"fieldname":"address_contact_tab","fieldtype":"Tab Break","label":"Address & Contact"},
                        {"fieldname":field,"fieldtype":"Link","options":target,"ignore_user_permissions":0},
                    ]}]}));
                    state.desk_loads.form_extras = Some(Default::default());
                    state.frappe_active_tab = 1;
                    crate::frappe_core::form::repaint_frappe_form(app, &mut state);
                }
                let search = || {
                    app.invoke_frappe_link_search(field.into(), field.into(), target.into(), "".into());
                    slint::platform::update_timers_and_animations();
                };
                search();
                events.until(&format!("{kind} {field} prerequisite revealed"), || {
                    app.get_frappe_focus_field() == party_field.as_str()
                });
                events.until(&format!("{kind} {field} missing-party search"), || {
                    server.requests.lock().unwrap().iter().any(|request| {
                        request.route.starts_with("GET /api/method/frappe.desk.search.search_link?")
                    })
                });
                assert!(app.get_frappe_form_fields().iter().any(|field| field.key == party_field.as_str()));
                assert!(app.get_frappe_form_tabs().row_data(0).unwrap().active);
                let alerts = app.global::<Theme>().get_desk_alerts();
                let alert = alerts.row_data(0).expect("missing party warning");
                assert_eq!(alert.text.as_str(), format!("Please set {party} first."));
                assert_eq!(alert.kind, "warning");
                {
                    let mut state = fixture.state.borrow_mut();
                    state.frappe_current_document_payload.as_mut().unwrap()[&party_field] = json!("Party-1");
                    state.frappe_active_tab = 1;
                    crate::frappe_core::form::repaint_frappe_form(app, &mut state);
                }
                search();
                events.until(&format!("{kind} {field} search result for Party-1"), || {
                    fixture.desk.borrow().write.state.link_popup.options.len() == 1
                });
                let requests = server.requests.lock().unwrap();
                let searches = requests.iter().filter_map(|request| {
                    request.route.strip_prefix("GET /api/method/frappe.desk.search.search_link?")
                }).collect::<Vec<_>>();
                let reference = kind.replace(' ', "+");
                let expected = |filters: &str| format!("doctype={target}&filters={filters}&ignore_user_permissions=0&link_fieldname={field}&page_length=10&query={query}&reference_doctype={reference}&txt=");
                assert_eq!(searches.len(), 2);
                assert_eq!(searches[0], expected(missing_filters));
                assert_eq!(searches[1], expected(&format!("%7B%22link_doctype%22%3A%22{party}%22%2C%22link_name%22%3A%22Party-1%22%7D")));
                drop(requests);
                assert_eq!(app.global::<Theme>().get_desk_alerts().row_count(), 1);
                app.invoke_link_popup_option_selected("Match".into());
                events.until("validated party Link selection", || !app.get_frappe_form_busy());
                events.until("prerequisite focus cleared on repaint", || app.get_frappe_focus_field().is_empty());
                let state = fixture.state.borrow();
                assert_eq!(state.frappe_current_document_payload.as_ref().unwrap()[field], "Match");
                assert!(state.frappe_form_dirty);
            }
        });
    }

    #[test]
    fn transaction_contact_and_address_requests_match_desk() {
        let boot = json!({"sysdefaults":{"link_field_results_limit":15}});
        let sales = json!({"doctype":"Sales Order","customer":"Buyer","company":"Co"});
        let quotation = json!({"doctype":"Quotation","quotation_to":"Lead","party_name":"Prospect"});
        let opportunity = json!({"doctype":"Opportunity","opportunity_from":"Lead","party_name":"Prospect"});
        let purchase = json!({"doctype":"Purchase Order","supplier":"Vendor","company":"Co"});
        let subcontract = json!({"doctype":"Subcontracting Order","supplier":"Vendor","company":"Co"});
        let payment = json!({"doctype":"Payment Entry","party_type":"Supplier","party":"Vendor"});
        let profile = json!({"doctype":"POS Profile","company":"Co"});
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
            (&opportunity, "contact_person", "Contact", CONTACT, &lead),
            (&opportunity, "customer_address", "Address", ADDRESS, &lead),
            (&purchase, "contact_person", "Contact", CONTACT, &supplier),
            (&purchase, "supplier_address", "Address", ADDRESS, &supplier),
            (&purchase, "dispatch_address", "Address", ADDRESS, &supplier),
            (&purchase, "shipping_address", "Address", ADDRESS, &company),
            (&purchase, "billing_address", "Address", ADDRESS, &company),
            (&subcontract, "contact_person", "Contact", CONTACT, &supplier),
            (&subcontract, "supplier_address", "Address", ADDRESS, &supplier),
            (&subcontract, "billing_address", "Address", ADDRESS, &company),
            (&subcontract, "shipping_address", "Address", ADDRESS, &company),
            (&payment, "contact_person", "Contact", CONTACT, &supplier),
            (&profile, "company_address", "Address", ADDRESS, &company),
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
