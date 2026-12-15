use super::super::desktop_test_support::*;
use super::*;

fn template(url: &str) -> DeskFixture {
    let fixture = DeskFixture::signed_in(url, Route::Form {
        doctype:"Item".into(), name:"SHIRT".into(),
    });
    {
        let mut state = fixture.state.borrow_mut();
        state.frappe_doctypes = vec!["Item".into()];
        state.frappe_boot = Some(json!({"user":{"name":"Administrator","can_read":["Item"], "can_write":["Item"]}}));
        state.frappe_metadata.insert("Item".into(), json!({"docs":[
            {"doctype":"DocType", "name":"Item", "fields":[
                {"fieldname":"has_variants","fieldtype":"Check"},
                {"fieldname":"description","label":"Description","fieldtype":"Text Editor"},
                {"fieldname":"variant_of","fieldtype":"Link","options":"Item","read_only":1,"depends_on":"variant_of"},
                {"fieldname":"attributes","fieldtype":"Table","options":"Item Variant Attribute","hidden":1}
            ]},
            {"doctype":"DocType","name":"Item Variant Attribute","fields":[
                {"fieldname":"attribute","fieldtype":"Link","options":"Item Attribute","in_list_view":1},
                {"fieldname":"attribute_value","label":"Attribute Value","fieldtype":"Data","in_list_view":1}
            ]}
        ]}));
        state.desk_loads.form_extras = Some(Default::default());
        state.frappe_current_document = "SHIRT".into();
        state.frappe_current_document_payload = Some(json!({
            "doctype":"Item", "name":"SHIRT", "has_variants":1, "variant_based_on":"Item Attribute",
            "image":"/files/template.png", "attributes":[
                {"doctype":"Item Variant Attribute", "name":"attr-1", "attribute":"Color"},
                {"attribute":"Disabled", "disabled":1}],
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
                    assert_eq!(args["parent"], "Color");
                    assert!(matches!(args["attribute_value"].as_str(), Some("" | "Bl" | "Blue")));
                    DeskReply::json(json!({"message":[{"attribute_value":"Blue"}]}))
                }
                "POST /api/method/erpnext.controllers.item_variant.get_variant" => {
                    let args: Value = serde_json::from_str(&request.body).unwrap();
                    if args["args"]["Length"] == 1.25 {
                        return DeskReply::json(json!({"message":"Length must be in increments of 0.5"}))
                            .status("417 Expectation Failed");
                    }
                    assert_eq!(args, json!({"template":"SHIRT", "args":{"Color":"Blue","Length":1.5,"use_template_image":1}}));
                    DeskReply::json(json!({"message":null}))
                }
                "POST /api/method/erpnext.controllers.item_variant.create_variant" => {
                    let args: Value = serde_json::from_str(&request.body).unwrap();
                    assert_eq!(args, json!({"item":"SHIRT", "args":{"Color":"Blue","Length":1.5,"use_template_image":1}, "use_template_image":1}));
                    DeskReply::json(json!({"message":{"doctype":"Item", "__islocal":1,
                        "name":"new-item-2", "item_code":"SHIRT-BL", "variant_of":"SHIRT"}}))
                }
                _ => DeskReply::json(json!({"message":{}})),
            }
        });
        let fixture = template(&server.url);
        fixture.state.borrow_mut().frappe_current_document_payload.as_mut().unwrap()["attributes"]
            .as_array_mut().unwrap().push(json!({"attribute":"Length", "numeric_values":1,
                "from_range":1.0, "to_range":2.0, "increment":0.5}));
        let app = &fixture.app;
        app.invoke_frappe_action_selected("Single Variant".into());
        assert!(app.get_quick_entry_open());
        app.invoke_quick_entry_field_edited("Color".into(), "Bl".into());
        events.until("attribute suggestions", || app.get_link_popup_options().row_count() > 0);
        let attribute_queries = || server.requests.lock().unwrap().iter()
            .filter(|request| request.route.ends_with(".get_item_attribute")).count();
        let queries = attribute_queries();
        app.invoke_quick_entry_field_focus_gained("Color".into());
        events.until("focus refreshes attribute suggestions", || attribute_queries() > queries);
        let fields = app.get_quick_entry_fields();
        assert!((0..fields.row_count()).any(|row| {
            let field = fields.row_data(row).unwrap();
            field.key == "Color" && field.value.is_empty()
        }));
        app.invoke_quick_entry_field_edited("Color".into(), "Blue".into());
        events.until("refreshed attribute suggestions", || attribute_queries() > queries + 1);
        app.invoke_link_popup_option_selected("Blue".into());
        app.invoke_quick_entry_field_edited("use_template_image".into(), "1".into());
        app.invoke_quick_entry_field_edited("Length".into(), "1.25".into());
        app.invoke_quick_entry_save_clicked();
        events.until("server rejects invalid numeric attribute", || app.get_quick_entry_error().contains("increments of 0.5"));
        assert!(app.get_quick_entry_open());
        app.invoke_quick_entry_field_edited("Length".into(), "1.5".into());
        app.invoke_quick_entry_save_clicked();
        events.until("created variant draft", || fixture.state.borrow().frappe_current_document.is_empty());
        assert!(!app.get_quick_entry_open());
        let state = fixture.state.borrow();
        let doc = state.frappe_current_document_payload.as_ref().unwrap();
        assert_eq!(doc["variant_of"], "SHIRT");
        assert_eq!(doc["item_code"], "SHIRT-BL");
        assert!(state.frappe_form_dirty);
        assert_eq!(server.requests.lock().unwrap().iter()
            .filter(|request| request.route.contains("erpnext.controllers.item_variant.")).count(), 3);
    });
}

