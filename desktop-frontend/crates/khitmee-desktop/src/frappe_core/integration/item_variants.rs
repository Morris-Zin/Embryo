use super::*;
use crate::frappe_core::form::frappe_truthy;
use crate::frappe_write::state::{DialogFieldSpec, QuickEntryState};
use serde_json::{json, Map, Value};

#[derive(Clone, Copy, PartialEq, Eq)]
enum VariantKind { Single, Multiple, Manufacturer }

enum AttributeValues {
    Choices(String, Vec<String>),
    Range(String, f64, f64, f64),
}

pub(super) struct VariantDialog {
    kind: VariantKind,
    values: Vec<AttributeValues>,
    fields: Vec<DialogFieldSpec>,
    existing: Option<String>,
}

pub(in crate::frappe_core) fn create_labels(doc: &Value) -> &'static [&'static str] {
    if frappe_truthy(doc.get("__islocal")) || !frappe_boolish(doc.get("has_variants")) {
        &[]
    } else if doc["variant_based_on"] == "Item Attribute" {
        &["Single Variant", "Multiple Variants"]
    } else {
        &["Variant"]
    }
}

pub(in crate::frappe_core) const VIEW_LABELS: &[&str] =
    &["Show Variants", "Item Variant Settings", "Variant Details Report"];

pub(super) fn copy_field_options(meta: &Value, doc: &Value) -> Vec<String> {
    let existing = doc["fields"].as_array().into_iter().flatten()
        .filter_map(|row| row["field_name"].as_str()).filter(|name| !name.is_empty());
    let available = frappe_fields(meta).iter().filter_map(|field| {
        let name = field["fieldname"].as_str()?;
        if matches!(name, "naming_series" | "item_code" | "item_name" | "published_in_website"
            | "standard_rate" | "opening_stock" | "image" | "variant_of" | "valuation_rate"
            | "barcodes" | "has_variants" | "attributes")
            || matches!(field["fieldtype"].as_str(), Some("HTML" | "Section Break" | "Column Break" | "Button" | "Read Only"))
            || frappe_boolish(field.get("no_copy"))
            || existing.clone().any(|selected| selected == name)
        {
            return None;
        }
        let label = field["label"].as_str().filter(|label| !label.is_empty()).unwrap_or(name);
        Some(format!("{label} ({name})"))
    });
    std::iter::once(String::new()).chain(available).collect()
}

pub(super) fn variant_settings_option_value(value: &str) -> String {
    let Some(inner) = value.strip_suffix(')') else { return value.into() };
    let Some((label, name)) = inner.rsplit_once(" (") else { return value.into() };
    if !label.is_empty() && !name.is_empty()
        && name.chars().all(|character| character.is_ascii_lowercase() || character.is_ascii_digit() || character == '_')
    {
        name.into()
    } else {
        value.into()
    }
}

pub(super) fn variant_settings_value(doc: &Value, table: &str, field: &str, value: &str) -> String {
    if doc["doctype"] != "Item Variant Settings" || table != "fields" || field != "field_name" {
        return value.into();
    }
    variant_settings_option_value(value)
}

pub(super) fn view(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers, action: &str) {
    if !state.frappe_current_document_payload.as_ref().is_some_and(|doc| !create_labels(doc).is_empty()) {
        return;
    }
    let template = state.frappe_current_document.clone();
    match action {
        "Show Variants" => open_filtered_list(app, state, desk, "Item", vec![json!(["Item", "variant_of", "=", template])]),
        "Item Variant Settings" => navigate_and_load(app, state, desk, Route::Form {
            doctype: action.into(), name: action.into(),
        }),
        "Variant Details Report" => {
            let name = "Item Variant Details";
            navigate_route(app, state, desk, Route::Report { name: name.into() });
            open_report_async(app, state, desk, name, ReportEntry::Query,
                Map::from_iter([("item".into(), json!(template))]));
        }
        _ => (),
    }
}

fn field(key: &str, label: &str, fieldtype: &str) -> DialogFieldSpec {
    DialogFieldSpec { key: key.into(), label: label.into(), fieldtype: fieldtype.into(),
        value: String::new(), options: String::new(), required: false, checked: false,
        read_only: false, description: String::new() }
}

fn attributes(doc: &Value) -> impl Iterator<Item = (&str, &Value)> {
    doc["attributes"].as_array().into_iter().flatten()
        .filter(|row| !frappe_boolish(row.get("disabled")))
        .filter_map(|row| Some((row["attribute"].as_str()?, row)))
}

