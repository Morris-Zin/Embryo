use super::*;
use serde_json::{json, Map, Value};

const SET_VALUE: &str = "frappe.client.set_value";
const REMOVE_LINK: &str = "frappe.contacts.address_and_contact.remove_link";

pub(in crate::frappe_core) fn primary_field<'a>(meta: &'a Value, target: &str) -> Option<&'a str> {
    frappe_fields(meta).iter().find_map(|field| {
        let name = field["fieldname"].as_str()?;
        (field["fieldtype"] == "Link" && field["options"] == target && name.to_ascii_lowercase().contains("primary"))
            .then_some(name)
    })
}

fn flag(target: &str) -> &'static str {
    if target == "Address" { "is_primary_address" } else { "is_primary_contact" }
}

pub(in crate::frappe_core) fn primary_name<'a>(
    doc: &'a Value, rows: &'a [Value], meta: &Value, target: &str,
) -> Option<&'a str> {
    if let Some(field) = primary_field(meta, target) {
        return doc[field].as_str();
    }
    rows.iter().find(|row| frappe_boolish(row.get(flag(target)))).and_then(|row| row["name"].as_str())
}

#[derive(Clone, Copy)]
enum Action {
    SetPrimary,
    UnsetPrimary,
    Unlink,
}

fn update(
    client: &ErpClient, action: Action, doc: &Value, meta: &Value, rows: &[Value], target: &str, name: &str,
) -> Result<(), String> {
    let send = |method, args: Value| {
        client.post_method(method, &args).map(|_| ()).map_err(|error| friendly_message(error.as_ref()))
    };
    let doctype = &doc["doctype"];
    let docname = &doc["name"];
    if matches!(action, Action::Unlink) {
        return send(REMOVE_LINK, json!({"doctype": target, "name": name, "link_doctype": doctype, "link_name": docname}));
    }
    if let Some(primary) = primary_field(meta, target) {
        let args = match action {
            Action::SetPrimary => json!({"doctype": doctype, "name": docname, "fieldname": primary, "value": name}),
            Action::UnsetPrimary => {
                let mut fields = Map::from_iter([(primary.to_owned(), Value::Null)]);
                for field in frappe_fields(meta) {
                    if field["fetch_from"].as_str().and_then(|from| from.split('.').next()) == Some(primary) {
                        if let Some(key) = field["fieldname"].as_str() {
                            fields.insert(key.to_owned(), Value::Null);
                        }
                    }
                }
                json!({"doctype": doctype, "name": docname, "fieldname": Value::Object(fields).to_string(), "value": ""})
            }
            Action::Unlink => unreachable!(),
        };
        return send(SET_VALUE, args);
    }
    let primary = flag(target);
    let set_flag = |name: &str, value| send(SET_VALUE, json!({
        "doctype": target, "name": name, "fieldname": primary, "value": value,
    }));
    if matches!(action, Action::SetPrimary) {
        for previous in rows.iter().filter(|row| row["name"] != name && frappe_boolish(row.get(primary))) {
            if let Some(name) = previous["name"].as_str() {
                set_flag(name, "0")?;
            }
        }
        set_flag(name, "1")
    } else {
        set_flag(name, "0")
    }
}

#[cfg(test)]
mod tests {
    use super::super::desktop_test_support::{run_ui, DeskFixture, DeskReply, DeskServer};
    use super::*;