#[test]
fn item_variant_attribute_grid_fetches_values_and_locks_saved_variant_rows() {
    use crate::frappe_core::form::{edit_frappe_form_field, repaint_frappe_form};
    run_ui(|events| {
        let server = DeskServer::new(|request| {
            if request.route != "POST /api/method/frappe.client.validate_link_and_fetch" {
                return DeskReply::json(json!({"message":{}}));
            }
            let args: std::collections::HashMap<_, _> =
                reqwest::Url::parse(&format!("http://localhost/?{}", request.body)).unwrap()
                    .query_pairs().into_owned().collect();
            assert_eq!(args["doctype"], "Item Attribute");
            assert_eq!(args["docname"], "Length");
            assert_eq!(args["txt"], "Length");
            assert_eq!(args["reference_doctype"], "Item Variant Attribute");
            assert_eq!(args["link_fieldname"], "attribute");
            assert_eq!(args["page_length"], "10");
            assert_eq!(args["fields_to_fetch"], r#"["numeric_values","from_range","to_range","increment","disabled"]"#);
            DeskReply::json(json!({"message":{"name":"Length","numeric_values":1,"from_range":1,
                "to_range":2,"increment":0.5,"disabled":0}}))
        });
        let fixture = template(&server.url);
        let app = &fixture.app;
        {
            let mut state = fixture.state.borrow_mut();
            assert!(edit_frappe_form_field(app, &mut state, "has_variants", "Check", "0"));
            repaint_frappe_form(app, &mut state);
            assert_eq!(app.get_frappe_child_tables().row_count(), 0);
            assert!(edit_frappe_form_field(app, &mut state, "has_variants", "Check", "1"));
            repaint_frappe_form(app, &mut state);
            assert!(app.get_frappe_child_tables().row_data(0).unwrap().show_add_row);
            assert!(!app.get_frappe_child_columns().iter().any(|column| column.label == "Attribute Value"));
        }
        let attribute_requests = || server.requests.lock().unwrap().iter()
            .filter(|request| request.route.ends_with(".validate_link_and_fetch")).count();
        assert_eq!(attribute_requests(), 0);
        app.invoke_frappe_grid_edit("attributes".into(), 0, "attribute".into(), "Length".into());
        events.until("fetched attribute range", || !app.get_frappe_form_busy());
        let mut state = fixture.state.borrow_mut();
        let doc = state.frappe_current_document_payload.as_mut().unwrap();
        assert_eq!(doc["attributes"][0], json!({"doctype":"Item Variant Attribute","name":"attr-1",
            "attribute":"Length","numeric_values":1,"from_range":1,"to_range":2,"increment":0.5,"disabled":0}));
        drop(state);
        app.invoke_frappe_grid_edit("attributes".into(), 0, "attribute".into(), "".into());
        let row = fixture.state.borrow().frappe_current_document_payload.as_ref().unwrap()["attributes"][0].clone();
        assert_eq!((row["numeric_values"].clone(), row["from_range"].clone(), row["to_range"].clone(), row["increment"].clone()),
            (json!(""), json!(""), json!(""), json!("")));
        assert_eq!(attribute_requests(), 1);
        app.invoke_frappe_grid_edit("attributes".into(), 0, "attribute".into(), "Length".into());
        events.until("refetched attribute range", || attribute_requests() == 2 && !app.get_frappe_form_busy());
        let mut state = fixture.state.borrow_mut();
        let doc = state.frappe_current_document_payload.as_mut().unwrap();
        doc["has_variants"] = json!(0);
        doc["variant_of"] = json!("TEMPLATE");
        doc["attributes"][0]["attribute_value"] = json!("1.5");
        repaint_frappe_form(app, &mut state);
        assert!(!app.get_frappe_child_tables().row_data(0).unwrap().show_add_row);
        assert!(app.get_frappe_child_columns().iter().any(|column| column.label == "Attribute Value"));
        assert!(app.get_frappe_form_fields().iter().any(|field| field.key == "variant_of" && field.read_only));
        drop(state);
        app.invoke_frappe_grid_edit("attributes".into(), 0, "attribute".into(), "Other".into());
        assert_eq!(fixture.state.borrow().frappe_current_document_payload.as_ref().unwrap()["attributes"][0]["attribute"], "Length");
        assert_eq!(attribute_requests(), 2);
        let mut state = fixture.state.borrow_mut();
        state.frappe_current_document_payload = Some(json!({"doctype":"Item Attribute",
            "numeric_values":0,"item_attribute_values":[{"attribute_value":"Blue"}]}));
        assert!(edit_frappe_form_field(app, &mut state, "numeric_values", "Check", "1"));
        assert_eq!(state.frappe_current_document_payload.as_ref().unwrap()["item_attribute_values"], json!([]));
        assert_eq!(attribute_requests(), 2);
    });
}

#[test]
fn item_variant_views_open_the_filtered_list_and_report() {
    run_ui(|events| {
        let server = DeskServer::new(|request| {
            let body: Value = serde_json::from_str(&request.body).unwrap_or_default();
            match request.route.as_str() {
                "POST /api/method/frappe.desk.reportview.get" => {
                    assert_eq!(body["filters"], json!([["Item","variant_of","=","SHIRT"]]));
                    DeskReply::json(json!({"message":{"keys":["name"],"values":[["SHIRT-BL"]]}}))
                }
                "POST /api/method/frappe.client.get" if body["doctype"] == "Report" => DeskReply::json(json!({"message":{
                    "name":"Item Variant Details","ref_doctype":"Item","report_type":"Script Report",
                    "filters":[{"fieldname":"item","fieldtype":"MultiSelectList","options":"Item"}]
                }})),
                "POST /api/method/frappe.desk.query_report.run" => {
                    assert_eq!(body["report_name"], "Item Variant Details");
                    assert_eq!(body["filters"], json!({"item":["SHIRT"]}));
                    DeskReply::json(json!({"message":{"result":[],"columns":[]}}))
                }
                _ => DeskReply::json(json!({"message":{}})),
            }
        });
        for (action, endpoint) in [("Show Variants", ".reportview.get"), ("Variant Details Report", ".query_report.run")] {
            let fixture = template(&server.url);
            let app = &fixture.app;
            repaint_frappe_form(app, &mut fixture.state.borrow_mut());
            assert!(app.get_frappe_form_view_actions().iter().any(|label| label == action));
            app.invoke_frappe_action_selected(action.into());
            events.until(action, || server.requests.lock().unwrap().iter().any(|request| request.route.ends_with(endpoint)));
        }
    });
}

#[test]
fn item_variant_settings_options_and_template_save_use_desk_contracts() {
    use crate::frappe_core::form::save_frappe_form;
    assert_eq!(copy_field_options(
        &json!({"fields":[{"fieldname":"item_code","fieldtype":"Data"},
            {"fieldname":"stock_uom","fieldtype":"Link"}, {"fieldname":"description","label":"Description","fieldtype":"Text Editor"},
            {"fieldname":"supplier_items","fieldtype":"Table","no_copy":1}]}),
        &json!({"fields":[{"field_name":"stock_uom"}]})), ["", "Description (description)"]);
    run_ui(|events| {
        let server = DeskServer::new(|request| {
            if request.route.ends_with(".load.getdoc") &&
                serde_json::from_str::<Value>(&request.body).unwrap()["doctype"] == "Item Variant Settings"
            {
                assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(),
                    json!({"doctype":"Item Variant Settings","name":"Item Variant Settings"}));
                return DeskReply::json(json!({"docs":[{"doctype":"Item Variant Settings","name":"Item Variant Settings",
                    "fields":[{"doctype":"Variant Field","idx":1}]}]}));
            }
            if request.route.ends_with(".savedocs") {
                let args: std::collections::HashMap<_, _> =
                    reqwest::Url::parse(&format!("http://localhost/?{}", request.body)).unwrap()
                        .query_pairs().into_owned().collect();
                assert_eq!(args["action"], "Save");
                let doc: Value = serde_json::from_str(&args["doc"]).unwrap();
                assert_eq!((doc["has_variants"].clone(), doc["description"].as_str()), (json!(1), Some("New description")));
                return DeskReply::json(json!({"docs":[doc]}));
            }
            DeskReply::json(json!({"message":{}}))
        });
        let fixture = template(&server.url);
        let mut state = fixture.state.borrow_mut();
        state.frappe_current_document_payload.as_mut().unwrap()["description"] = json!("New description");
        state.frappe_form_dirty = true;
        save_frappe_form(&fixture.app, &mut state, &mut fixture.desk.borrow_mut());
        drop(state);
        events.until("saved template", || {
            let state = fixture.state.borrow();
            !state.frappe_form_dirty && state.frappe_current_document_payload.is_some()
        });
        assert_eq!(server.requests.lock().unwrap().iter().filter(|req| req.route.ends_with(".savedocs")).count(), 1);
        fixture.state.borrow_mut().frappe_metadata.insert("Item Variant Settings".into(), json!({"docs":[
            {"doctype":"DocType","name":"Item Variant Settings","issingle":1,
                "fields":[{"fieldname":"fields","fieldtype":"Table","options":"Variant Field"}]},
            {"doctype":"DocType","name":"Variant Field",
                "fields":[{"fieldname":"field_name","fieldtype":"Autocomplete","in_list_view":1}]}
        ]}));
        fixture.app.invoke_frappe_action_selected("Item Variant Settings".into());
        events.until("Item metadata available on the settings Single", || {
            fixture.state.borrow().desk_loads.form_extras.as_ref().is_some_and(|extras| extras.variant_settings_item_meta.is_some())
        });
        fixture.app.invoke_frappe_grid_open("fields".into(), 0);
        assert!(fixture.app.get_child_modal_fields().row_data(0).unwrap().select_options.iter()
            .any(|option| option == "Description (description)"));
        fixture.app.invoke_child_modal_field_edited("field_name".into(), "Description (description)".into());
        assert_eq!(fixture.state.borrow().frappe_current_document_payload.as_ref().unwrap()["fields"][0]["field_name"], "description");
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
                assert_eq!(fields["fieldname"], r#"["numeric_values","from_range","to_range","increment"]"#);
                match fields["filters"].as_str() {
                    "Color" => json!({"numeric_values":0}),
                    "Length" => json!({"numeric_values":1,"from_range":1,"to_range":2,"increment":0.5}),
                    attribute => panic!("unexpected attribute {attribute}"),
                }
            } else {
                let args: Value = serde_json::from_str(&request.body).unwrap_or_default();
                match request.route.as_str() {
                    "POST /api/method/frappe.client.get_list" if args["doctype"] == "Item Attribute Value" => {
                        assert_eq!(args, json!({"doctype":"Item Attribute Value", "filters":[["parent","=","Color"]],
                            "fields":["attribute_value"], "limit_page_length":0, "parent":"Item Attribute", "order_by":"idx"}));
                        json!([{"attribute_value":"Blue"}, {"attribute_value":"Red"}])
                    }
                    "POST /api/method/erpnext.controllers.item_variant.enqueue_multiple_variant_creation" => {
                        assert_eq!(args, json!({"item":"SHIRT", "args":{"Color":["Blue","Red"],"Length":["1","1.5"]},
                            "use_template_image":0}));
                        json!(4)
                    }
                    _ => Value::Null,
                }
            };
            DeskReply::json(json!({"message":message}))
        });
        let fixture = template(&server.url);
        {
            let mut state = fixture.state.borrow_mut();
            let doc = state.frappe_current_document_payload.as_mut().unwrap();
            doc["attributes"].as_array_mut().unwrap().push(json!({"attribute":"Length"}));
        }
        let app = &fixture.app;
        crate::runtime::services::alerts::install(app);
        app.invoke_frappe_action_selected("Multiple Variants".into());
        events.until("multiple variant dialog", || app.get_quick_entry_open());
        let fields = app.get_quick_entry_fields();
        let color = (0..fields.row_count()).find_map(|row| {
            let field = fields.row_data(row)?;
            (field.key == "0:0").then_some(field)
        }).unwrap();
        assert_eq!(color.label, "Blue");
        assert_eq!(color.fieldtype, "Pill Check");
        let length = (0..fields.row_count()).find_map(|row| {
            let field = fields.row_data(row)?;
            (field.key == "1").then_some(field)
        }).unwrap();
        assert_eq!(length.fieldtype, "Variant Number");
        assert_eq!(length.select_options.iter().map(|option| option.to_string()).collect::<Vec<_>>(), ["1", "1.5", "2"]);
        let length_field = || {
            let rows = app.get_quick_entry_fields();
            (0..rows.row_count()).find_map(|row| {
                let field = rows.row_data(row)?;
                (field.key == "1").then_some(field)
            }).unwrap()
        };
        let dialog_field = |key: &str| {
            let rows = app.get_quick_entry_fields();
            (0..rows.row_count()).find_map(|row| {
                let field = rows.row_data(row)?;
                (field.key == key).then_some(field)
            })
        };
        assert_eq!(app.get_quick_entry_prompt_action(), "Create Variants");
        app.invoke_quick_entry_field_edited("search:0".into(), "bl".into());
        assert!(dialog_field("0:0").is_some());
        assert!(dialog_field("0:1").is_none());
        app.invoke_quick_entry_field_edited("0:0".into(), "1".into());
        assert_eq!(dialog_field("search:0").unwrap().value, "");
        assert!(dialog_field("0:1").is_some());
        app.invoke_quick_entry_field_edited("0:1".into(), "1".into());
        assert_eq!(app.get_quick_entry_prompt_action(), "Make 2 Variants");
        app.invoke_quick_entry_field_edited("0:1".into(), "0".into());
        assert_eq!(app.get_quick_entry_prompt_action(), "Make 1 Variant");
        app.invoke_quick_entry_field_edited("0:1".into(), "1".into());
        app.invoke_quick_entry_field_edited("1".into(), "1..".into());
        assert_eq!(length_field().select_options.iter().count(), 0);
        app.invoke_quick_entry_field_edited("1".into(), "1, ".into());
        assert_eq!(length_field().select_options.iter().count(), 3);
        app.invoke_quick_entry_field_edited("choose:1".into(), "1.5".into());
        let length = length_field();
        assert_eq!(length.value, "1, 1.5");
        assert_eq!(length.select_options.iter().count(), 0);
        app.invoke_quick_entry_field_edited("1".into(), "1.25".into());
        app.invoke_quick_entry_save_clicked();
        assert!(app.get_quick_entry_error().contains("Length: remove invalid value(s) 1.25"));
        assert!(server.requests.lock().unwrap().iter().all(|request| !request.route.ends_with(".enqueue_multiple_variant_creation")));
        app.invoke_quick_entry_field_edited("1".into(), "1, 1.5, 1.5".into());
        assert_eq!(app.get_quick_entry_prompt_action(), "Make 4 Variants");
        app.invoke_quick_entry_save_clicked();
        events.until("variant creation feedback", || !app.get_quick_entry_open());
        assert_eq!(fixture.state.borrow().frappe_current_document, "SHIRT");
        assert!(server.requests.lock().unwrap().iter().any(|request| {
            request.route.ends_with(".enqueue_multiple_variant_creation")
        }));
        let alerts = app.global::<crate::Theme>().get_desk_alerts();
        assert!((0..alerts.row_count()).any(|row| {
            let alert = alerts.row_data(row).unwrap();
            alert.kind == "success" && alert.text == "4 variants created."
        }));
    });
}