fn number(value: &Value) -> f64 {
    value.as_f64().or_else(|| value.as_str()?.parse().ok()).unwrap_or_default()
}

fn range(spec: &Value) -> (f64, f64, f64) {
    (number(&spec["from_range"]), number(&spec["to_range"]), number(&spec["increment"]))
}

fn flt6(value: f64) -> f64 {
    (value * 1e6).round() / 1e6
}

fn numeric_text(value: f64) -> String {
    let value = flt6(value);
    if value == 0.0 { "0".into() } else { value.to_string() }
}

fn numeric_value(min: f64, max: f64, step: f64, text: &str) -> Option<f64> {
    let value = text.trim().parse::<f64>().ok().filter(|value| value.is_finite())?;
    let ratio = (value - min) / step;
    (min <= value && value <= max && step > 0.0 && (ratio.round() - ratio).abs() <= 1e-6).then_some(value)
}

// erpnext/stock/doctype/item/item.js numeric_suggestions
fn numeric_suggestions(min: f64, max: f64, step: f64, text: &str) -> Vec<String> {
    if step <= 0.0 || min > max {
        return Vec::new();
    }
    let text = text.trim();
    if text.is_empty() {
        let mut preview = Vec::new();
        let mut value = min;
        while value <= max && preview.len() < 50 {
            preview.push(numeric_text(value));
            value = flt6(value + step);
        }
        return preview;
    }
    numeric_value(min, max, step, text).map(|value| vec![numeric_text(value)]).unwrap_or_default()
}

pub(super) fn open(app: &AppWindow, state: &PilotState, desk: &mut FullDeskControllers, action: &str) {
    let Some(doc) = state.frappe_current_document_payload.clone() else { return };
    if state.frappe_current_document.is_empty() || desk.write.state.quick_entry.open
        || !create_labels(&doc).contains(&action)
    {
        return;
    }
    let kind = match action {
        "Single Variant" => VariantKind::Single,
        "Multiple Variants" => VariantKind::Multiple,
        _ => VariantKind::Manufacturer,
    };
    if kind == VariantKind::Multiple {
        let Some(client) = state.erp_client.clone() else { return };
        spawn_form_operation(app, desk, move || {
            let fields = multiple_fields(&client, &doc)?;
            Ok::<_, String>((doc, fields))
        }, move |app, _, desk, result| match result {
            Ok((doc, (fields, values))) => show(app, desk, kind, &doc, fields, values),
            Err(error) => show_alert(error, "red"),
        });
        return;
    }
    let fields = if kind == VariantKind::Manufacturer {
        let mut manufacturer = field("manufacturer", "Manufacturer", "Link");
        manufacturer.required = true;
        manufacturer.options = "Manufacturer".into();
        vec![manufacturer, field("manufacturer_part_no", "Manufacturer Part Number", "Data")]
    } else {
        attributes(&doc).map(|(attribute, spec)| {
            if !frappe_boolish(spec.get("numeric_values")) {
                let mut input = field(attribute, attribute, "Data");
                input.options = "Item Attribute Value".into();
                return input;
            }
            let (min, max, step) = range(spec);
            let integral = [min, max, step].iter().all(|value| value.fract() == 0.0);
            let mut input = field(attribute, attribute, if integral { "Int" } else { "Float" });
            input.description = format!("Min Value: {min}, Max Value: {max}, in Increments of: {step}");
            input
        }).collect()
    };
    show(app, desk, kind, &doc, fields, Vec::new());
}

