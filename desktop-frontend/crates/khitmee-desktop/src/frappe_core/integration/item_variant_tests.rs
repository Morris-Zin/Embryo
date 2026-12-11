use super::super::desktop_test_support::*;
use super::*;

fn template(url: &str) -> DeskFixture {
    let fixture = DeskFixture::signed_in(url, Route::Form {
        doctype:"Item".into(), name:"SHIRT".into(),
    });
    {
        let mut state = fixture.state.borrow_mut();
        state.frappe_doctypes = vec!["Item".into()];
        state.frappe_metadata.insert("Item".into(), json!({"docs":[
            {"doctype":"DocType", "name":"Item", "fields":[]},
        ]}));
        state.frappe_current_document = "SHIRT".into();
        state.frappe_current_document_payload = Some(json!({
            "doctype":"Item", "name":"SHIRT", "has_variants":1, "variant_based_on":"Item Attribute",
            "image":"/files/template.png", "attributes":[{"attribute":"Color"}, {"attribute":"Disabled", "disabled":1}],
        }));
    }
    fixture
}

#[test]
fn variant_actions_send_desk_arguments_and_open_the_result() {
    run_ui(|events| {
        let server = DeskServer::new(|request| {
            match request.route.as_str() {
                "POST /api/method/erpnext.stock.doctype.item.item.get_item_attribute" => {
                    let args: Value = serde_json::from_str(&request.body).unwrap();
                    assert_eq!(args, json!({"parent":"Color", "attribute_value":"Blue"}));
                    DeskReply::json(json!({"message":[{"attribute_value":"Blue"}]}))
                }
                "POST /api/method/erpnext.controllers.item_variant.get_variant" => {
                    let args: Value = serde_json::from_str(&request.body).unwrap();
                    assert_eq!(args, json!({"template":"SHIRT", "args":{"Color":"Blue", "use_template_image":1}}));
                    DeskReply::json(json!({"message":null}))
                }
                "POST /api/method/erpnext.controllers.item_variant.create_variant" => {
                    let args: Value = serde_json::from_str(&request.body).unwrap();
                    assert_eq!(args, json!({"item":"SHIRT", "args":{"Color":"Blue", "use_template_image":1}, "use_template_image":1}));
                    DeskReply::json(json!({"message":{"doctype":"Item", "__islocal":1,
                        "name":"new-item-2", "item_code":"SHIRT-BL", "variant_of":"SHIRT"}}))
                }
                _ => DeskReply::json(json!({"message":{}})),
            }
        });
        let fixture = template(&server.url);
        let app = &fixture.app;
        app.invoke_frappe_action_selected("Single Variant".into());
        assert!(app.get_quick_entry_open());
        app.invoke_quick_entry_field_edited("Color".into(), "Blue".into());
        events.until("attribute suggestions", || server.requests.lock().unwrap().iter().any(|request| {
            request.route.ends_with(".get_item_attribute")
        }));
        app.invoke_quick_entry_field_edited("use_template_image".into(), "1".into());
        app.invoke_quick_entry_save_clicked();
        events.until("created variant draft", || fixture.state.borrow().frappe_current_document.is_empty());
        assert!(!app.get_quick_entry_open());
        let state = fixture.state.borrow();
        let doc = state.frappe_current_document_payload.as_ref().unwrap();
        assert_eq!(doc["variant_of"], "SHIRT");
        assert_eq!(doc["item_code"], "SHIRT-BL");
        assert!(state.frappe_form_dirty);
        assert_eq!(server.requests.lock().unwrap().iter()
            .filter(|request| request.route.contains("erpnext.controllers.item_variant.")).count(), 2);
    });
}