    #[test]
    fn party_refresh_card_actions_send_desk_payloads_and_reload() {
        run_ui(|events| {
            for (doctype, target, list, primary) in [
                ("Customer", "Address", "addr_list", "customer_primary_address"),
                ("Supplier", "Contact", "contact_list", "supplier_primary_contact"),
            ] {
                let doc = |primary_value: Value, rows: Value| json!({
                    "doctype": doctype, "name": "Party", "docstatus": 0,
                    (primary): primary_value, "__onload": {(list): rows}
                });
                let card = json!([{"name": "Card"}]);
                let initial = doc(Value::Null, card.clone());
                let reload = [
                    doc(json!("Card"), card.clone()),
                    doc(Value::Null, card),
                    doc(Value::Null, json!([])),
                ];
                let loads = std::sync::atomic::AtomicUsize::new(0);
                let server = DeskServer::new(move |request| {
                    match request.route.as_str() {
                        "POST /api/method/frappe.client.set_value" => {
                            let body: Value = serde_json::from_str(&request.body).unwrap();
                            let expected = if loads.load(std::sync::atomic::Ordering::Relaxed) == 0 {
                                json!({"doctype": doctype,"name":"Party","fieldname":primary,"value":"Card"})
                            } else {
                                let fields = json!({(primary): null, "display": null});
                                json!({"doctype": doctype,"name":"Party","fieldname":fields.to_string(),"value":""})
                            };
                            assert_eq!(body, expected);
                            DeskReply::json(json!({"message": {}}))
                        }
                        "POST /api/method/frappe.contacts.address_and_contact.remove_link" => {
                            let body: Value = serde_json::from_str(&request.body).unwrap();
                            assert_eq!(body, json!({"doctype":target,"name":"Card","link_doctype":doctype,"link_name":"Party"}));
                            DeskReply::json(json!({}))
                        }
                        "POST /api/method/frappe.desk.form.load.getdoc" => {
                            let index = loads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            DeskReply::json(json!({"docs":[reload[index]], "docinfo":{}}))
                        }
                        _ => DeskReply::json(json!({})),
                    }
                });
                let fixture = DeskFixture::signed_in(&server.url, Route::Form {doctype: doctype.into(),name:"Party".into()});
                {
                    let mut state = fixture.state.borrow_mut();
                    state.frappe_doctypes[0] = doctype.into();
                    state.frappe_current_document = "Party".into();
                    state.frappe_current_document_payload = Some(initial);
                    state.frappe_metadata.insert(doctype.into(), json!({"docs":[{"name":doctype,"doctype":"DocType","fields":[
                        {"fieldname": if target == "Address" { "address_html" } else { "contact_html" }, "fieldtype": "HTML"},
                        {"fieldname": primary,"fieldtype":"Link","options":target},
                        {"fieldname":"display","fieldtype":"Data","fetch_from":format!("{primary}.full_name")},
                    ]}]}));
                }
                let app = &fixture.app;
                {
                    let mut state = fixture.state.borrow_mut();
                    state.frappe_form_dirty = true;
                    state.frappe_current_document_payload.as_mut().unwrap()["description"] = json!("Unsaved edit");
                }
                app.invoke_party_card_action(target.into(), "Card".into(), "Set as Primary".into());
                assert!(!server.requests.lock().unwrap().iter().any(|request| {
                    request.route.ends_with(SET_VALUE) || request.route.ends_with(REMOVE_LINK)
                }));
                {
                    let mut state = fixture.state.borrow_mut();
                    assert!(state.frappe_form_dirty);
                    assert_eq!(state.frappe_current_document_payload.as_ref().unwrap()["description"], "Unsaved edit");
                    state.frappe_form_dirty = false;
                }
                for (action, is_primary, card_count) in [
                    ("Set as Primary", true, 1), ("Unset as Primary", false, 1), ("Unlink", false, 0),
                ] {
                    app.invoke_party_card_action(target.into(), "Card".into(), action.into());
                    events.until(action, || {
                        let state = fixture.state.borrow();
                        let doc = state.frappe_current_document_payload.as_ref().unwrap();
                        (doc[primary] == "Card") == is_primary
                            && doc["__onload"][list].as_array().is_some_and(|rows| rows.len() == card_count)
                    });
                    assert!(!fixture.state.borrow().frappe_form_dirty);
                }
                let writes = server.requests.lock().unwrap().iter().filter(|r|
                    r.route.ends_with(SET_VALUE) || r.route.ends_with(REMOVE_LINK)).count();
                assert_eq!(writes, 3);
            }
        });
    }