fn multiple_fields(client: &ErpClient, doc: &Value) -> Result<(Vec<DialogFieldSpec>, Vec<AttributeValues>), String> {
    let mut fields = Vec::new();
    let mut values = Vec::new();
    for (attribute, _) in attributes(doc) {
        let index = values.len();
        let spec = client.get_method("frappe.client.get_value", &[
            ("doctype", "Item Attribute"), ("filters", attribute),
            ("fieldname", r#"["numeric_values","from_range","to_range","increment"]"#),
        ]).map_err(|error| friendly_message(error.as_ref()))?;
        if frappe_boolish(spec.get("numeric_values")) {
            let (min, max, step) = range(&spec);
            let mut input = field(&index.to_string(), attribute, "Variant Number");
            input.description = "Search values...".into();
            input.options = numeric_suggestions(min, max, step, "").join("\n");
            fields.push(input);
            values.push(AttributeValues::Range(attribute.into(), min, max, step));
        } else {
            let rows = client.post_method("frappe.client.get_list", &json!({
                "doctype":"Item Attribute Value", "filters":[["parent","=",attribute]],
                "fields":["attribute_value"], "limit_page_length":0, "parent":"Item Attribute", "order_by":"idx",
            })).map_err(|error| friendly_message(error.as_ref()))?;
            let choices: Vec<_> = rows.as_array().into_iter().flatten()
                .filter_map(|row| row["attribute_value"].as_str().map(str::to_owned)).collect();
            let mut search = field(&format!("search:{index}"), attribute, "Variant Search");
            search.description = "Search values...".into();
            fields.push(search);
            for (choice, value) in choices.iter().enumerate() {
                fields.push(field(&format!("{index}:{choice}"), value, "Pill Check"));
            }
            values.push(AttributeValues::Choices(attribute.into(), choices));
        }
    }
    Ok((fields, values))
}

fn show(app: &AppWindow, desk: &mut FullDeskControllers, kind: VariantKind, doc: &Value,
        mut fields: Vec<DialogFieldSpec>, values: Vec<AttributeValues>) {
    let mut draft = json!({});
    if kind != VariantKind::Manufacturer && frappe_truthy(doc.get("image")) {
        let image = field("use_template_image", "Create a variant with the template image.", "Check");
        if kind == VariantKind::Multiple { fields.insert(0, image); } else { fields.push(image); }
        draft["use_template_image"] = json!(0);
    }
    let base_fields = fields.clone();
    desk.item_variant_dialog = Some(VariantDialog { kind, values, fields: base_fields, existing: None });
    let title = if kind == VariantKind::Multiple { "Select Attribute Values" } else { "Create Variant" };
    desk.write.state.quick_entry = QuickEntryState {
        open: true, doctype: "Item".into(), title: title.into(), draft_doc: draft, fields, ..Default::default()
    };
    if kind == VariantKind::Multiple {
        let dialog = desk.item_variant_dialog.as_ref().unwrap();
        rebuild_multiple_fields(&mut desk.write.state.quick_entry, dialog);
    }
    edited(desk);
    sync_write_dialogs_to_ui(app, desk);
}

fn selections(values: &[AttributeValues], draft: &Value) -> Result<Value, String> {
    let mut selected = Map::<String, Value>::new();
    for (index, spec) in values.iter().enumerate() {
        let input = &draft[index.to_string()];
        let (attribute, choices) = match spec {
            AttributeValues::Choices(attribute, choices) => (attribute, choices.iter().enumerate()
                .filter(|(choice, _)| frappe_boolish(draft.get(format!("{index}:{choice}"))))
                .map(|(_, value)| json!(value)).collect()),
            AttributeValues::Range(attribute, min, max, step) => {
                let mut choices = Vec::new();
                for text in input.as_str().unwrap_or_default().split(',').map(str::trim).filter(|text| !text.is_empty()) {
                    let value = numeric_value(*min, *max, *step, text)
                        .ok_or_else(|| format!("{attribute}: remove invalid value(s) {text}"))?;
                    let value = json!(numeric_text(value));
                    if !choices.contains(&value) {
                        choices.push(value);
                    }
                }
                (attribute, choices)
            }
        };
        if !choices.is_empty() {
            selected.entry(attribute.to_owned()).or_insert_with(|| json!([]))
                .as_array_mut().unwrap().extend(choices);
        }
    }
    Ok(Value::Object(selected))
}

fn choice_key(key: &str) -> Option<(usize, usize)> {
    if key.starts_with("search:") || key.starts_with("choose:") {
        return None;
    }
    let (attribute, choice) = key.split_once(':')?;
    Some((attribute.parse().ok()?, choice.parse().ok()?))
}

fn draft_text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Bool(value)) => value.to_string(),
        _ => String::new(),
    }
}

// erpnext/stock/doctype/item/item.js filter_list
fn rebuild_multiple_fields(prompt: &mut QuickEntryState, dialog: &VariantDialog) {
    if dialog.kind != VariantKind::Multiple {
        return;
    }
    let mut matches = vec![0usize; dialog.values.len()];
    let mut fields = Vec::with_capacity(dialog.fields.len());
    for base in &dialog.fields {
        let mut field = base.clone();
        if let Some(current) = prompt.fields.iter().find(|current| current.key == field.key) {
            field.options = current.options.clone();
        }
        field.value = draft_text(prompt.draft_doc.get(&field.key));
        field.checked = frappe_boolish(prompt.draft_doc.get(&field.key));
        if let Some((attribute, _)) = choice_key(&field.key) {
            let query = prompt.draft_doc.get(format!("search:{attribute}"))
                .and_then(Value::as_str).unwrap_or_default().to_lowercase();
            if !field.checked {
                let matched = query.is_empty() || field.label.to_lowercase().contains(&query);
                if !matched || matches.get(attribute).copied().unwrap_or(50) >= 50 {
                    continue;
                }
                if let Some(count) = matches.get_mut(attribute) {
                    *count += 1;
                }
            }
        }
        fields.push(field);
    }
    prompt.fields = fields;
}