#[test]
fn multiple_variants_send_the_selected_attribute_values() {
    run_ui(|events| {
        let server = DeskServer::new(|request| {
            let message = if let Some(query) = request.route.strip_prefix("GET /api/method/frappe.client.get_value?") {
                let url = reqwest::Url::parse(&format!("http://localhost/?{query}")).unwrap();
                let fields: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
                assert_eq!(fields["doctype"], "Item Attribute");
                assert_eq!(fields["filters"], "Color");
                json!({"numeric_values":0})
            } else {
                let args: Value = serde_json::from_str(&request.body).unwrap_or_default();
                match request.route.as_str() {
                    "POST /api/method/frappe.client.get_list" if args["doctype"] == "Item Attribute Value" => {
                        assert_eq!(args, json!({"doctype":"Item Attribute Value", "filters":[["parent","=","Color"]],
                            "fields":["attribute_value"], "limit_page_length":0, "parent":"Item Attribute", "order_by":"idx"}));
                        json!([{"attribute_value":"Blue"}, {"attribute_value":"Red"}])
                    }
                    "POST /api/method/erpnext.controllers.item_variant.enqueue_multiple_variant_creation" => {
                        assert_eq!(args, json!({"item":"SHIRT", "args":{"Color":["Blue","Red"]}, "use_template_image":0}));
                        json!(2)
                    }
                    _ => Value::Null,
                }
            };
            DeskReply::json(json!({"message":message}))
        });
        let fixture = template(&server.url);
        let app = &fixture.app;
        app.invoke_frappe_action_selected("Multiple Variants".into());
        events.until("multiple variant dialog", || app.get_quick_entry_open());
        app.invoke_quick_entry_field_edited("0".into(), "1".into());
        app.invoke_quick_entry_field_edited("1".into(), "1".into());
        assert_eq!(app.get_quick_entry_prompt_action(), "Make 2 Variants");
        app.invoke_quick_entry_save_clicked();
        events.until("variant creation feedback", || !app.get_quick_entry_open());
        assert_eq!(fixture.state.borrow().frappe_current_document, "SHIRT");
        assert!(server.requests.lock().unwrap().iter().any(|request| {
            request.route.ends_with(".enqueue_multiple_variant_creation")
        }));
    });
}

#[test]
fn existing_and_manufacturer_variants_open_saved_items() {
    run_ui(|events| {
        for (action, code) in [("Single Variant", "SHIRT-BL"), ("Variant", "SHIRT-MFG")] {
            let server = DeskServer::new(move |request| {
                let message = match request.route.as_str() {
                    "POST /api/method/erpnext.controllers.item_variant.get_variant" => {
                        let args: Value = serde_json::from_str(&request.body).unwrap();
                        if action == "Variant" {
                            assert_eq!(args, json!({"template":"SHIRT", "manufacturer":"MFG",
                                "manufacturer_part_no":"42"}));
                            json!({"doctype":"Item","name":code,"variant_of":"SHIRT"})
                        } else {
                            assert_eq!(args, json!({"template":"SHIRT","args":{"Color":"Blue","use_template_image":0}}));
                            json!(code)
                        }
                    }
                    _ => Value::Null,
                };
                DeskReply::json(json!({"message":message}))
            });
            let fixture = template(&server.url);
            let app = &fixture.app;
            if action == "Variant" {
                fixture.state.borrow_mut().frappe_current_document_payload.as_mut().unwrap()
                    ["variant_based_on"] = json!("Manufacturer");
            }
            app.invoke_frappe_action_selected(action.into());
            assert!(app.get_quick_entry_open());
            if action == "Variant" {
                app.invoke_quick_entry_field_edited("manufacturer".into(), "MFG".into());
                app.invoke_quick_entry_field_edited("manufacturer_part_no".into(), "42".into());
            } else {
                app.invoke_quick_entry_field_edited("Color".into(), "Blue".into());
            }
            app.invoke_quick_entry_save_clicked();
            if action == "Single Variant" {
                events.until("existing variant action", || app.get_quick_entry_prompt_action() == "Open Variant");
                assert_eq!(fixture.state.borrow().frappe_current_document, "SHIRT");
                app.invoke_quick_entry_save_clicked();
            }
            events.until("variant form route", || {
                matches!(fixture.desk.borrow().router.current(), Route::Form { doctype, name }
                    if doctype == "Item" && name == code)
            });
            assert!(!app.get_quick_entry_open());
            assert!(server.requests.lock().unwrap().iter().all(|request|
                !request.route.ends_with(".create_variant")));
        }
    });
}