    #[test]
    fn party_refresh_card_primary_flags_replace_the_previous_contact() {
        run_ui(|events| {
            let server = DeskServer::new(|request| match request.route.as_str() {
                "POST /api/method/frappe.client.set_value" => DeskReply::json(json!({"message":{}})),
                "POST /api/method/frappe.desk.form.load.getdoc" => DeskReply::json(json!({
                    "docs": [{"doctype": "Lead", "name": "Lead 1", "docstatus": 0, "__onload": {
                        "contact_list": [{"name":"Previous", "is_primary_contact":0}, {"name":"New", "is_primary_contact":1}]
                    }}], "docinfo": {}
                })),
                _ => DeskReply::json(json!({})),
            });
            let fixture = DeskFixture::signed_in(&server.url, Route::Form {
                doctype: "Lead".into(), name: "Lead 1".into(),
            });
            let meta = json!({"name": "Lead", "fields": [{"fieldname": "contact_html", "fieldtype":"HTML"}]});
            {
                let mut state = fixture.state.borrow_mut();
                state.frappe_doctypes[0] = "Lead".into();
                state.frappe_current_document = "Lead 1".into();
                state.frappe_current_document_payload = Some(json!({
                    "doctype": "Lead", "name": "Lead 1", "docstatus": 0, "__onload": {
                        "contact_list": [{"name":"Previous", "is_primary_contact":1}, {"name":"New", "is_primary_contact":0}]
                    }
                }));
                state.frappe_metadata.insert("Lead".into(), json!({"docs": [meta.clone()]}));
            }
            fixture.app.invoke_party_card_action("Contact".into(), "New".into(), "Set as Primary".into());
            events.until("new primary contact", || {
                let state = fixture.state.borrow();
                let doc = state.frappe_current_document_payload.as_ref().unwrap();
                primary_name(doc, doc["__onload"]["contact_list"].as_array().unwrap(), &meta, "Contact") == Some("New")
            });
            let writes: Vec<Value> = server.requests.lock().unwrap().iter()
                .filter(|request| request.route.ends_with(SET_VALUE))
                .map(|request| serde_json::from_str(&request.body).unwrap())
                .collect();
            assert_eq!(writes, [
                json!({"doctype":"Contact", "name":"Previous", "fieldname":"is_primary_contact", "value":"0"}),
                json!({"doctype":"Contact", "name":"New", "fieldname":"is_primary_contact", "value":"1"}),
            ]);
        });
    }
}

pub(super) fn bind(app: &AppWindow, state: &Rc<RefCell<PilotState>>, desk: &Rc<RefCell<FullDeskControllers>>) {
    let weak = app.as_weak();
    let state = state.clone();
    let desk = desk.clone();
    app.on_party_card_action(move |target, name, action| {
        let app = weak.unwrap();
        let state = state.borrow();
        let doctype = active_frappe_doctype(&state).to_owned();
        if app.get_frappe_form_busy() {
            return;
        }
        if state.frappe_form_dirty {
            show_alert("Save your changes before updating an address or contact card.", "orange");
            return;
        }
        let (wrapper, list) = match target.as_str() {
            "Address" => ("address_html", "addr_list"),
            "Contact" => ("contact_html", "contact_list"),
            _ => return,
        };
        let (Some(client), Some(doc), Some(meta)) = (state.erp_client.clone(), state.frappe_current_document_payload.clone(),
            state.frappe_metadata.get(&doctype).and_then(|payload| frappe_root_meta(payload, &doctype))) else { return };
        let docname = state.frappe_current_document.clone();
        if docname.is_empty() || doc["name"] != docname
            || !frappe_fields(&meta).iter().any(|field| field["fieldname"] == wrapper)
        {
            return;
        }
        let rows = doc["__onload"][list].as_array()
            .or_else(|| state.desk_loads.form_extras.as_ref()?.onload.as_ref()?[list].as_array())
            .cloned().unwrap_or_default();
        if !rows.iter().any(|row| row["name"] == name.as_str()) {
            return;
        }
        let primary = primary_name(&doc, &rows, &meta, target.as_str()) == Some(name.as_str());
        let action = match action.as_str() {
            "Set as Primary" if !primary => Action::SetPrimary,
            "Unset as Primary" if primary => Action::UnsetPrimary,
            "Unlink" => Action::Unlink,
            _ => return,
        };
        let target = target.to_string();
        let name = name.to_string();
        let linked = (target.clone(), name.clone());
        spawn_form_write(&app, &desk.borrow(), move || {
            update(&client, action, &doc, &meta, &rows, &target, &name)?;
            let document = client.load_doc_with_info(&doctype, &docname)
                .map_err(|error| friendly_message(error.as_ref()));
            Ok(((doctype, docname), document))
        }, move |app, state, _, result| match result {
            Ok(document) => {
                super::super::route_cache::invalidate_after_write(app, state, &linked.0, &linked.1);
                if matches!(action, Action::Unlink) {
                    show_alert(format!("{} unlinked", linked.0), "green");
                }
                match document {
                    Ok(bundle) => {
                        let name = state.frappe_current_document.clone();
                        state.frappe_form_dirty = false;
                        super::super::form::refresh_frappe_form_with_document(app, state, &name, Some(bundle.doc));
                    }
                    Err(error) => show_alert(error, "red"),
                }
            }
            Err(error) => show_alert(error, "red"),
        });
    });
}