fn refresh_numeric_suggestions(prompt: &mut QuickEntryState, values: &[AttributeValues], index: usize, close: bool) {
    let Some(AttributeValues::Range(_, min, max, step)) = values.get(index) else { return };
    let key = index.to_string();
    let input = prompt.draft_doc.get(&key).and_then(Value::as_str).unwrap_or_default();
    let trailing = input.rsplit(',').next().unwrap_or(input);
    let options = if close { Vec::new() } else { numeric_suggestions(*min, *max, *step, trailing) };
    if let Some(field) = prompt.fields.iter_mut().find(|field| field.key == key) {
        field.options = options.join("\n");
    }
}

pub(super) fn edit(desk: &mut FullDeskControllers, key: &str, value: &str) {
    let choose = key.strip_prefix("choose:").and_then(|index| index.parse::<usize>().ok())
        .filter(|index| desk.item_variant_dialog.as_ref().is_some_and(|dialog|
            matches!(dialog.values.get(*index), Some(AttributeValues::Range(..)))));
    let prompt = &mut desk.write.state.quick_entry;
    if let Some(index) = choose {
        let input_key = index.to_string();
        let current = prompt.draft_doc.get(&input_key).and_then(Value::as_str).unwrap_or_default();
        let prefix = current.rsplit_once(',').map(|(head, _)| format!("{head}, ")).unwrap_or_default();
        prompt.update_field(&input_key, &format!("{prefix}{value}"));
    } else {
        prompt.update_field(key, value);
    }
    if let Some(dialog) = &desk.item_variant_dialog {
        if let Some(index) = choose {
            refresh_numeric_suggestions(prompt, &dialog.values, index, true);
        } else if let Ok(index) = key.parse::<usize>() {
            if matches!(dialog.values.get(index), Some(AttributeValues::Range(..))) {
                refresh_numeric_suggestions(prompt, &dialog.values, index, false);
            }
        }
        if key.starts_with("search:") || choice_key(key).is_some() {
            if let Some((attribute, _)) = choice_key(key) {
                if frappe_boolish(prompt.draft_doc.get(key)) {
                    prompt.update_field(&format!("search:{attribute}"), "");
                }
            }
            rebuild_multiple_fields(prompt, dialog);
        }
        prompt.error_message.clear();
    }
    edited(desk);
}

pub(super) fn edited(desk: &mut FullDeskControllers) {
    let Some(dialog) = &mut desk.item_variant_dialog else { return };
    let prompt = &mut desk.write.state.quick_entry;
    if dialog.kind != VariantKind::Multiple {
        dialog.existing = None;
        prompt.primary_action = "Create".into();
        return;
    }
    prompt.primary_action = match selections(&dialog.values, &prompt.draft_doc) {
        Ok(values) if values.as_object().is_some_and(Map::is_empty) => "Create Variants".into(),
        Ok(values) => {
            let count = values.as_object().into_iter().flat_map(Map::values)
                .filter_map(Value::as_array).map(Vec::len).fold(1usize, usize::saturating_mul);
            if count == 1 { "Make 1 Variant".into() } else { format!("Make {count} Variants") }
        }
        Err(_) => "Validate Values".into(),
    };
}

pub(super) fn is_attribute_search(desk: &FullDeskControllers, key: &str, target: &str) -> bool {
    target == "Item Attribute Value" && desk.item_variant_dialog.as_ref()
        .is_some_and(|dialog| dialog.kind == VariantKind::Single)
        && desk.write.state.quick_entry.open
        && desk.write.state.quick_entry.fields.iter().any(|field| field.key == key && field.options == target)
}