#[test]
fn multiple_variant_values_filter_to_fifty_and_report_queued_creation() {
    run_ui(|events| {
        let server = DeskServer::new(|request| {
            let args: Value = serde_json::from_str(&request.body).unwrap_or_default();
            let message = match request.route.as_str() {
                "POST /api/method/frappe.client.get_list" if args["doctype"] == "Item Attribute Value" => {
                    json!((0..55).map(|index| json!({"attribute_value":format!("V{index:02}")})).collect::<Vec<_>>())
                }
                "POST /api/method/erpnext.controllers.item_variant.enqueue_multiple_variant_creation" => {
                    assert_eq!(args, json!({"item":"SHIRT", "args":{"Color":["V54"]}, "use_template_image":0}));
                    json!("queued")
                }
                _ => Value::Null,
            };
            DeskReply::json(json!({"message":message}))
        });
        let fixture = template(&server.url);
        let app = &fixture.app;
        crate::runtime::services::alerts::install(app);
        app.invoke_frappe_action_selected("Multiple Variants".into());
        events.until("multiple variant dialog", || app.get_quick_entry_open());
        let visible_choices = || {
            let rows = app.get_quick_entry_fields();
            (0..rows.row_count()).filter(|row| rows.row_data(*row).is_some_and(|field|
                field.key.as_str().contains(":") && !field.key.as_str().starts_with("search:"))).count()
        };
        assert_eq!(visible_choices(), 50);
        app.invoke_quick_entry_field_edited("search:0".into(), "v54".into());
        assert_eq!(visible_choices(), 1);
        app.invoke_quick_entry_field_edited("0:54".into(), "1".into());
        assert_eq!(visible_choices(), 51);
        assert_eq!(app.get_quick_entry_prompt_action(), "Make 1 Variant");
        app.invoke_quick_entry_save_clicked();
        events.until("queued variant creation feedback", || !app.get_quick_entry_open());
        let alerts = app.global::<crate::Theme>().get_desk_alerts();
        assert!((0..alerts.row_count()).any(|row| {
            let alert = alerts.row_data(row).unwrap();
            alert.kind == "warning" && alert.text == "Variant creation has been queued."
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

#[test]
fn ordinary_select_keeps_blank_option_while_variant_numbers_drop_it() {
    use slint::Model;
    let spec = |fieldtype: &str| crate::frappe_write::state::DialogFieldSpec {
        key: "target".into(),
        label: "Target".into(),
        value: String::new(),
        fieldtype: fieldtype.into(),
        options: "\nFG-1\nFG-2".into(),
        required: false,
        checked: false,
        read_only: false,
        description: String::new(),
    };
    let select = crate::frappe_core::integration::dialog_field_to_slint(&spec("Select"));
    assert_eq!(select.select_options.iter().map(|option| option.to_string()).collect::<Vec<_>>(), ["", "FG-1", "FG-2"]);
    assert_eq!(select.select_index, 0);
    let numbers = crate::frappe_core::integration::dialog_field_to_slint(&spec("Variant Number"));
    assert_eq!(numbers.select_options.iter().map(|option| option.to_string()).collect::<Vec<_>>(), ["FG-1", "FG-2"]);
}