pub(super) fn submit(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers) -> bool {
    let Some(dialog) = &desk.item_variant_dialog else { return false };
    let prompt = &desk.write.state.quick_entry;
    if !prompt.open || prompt.busy || app.get_frappe_form_busy() {
        return true;
    }
    if let Some(existing) = dialog.existing.clone() {
        open_item(app, state, desk, existing);
        return true;
    }
    let template = state.frappe_current_document.clone();
    let kind = dialog.kind;
    let mut draft = prompt.draft_doc.clone();
    if let Some(fields) = draft.as_object_mut() {
        fields.retain(|_, value| !value.is_null() && value.as_str() != Some(""));
    }
    let args = match kind {
        VariantKind::Multiple => selections(&dialog.values, &draft),
        _ => Ok(draft.clone()),
    };
    let args = match args {
        Ok(args) if kind != VariantKind::Multiple || args.as_object().is_some_and(|map| {
            map.iter().any(|(key, value)| key != "use_template_image" && !value.is_null() && value.as_str() != Some(""))
        }) => args,
        Ok(_) => return prompt_error(app, desk, "Select at least one attribute value."),
        Err(error) => return prompt_error(app, desk, &error),
    };
    if kind == VariantKind::Manufacturer && !frappe_truthy(args.get("manufacturer")) {
        return prompt_error(app, desk, "Manufacturer is required.");
    }
    let Some(client) = state.erp_client.clone() else { return true };
    let image = draft.get("use_template_image").cloned();
    if spawn_form_operation(app, desk, move || {
        let call = |method: &str, args: &Value| client.post_method(
            &format!("erpnext.controllers.item_variant.{method}"), args,
        ).map_err(|error| friendly_message(error.as_ref()));
        match kind {
            VariantKind::Manufacturer => {
                let mut args = args;
                args["template"] = json!(template);
                call("get_variant", &args)
            }
            VariantKind::Single => {
                let variant = call("get_variant", &json!({"template":template, "args":args}))?;
                if frappe_truthy(Some(&variant)) && variant.is_string() {
                    return Ok(variant);
                }
                let mut request = json!({"item":template, "args":args});
                if let Some(image) = image { request["use_template_image"] = image; }
                call("create_variant", &request)
            }
            VariantKind::Multiple => {
                let mut request = json!({"item":template, "args":args});
                if let Some(image) = image { request["use_template_image"] = image; }
                call("enqueue_multiple_variant_creation", &request)
            }
        }
    }, move |app, state, desk, result| {
        desk.write.state.quick_entry.busy = false;
        match result {
            Ok(result) if kind == VariantKind::Multiple => {
                close(app, desk);
                if result == "queued" {
                    show_alert("Variant creation has been queued.", "orange");
                } else {
                    show_alert(format!("{result} variants created."), "green");
                }
            }
            Ok(result) if kind == VariantKind::Single && result.is_string() => {
                let name = result.as_str().unwrap();
                if let Some(dialog) = &mut desk.item_variant_dialog { dialog.existing = Some(name.into()); }
                desk.write.state.quick_entry.primary_action = "Open Variant".into();
                prompt_error(app, desk, &format!("Item Variant {name} already exists with same attributes"));
            }
            Ok(result) if kind == VariantKind::Single && result["doctype"] == "Item" => {
                let mut draft = result;
                draft["__islocal"] = json!(1);
                draft["__unsaved"] = json!(1);
                close(app, desk);
                super::desk_writes::open_new_form(app, state, desk, "Item".into(), Some(draft));
            }
            Ok(result) if kind == VariantKind::Manufacturer && result["doctype"] == "Item" => {
                match result["name"].as_str().filter(|name| !name.is_empty()) {
                    Some(name) => open_item(app, state, desk, name.into()),
                    None => { prompt_error(app, desk, "Desk did not return an Item Variant."); }
                }
            }
            Ok(_) => { prompt_error(app, desk, "Desk did not return an Item Variant."); }
            Err(error) => { prompt_error(app, desk, &error); }
        }
    }) {
        desk.write.state.quick_entry.busy = true;
        sync_write_dialogs_to_ui(app, desk);
    }
    true
}

fn prompt_error(app: &AppWindow, desk: &mut FullDeskControllers, message: &str) -> bool {
    desk.write.state.quick_entry.error_message = message.into();
    sync_write_dialogs_to_ui(app, desk);
    true
}

fn close(app: &AppWindow, desk: &mut FullDeskControllers) {
    desk.item_variant_dialog = None;
    desk.write.dismiss_link_popup();
    desk.write.state.quick_entry.close();
    sync_write_dialogs_to_ui(app, desk);
}

fn open_item(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers, name: String) {
    close(app, desk);
    dispatch_navigation_target(app, state, desk, WorkspaceNavigationTarget::DocumentForm { doctype:"Item".into(), name });
}

#[cfg(test)]
#[path = "item_variant_tests.rs"]
mod tests;
