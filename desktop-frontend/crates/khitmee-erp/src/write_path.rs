use crate::{compact_error, ErpClient, ErpError, ErpResult};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::error::Error;
use std::path::Path;
use std::time::Duration;

pub type WriteResult<T> = ErpResult<T>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkSearchOption {
    pub value: String,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentInfo {
    pub name: String,
    pub file_name: String,
    pub file_url: String,
    pub is_private: bool,
    pub file_size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommentInfo {
    pub name: String,
    pub owner: String,
    pub content: String,
    pub creation: String,
    pub comment_type: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssignmentInfo {
    pub owner: String,
    pub status: String,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DocInfoBundle {
    pub doc: Value,
    pub comments: Vec<CommentInfo>,
    pub attachments: Vec<AttachmentInfo>,
    pub assignments: Vec<AssignmentInfo>,
}

const SERVER_MANAGED_FIELDS: &[&str] = &[
    "creation",
    "modified",
    "modified_by",
    "owner",
    "idx",
    "_user_tags",
    "_comments",
    "_assign",
    "_liked_by",
    "__last_sync_on",
];

const CHILD_STRIP_FIELDS: &[&str] = &[
    "name",
    "parent",
    "creation",
    "modified",
    "modified_by",
    "owner",
];

pub fn value_is_truthy(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(num)) => num.as_i64().unwrap_or(0) != 0,
        Some(Value::String(text)) => matches!(text.trim(), "1" | "true" | "True" | "yes"),
        _ => false,
    }
}

pub fn extract_doctype_meta(raw: &Value, doctype: &str) -> Option<Value> {
    if let Some(docs) = raw.get("docs").and_then(Value::as_array) {
        if let Some(found) = docs.iter().find(|entry| {
            entry
                .get("name")
                .and_then(Value::as_str)
                .map(|name| name == doctype)
                .unwrap_or(false)
        }) {
            return Some(found.clone());
        }
        if let Some(first) = docs.first() {
            return Some(first.clone());
        }
    }
    if raw.is_object() && (raw.get("fields").is_some() || raw.get("issingle").is_some()) {
        return Some(raw.clone());
    }
    None
}

pub fn is_single_doctype(meta: &Value) -> bool {
    if value_is_truthy(meta.get("issingle")) {
        return true;
    }
    if let Some(first) = meta
        .get("docs")
        .and_then(Value::as_array)
        .and_then(|docs| docs.first())
    {
        return value_is_truthy(first.get("issingle"));
    }
    false
}

pub fn local_doc_name(doctype: &str, sequence: usize) -> String {
    let slug: String = doctype
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let compact = slug
        .split('-')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    format!("new-{}-{sequence}", if compact.is_empty() { "doc" } else { &compact })
}

pub fn collect_no_copy_fields(meta: &Value) -> Vec<String> {
    let Some(fields) = meta.get("fields").and_then(Value::as_array) else {
        return Vec::new();
    };
    fields
        .iter()
        .filter(|field| value_is_truthy(field.get("no_copy")))
        .filter_map(|field| field.get("fieldname").and_then(Value::as_str))
        .map(ToOwned::to_owned)
        .collect()
}

pub fn default_value_for_field(field: &Value) -> Option<Value> {
    let fieldtype = field
        .get("fieldtype")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if matches!(
        fieldtype,
        "Section Break" | "Column Break" | "Tab Break" | "HTML" | "Button" | "Heading"
    ) {
        return None;
    }
    if fieldtype == "Table" || fieldtype == "Table MultiSelect" {
        return Some(Value::Array(Vec::new()));
    }
    let raw_default = field.get("default").and_then(Value::as_str).map(str::trim);
    match fieldtype {
        "Check" => {
            let checked = matches!(raw_default, Some("1" | "true" | "True"));
            Some(json!(if checked { 1 } else { 0 }))
        }
        "Int" => raw_default
            .and_then(|raw| raw.parse::<i64>().ok())
            .map(|val| json!(val)),
        "Float" | "Currency" | "Percent" => raw_default
            .and_then(|raw| raw.parse::<f64>().ok())
            .map(|val| json!(val)),
        _ => raw_default
            .filter(|raw| !raw.is_empty())
            .map(|raw| Value::String(raw.to_owned())),
    }
}

pub fn build_new_doc(doctype: &str, meta: &Value, overrides: Option<&Value>) -> Value {
    let resolved_meta = extract_doctype_meta(meta, doctype).unwrap_or_else(|| meta.clone());
    let single = is_single_doctype(&resolved_meta);
    let mut doc = Map::new();
    doc.insert("doctype".to_owned(), Value::String(doctype.to_owned()));
    doc.insert(
        "name".to_owned(),
        Value::String(if single {
            doctype.to_owned()
        } else {
            local_doc_name(doctype, 1)
        }),
    );
    doc.insert("docstatus".to_owned(), json!(0));
    if !single {
        doc.insert("__islocal".to_owned(), json!(1));
    }
    doc.insert("__unsaved".to_owned(), json!(1));

    if let Some(fields) = resolved_meta.get("fields").and_then(Value::as_array) {
        for field in fields {
            let Some(fieldname) = field.get("fieldname").and_then(Value::as_str) else {
                continue;
            };
            if fieldname.is_empty() || doc.contains_key(fieldname) {
                continue;
            }
            if let Some(default_val) = default_value_for_field(field) {
                doc.insert(fieldname.to_owned(), default_val);
            }
        }
    }

    if let Some(override_map) = overrides.and_then(Value::as_object) {
        for (key, value) in override_map {
            doc.insert(key.clone(), value.clone());
        }
    }

    Value::Object(doc)
}

fn sanitize_child_tables_for_clone(doc: &mut Map<String, Value>) {
    for value in doc.values_mut() {
        let Some(rows) = value.as_array_mut() else {
            continue;
        };
        let is_child_table = rows
            .iter()
            .all(|row| row.as_object().map(|obj| obj.contains_key("doctype")).unwrap_or(false));
        if !is_child_table || rows.is_empty() {
            continue;
        }
        for (index, row) in rows.iter_mut().enumerate() {
            if let Some(obj) = row.as_object_mut() {
                for strip in CHILD_STRIP_FIELDS {
                    obj.remove(*strip);
                }
                obj.insert("idx".to_owned(), json!(index + 1));
                obj.insert("docstatus".to_owned(), json!(0));
                obj.insert("__islocal".to_owned(), json!(1));
                obj.insert("__unsaved".to_owned(), json!(1));
            }
        }
    }
}

pub fn build_amended_doc(doc: &Value) -> Value {
    let mut cloned = doc.as_object().cloned().unwrap_or_default();
    let doctype = cloned
        .get("doctype")
        .and_then(Value::as_str)
        .unwrap_or("Document")
        .to_owned();
    let original_name = cloned
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();

    for key in SERVER_MANAGED_FIELDS {
        cloned.remove(*key);
    }
    cloned.insert("doctype".to_owned(), Value::String(doctype.clone()));
    cloned.insert("name".to_owned(), Value::String(local_doc_name(&doctype, 1)));
    cloned.insert("docstatus".to_owned(), json!(0));
    cloned.insert("__islocal".to_owned(), json!(1));
    cloned.insert("__unsaved".to_owned(), json!(1));
    if !original_name.is_empty() {
        cloned.insert("amended_from".to_owned(), Value::String(original_name));
    }
    sanitize_child_tables_for_clone(&mut cloned);
    Value::Object(cloned)
}

pub fn build_duplicated_doc(doc: &Value, no_copy_fields: &[String]) -> Value {
    let mut cloned = doc.as_object().cloned().unwrap_or_default();
    let doctype = cloned
        .get("doctype")
        .and_then(Value::as_str)
        .unwrap_or("Document")
        .to_owned();

    for key in SERVER_MANAGED_FIELDS {
        cloned.remove(*key);
    }
    cloned.remove("amended_from");
    for field in no_copy_fields {
        cloned.remove(field);
    }
    if doctype == "Item" {
        cloned.remove("__onload");
        if let Some(code) = cloned.get("item_code").and_then(Value::as_str).map(str::to_owned) {
            for field in ["item_name", "description"] {
                if cloned.get(field).and_then(Value::as_str) == Some(code.as_str()) {
                    cloned.insert(field.to_owned(), Value::Null);
                }
            }
        }
    }
    cloned.insert("doctype".to_owned(), Value::String(doctype.clone()));
    cloned.insert("name".to_owned(), Value::String(local_doc_name(&doctype, 1)));
    cloned.insert("docstatus".to_owned(), json!(0));
    cloned.insert("__islocal".to_owned(), json!(1));
    cloned.insert("__unsaved".to_owned(), json!(1));
    sanitize_child_tables_for_clone(&mut cloned);
    Value::Object(cloned)
}

pub fn parse_link_search_results(payload: &Value) -> Vec<LinkSearchOption> {
    let items = payload
        .as_array()
        .or_else(|| payload.get("results").and_then(Value::as_array))
        .or_else(|| payload.get("message").and_then(Value::as_array));
    let Some(items) = items else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            if let Some(text) = item.as_str() {
                return Some(LinkSearchOption {
                    value: text.to_owned(),
                    description: String::new(),
                });
            }
            let value = item
                .get("value")
                .and_then(Value::as_str)
                .or_else(|| item.get("name").and_then(Value::as_str))?
                .to_owned();
            let description = item
                .get("description")
                .and_then(Value::as_str)
                .or_else(|| item.get("label").and_then(Value::as_str))
                .unwrap_or_default()
                .to_owned();
            Some(LinkSearchOption { value, description })
        })
        .collect()
}

pub fn parse_attachment_info(item: &Value) -> Option<AttachmentInfo> {
    let file_url = item
        .get("file_url")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let file_name = item
        .get("file_name")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .or_else(|| {
            file_url
                .rsplit('/')
                .next()
                .filter(|part| !part.is_empty())
                .map(ToOwned::to_owned)
        })
        .unwrap_or_default();
    let name = item
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(&file_name)
        .to_owned();
    if name.is_empty() && file_name.is_empty() && file_url.is_empty() {
        return None;
    }
    Some(AttachmentInfo {
        name,
        file_name,
        file_url,
        is_private: value_is_truthy(item.get("is_private")),
        file_size: item
            .get("file_size")
            .and_then(Value::as_u64)
            .unwrap_or(0),
    })
}

pub fn parse_docinfo_bundle(payload: &Value) -> DocInfoBundle {
    let doc = payload
        .get("docs")
        .and_then(Value::as_array)
        .and_then(|docs| docs.first())
        .cloned()
        .unwrap_or_else(|| payload.clone());

    let docinfo = payload.get("docinfo");

    let comments = docinfo
        .and_then(|info| info.get("comments"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| CommentInfo {
                    name: item
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    owner: item
                        .get("comment_by")
                        .and_then(Value::as_str)
                        .or_else(|| item.get("owner").and_then(Value::as_str))
                        .unwrap_or_default()
                        .to_owned(),
                    content: item
                        .get("content")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    creation: item
                        .get("creation")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    comment_type: item
                        .get("comment_type")
                        .and_then(Value::as_str)
                        .unwrap_or("Comment")
                        .to_owned(),
                })
                .collect()
        })
        .unwrap_or_default();

    let attachments = docinfo
        .and_then(|info| info.get("attachments"))
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(parse_attachment_info).collect())
        .unwrap_or_default();

    let assignments = docinfo
        .and_then(|info| info.get("assignments"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| AssignmentInfo {
                    owner: item
                        .get("owner")
                        .and_then(Value::as_str)
                        .or_else(|| item.get("allocated_to").and_then(Value::as_str))
                        .unwrap_or_default()
                        .to_owned(),
                    status: item
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("Open")
                        .to_owned(),
                    description: item
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                })
                .collect()
        })
        .unwrap_or_default();

    DocInfoBundle {
        doc,
        comments,
        attachments,
        assignments,
    }
}

fn sanitize_header_token(input: &str) -> String {
    input
        .chars()
        .filter(|ch| *ch != '"' && *ch != '\r' && *ch != '\n')
        .collect()
}

pub fn build_multipart_upload_body(
    boundary: &str,
    file_name: &str,
    file_bytes: &[u8],
    doctype: &str,
    docname: &str,
    is_private: bool,
    fieldname: Option<&str>,
) -> Vec<u8> {
    let mut body = Vec::with_capacity(file_bytes.len() + 512);
    let safe_file_name = sanitize_header_token(file_name);

    let mut append_field = |name: &str, value: &str| {
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(
            format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes(),
        );
        body.extend_from_slice(value.as_bytes());
        body.extend_from_slice(b"\r\n");
    };

    if !doctype.is_empty() { append_field("doctype", doctype); }
    if !docname.is_empty() { append_field("docname", docname); }
    append_field("is_private", if is_private { "1" } else { "0" });
    if doctype.is_empty() {
        append_field("folder", "Home");
        append_field("total_file_size", &file_bytes.len().to_string());
    } else {
        append_field("folder", "Home/Attachments");
    }
    if let Some(field) = fieldname.filter(|value| !value.trim().is_empty()) {
        append_field("fieldname", field);
    }

    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        format!(
            "Content-Disposition: form-data; name=\"file\"; filename=\"{safe_file_name}\"\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(b"Content-Type: application/octet-stream\r\n\r\n");
    body.extend_from_slice(file_bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

impl ErpClient {
    fn post_form_method(
        &self,
        endpoint: &str,
        args: &[(&str, &str)],
    ) -> WriteResult<Value> {
        Self::decode_method_response(self.send_form_method(endpoint, args)?)
    }

    fn send_form_method(&self, endpoint: &str, args: &[(&str, &str)]) -> WriteResult<reqwest::blocking::Response> {
        let mut request = self
            .http_client()
            .post(format!("{}/api/method/{endpoint}", self.base_url()))
            .form(args);
        if matches!(endpoint, "frappe.desk.form.save.savedocs" | "frappe.desk.form.save.cancel") {
            request = request.timeout(Duration::from_secs(90));
        }
        if let Some(token) = self.csrf_token() {
            request = request.header("X-Frappe-CSRF-Token", token);
        }
        Ok(request.send()?)
    }

    pub fn load_doc_with_info(&self, doctype: &str, name: &str) -> WriteResult<DocInfoBundle> {
        let payload = self.post_method(
            "frappe.desk.form.load.getdoc",
            &json!({
                "doctype": doctype,
                "name": name,
            }),
        )?;
        Ok(parse_docinfo_bundle(&payload))
    }

    pub fn load_single_doc(&self, doctype: &str) -> WriteResult<DocInfoBundle> {
        self.load_doc_with_info(doctype, doctype)
    }

    pub fn save_docs(&self, doc: &Value, action: &str) -> WriteResult<Value> {
        self.savedocs(doc, action)
    }

    pub fn savedocs(&self, doc: &Value, action: &str) -> WriteResult<Value> {
        self.savedocs_with_feedback(doc, action).map(|(saved, _)| saved)
    }

    pub fn savedocs_with_feedback(&self, doc: &Value, action: &str) -> WriteResult<(Value, Value)> {
        let payload = self.post_form_method(
            "frappe.desk.form.save.savedocs",
            &[("doc", &doc.to_string()), ("action", action)],
        )?;
        let feedback = payload.get("_server_messages").map(|messages| json!({"_server_messages":messages})).unwrap_or_default();
        let saved = payload
            .get("docs")
            .and_then(Value::as_array)
            .and_then(|docs| docs.first())
            .cloned()
            .unwrap_or(payload);
        Ok((saved, feedback))
    }

    pub fn cancel_form_document(
        &self,
        doctype: &str,
        name: &str,
        workflow: Option<(&str, &str)>,
    ) -> WriteResult<Value> {
        let mut args = vec![("doctype", doctype), ("name", name)];
        if let Some((fieldname, value)) = workflow {
            args.extend([("workflow_state_fieldname", fieldname), ("workflow_state", value)]);
        }
        self.post_form_method("frappe.desk.form.save.cancel", &args)
    }

    pub fn save_single_doc(&self, doc: &Value) -> WriteResult<Value> {
        let mut prepared = doc.clone();
        if let Some(obj) = prepared.as_object_mut() {
            if let Some(doctype) = obj
                .get("doctype")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
            {
                obj.insert("name".to_owned(), Value::String(doctype));
            }
        }
        self.save_docs(&prepared, "Save")
    }

    pub fn initialize_new_doc(
        &self,
        doctype: &str,
        overrides: Option<&Value>,
    ) -> WriteResult<Value> {
        let meta = self.doctype_metadata(doctype)?;
        Ok(build_new_doc(doctype, &meta, overrides))
    }

    pub fn save_new_doc(&self, doc: &Value) -> WriteResult<Value> {
        let mut prepared = doc.clone();
        if let Some(obj) = prepared.as_object_mut() {
            obj.entry("docstatus".to_owned()).or_insert_with(|| json!(0));
            obj.insert("__islocal".to_owned(), json!(1));
        }
        self.save_docs(&prepared, "Save")
    }

    pub fn search_link(
        &self,
        doctype: &str,
        txt: &str,
        reference_doctype: Option<&str>,
        filters: Option<&Value>,
        page_length: usize,
    ) -> WriteResult<Vec<LinkSearchOption>> {
        let mut payload = Map::new();
        payload.insert("doctype".to_owned(), Value::String(doctype.to_owned()));
        payload.insert("txt".to_owned(), Value::String(txt.to_owned()));
        payload.insert(
            "page_length".to_owned(),
            json!(page_length.clamp(1, 100)),
        );
        if let Some(reference) = reference_doctype.filter(|val| !val.trim().is_empty()) {
            payload.insert(
                "reference_doctype".to_owned(),
                Value::String(reference.to_owned()),
            );
        }
        if let Some(filter_val) = filters {
            payload.insert("filters".to_owned(), filter_val.clone());
        }
        let response =
            self.post_method("frappe.desk.search.search_link", &Value::Object(payload))?;
        Ok(parse_link_search_results(&response))
    }

    pub fn search_form_link(&self, payload: &Value) -> WriteResult<Vec<LinkSearchOption>> {
        const METHOD: &str = "frappe.desk.search.search_link";
        let filters_fit = payload.get("filters").is_none_or(|filters| {
            filters.to_string().encode_utf16().count() * 13 <= 20_000
        });
        let args: Vec<_> = payload.as_object().into_iter().flatten().map(|(key, value)| {
            (key, value.as_str().map(str::to_owned).unwrap_or_else(|| value.to_string()))
        }).collect();
        let pairs: Vec<_> = args.iter().map(|(key, value)| (key.as_str(), value.as_str())).collect();
        let response = if payload["txt"] == "" && filters_fit {
            self.get_method(METHOD, &pairs)?
        } else {
            self.post_form_method(METHOD, &pairs)?
        };
        Ok(parse_link_search_results(&response))
    }

    pub fn validate_link_and_fetch(
        &self,
        doctype: &str,
        name: &str,
        reference: &str,
        fields: &[&str],
    ) -> WriteResult<Value> {
        let fields = serde_json::to_string(fields)?;
        self.post_form_method("frappe.client.validate_link_and_fetch", &[
            ("doctype", doctype),
            ("docname", name),
            ("reference_doctype", reference),
            ("fields_to_fetch", &fields),
        ])
    }

    pub fn validate_form_link(&self, request: &Value, fields: &[&str]) -> WriteResult<Value> {
        let args: Vec<_> = request.as_object().into_iter().flatten().map(|(key, value)| {
            (key.as_str(), value.as_str().map(str::to_owned).unwrap_or_else(|| value.to_string()))
        }).collect();
        let fields_json = serde_json::to_string(fields)?;
        let mut pairs: Vec<_> = args.iter().map(|(key, value)| (*key, value.as_str())).collect();
        pairs.push(("docname", request["txt"].as_str().unwrap_or_default()));
        pairs.push(("fields_to_fetch", &fields_json));
        let method = "frappe.client.validate_link_and_fetch";
        if fields.is_empty() {
            self.get_method(method, &pairs)
        } else {
            self.post_form_method(method, &pairs)
        }
    }

    pub fn update_draft_from_document_method(&self, doc: &Value, method: &str) -> WriteResult<Value> {
        let result = self.post_form_method("run_doc_method", &[("method", method), ("docs", &doc.to_string()), ("args", "")])?;
        result["docs"].as_array().into_iter().flatten().find(|record| {
            record["doctype"] == doc["doctype"] && record["name"] == doc["name"]
        }).cloned().ok_or_else(|| Box::new(ErpError(format!("{method} did not return the draft document"))).into())
    }

    pub fn call_document_method(&self, doc: &Value, method: &str, args: &Value) -> WriteResult<Value> {
        let doc = doc.to_string();
        let args_json = args.to_string();
        let mut form = vec![("method", method), ("docs", doc.as_str())];
        if !args.is_null() {
            form.push(("args", args_json.as_str()));
        }
        self.post_form_method("run_doc_method", &form)
    }

    pub fn call_desk_document_method(&self, doc: &Value, method: &str, args: &Value) -> WriteResult<Value> {
        let doc = doc.to_string();
        let args_json = args.to_string();
        let fields: Vec<_> = args.as_object().into_iter().flatten()
            .map(|(key, value)| (key.as_str(), value.to_string())).collect();
        let mut form = vec![("method", method), ("docs", doc.as_str())];
        if !args.is_null() {
            form.push(("args", args_json.as_str()));
            form.extend(fields.iter().map(|(key, value)| (*key, value.as_str())));
        }
        Self::decode_method_body(self.send_form_method("run_doc_method", &form)?)
    }

    pub fn process_transaction_item(
        &self,
        doc: &Value,
        parentfield: &str,
        index: usize,
    ) -> WriteResult<Option<Value>> {
        let args = json!({
            "item_idx": index,
            "reset_item_details": true,
            "parentfield": parentfield,
        }).to_string();
        let payload = self.post_form_method("run_doc_method", &[
            ("method", "process_item_selection"),
            ("docs", &doc.to_string()),
            ("args", &args),
        ])?;
        Ok(payload["docs"].as_array().and_then(|docs| docs.first()).cloned())
    }

    pub fn apply_shipping_rule(&self, doc: &Value) -> WriteResult<Option<Value>> {
        let payload = self.call_document_method(doc, "apply_shipping_rule", &Value::Null)?;
        Ok(payload["docs"].as_array().and_then(|docs| docs.first()).cloned())
    }

    pub fn preview_transaction_item_edit(
        &self,
        doc: &Value,
        index: usize,
        field: &str,
    ) -> WriteResult<Value> {
        self.post_method(
            "khitmee_ops.api.transaction_preview.recalculate",
            &json!({"document": doc, "item_idx": index, "field": field}),
        )
    }

    pub fn preview_transaction_items(&self, doc: &Value) -> WriteResult<Value> {
        self.post_method(
            "khitmee_ops.api.transaction_preview.recalculate",
            &json!({"document": doc, "field": "items"}),
        )
    }

    pub fn delete_document(&self, doctype: &str, name: &str) -> WriteResult<Value> {
        self.post_method(
            "frappe.client.delete",
            &json!({
                "doctype": doctype,
                "name": name,
            }),
        )
    }

    pub fn amend_document(&self, doc: &Value) -> WriteResult<Value> {
        let amended = build_amended_doc(doc);
        self.save_docs(&amended, "Save")
    }

    pub fn duplicate_document(&self, doc: &Value, meta: Option<&Value>) -> WriteResult<Value> {
        let no_copy = meta.map(collect_no_copy_fields).unwrap_or_default();
        let duplicated = build_duplicated_doc(doc, &no_copy);
        self.save_docs(&duplicated, "Save")
    }

    pub fn add_comment(
        &self,
        reference_doctype: &str,
        reference_name: &str,
        content: &str,
        comment_email: &str,
        comment_by: &str,
    ) -> WriteResult<Value> {
        self.post_form_method(
            "frappe.desk.form.utils.add_comment",
            &[
                ("reference_doctype", reference_doctype),
                ("reference_name", reference_name),
                ("content", content),
                ("comment_email", comment_email),
                ("comment_by", comment_by),
            ],
        )
    }

    pub fn add_tag(&self, doctype: &str, name: &str, tag: &str) -> WriteResult<Value> {
        self.post_form_method(
            "frappe.desk.doctype.tag.tag.add_tag",
            &[("tag", tag), ("dt", doctype), ("dn", name)],
        )
    }

    pub fn delete_comment(&self, name: &str) -> WriteResult<Value> {
        self.post_form_method("frappe.client.delete", &[("doctype", "Comment"), ("name", name)])
    }

    pub fn remove_tag(&self, doctype: &str, name: &str, tag: &str) -> WriteResult<Value> {
        self.post_form_method(
            "frappe.desk.doctype.tag.tag.remove_tag",
            &[("tag", tag), ("dt", doctype), ("dn", name)],
        )
    }

    pub fn assign_to_add(
        &self,
        doctype: &str,
        name: &str,
        assign_to: &[String],
        description: &str,
    ) -> WriteResult<Value> {
        self.assign_to(doctype, name, assign_to, description, false)
    }

    pub fn assign_to(
        &self,
        doctype: &str,
        name: &str,
        assign_to: &[String],
        description: &str,
        assign_to_me: bool,
    ) -> WriteResult<Value> {
        let serialized_users = serde_json::to_string(assign_to)?;
        self.post_form_method(
            "frappe.desk.form.assign_to.add",
            &[
                ("assign_to_me", if assign_to_me { "1" } else { "0" }),
                ("assign_to", &serialized_users),
                ("description", description),
                ("doctype", doctype),
                ("name", name),
                ("bulk_assign", "false"),
                ("re_assign", "false"),
            ],
        )
    }

    pub fn assign_to_remove(
        &self,
        doctype: &str,
        name: &str,
        assign_to: &str,
    ) -> WriteResult<Value> {
        self.post_method(
            "frappe.desk.form.assign_to.remove",
            &json!({
                "doctype": doctype,
                "name": name,
                "assign_to": assign_to,
            }),
        )
    }

    pub fn list_attachments(&self, doctype: &str, name: &str) -> WriteResult<Vec<AttachmentInfo>> {
        let payload = self.post_method(
            "frappe.client.get_list",
            &json!({
                "doctype": "File",
                "fields": ["name", "file_name", "file_url", "is_private", "file_size"],
                "filters": {
                    "attached_to_doctype": doctype,
                    "attached_to_name": name,
                },
                "order_by": "creation desc",
                "limit_page_length": 100,
            }),
        )?;
        let items = payload
            .as_array()
            .map(|entries| entries.iter().filter_map(parse_attachment_info).collect())
            .unwrap_or_default();
        Ok(items)
    }

    pub fn upload_file_bytes(
        &self,
        doctype: &str,
        docname: &str,
        file_name: &str,
        bytes: &[u8],
        is_private: bool,
        fieldname: Option<&str>,
    ) -> WriteResult<AttachmentInfo> {
        let boundary = "----KhitmeeDesktopUploadBoundary987654321";
        let body = build_multipart_upload_body(
            boundary,
            file_name,
            bytes,
            doctype,
            docname,
            is_private,
            fieldname,
        );
        let mut request = self
            .http_client()
            .post(format!("{}/api/method/upload_file", self.base_url()))
            .header(
                "Content-Type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(body);
        if let Some(token) = self.csrf_token() {
            request = request.header("X-Frappe-CSRF-Token", token);
        }
        let response = request.send()?;
        let status = response.status();
        let parsed = response
            .json::<Value>()
            .unwrap_or_else(|_| json!({"error": "non-json ERP upload response"}));
        if !status.is_success() {
            return Err(Box::new(ErpError(compact_error(&parsed))));
        }
        let message = parsed.get("message").unwrap_or(&parsed);
        parse_attachment_info(message).ok_or_else(|| {
            Box::new(ErpError(
                "ERP upload_file succeeded without attachment metadata".to_owned(),
            )) as Box<dyn Error + Send + Sync>
        })
    }

    pub fn upload_file_path(
        &self,
        doctype: &str,
        docname: &str,
        path: &Path,
        is_private: bool,
        fieldname: Option<&str>,
    ) -> WriteResult<AttachmentInfo> {
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| {
                Box::new(ErpError(format!(
                    "invalid attachment file path: {}",
                    path.display()
                ))) as Box<dyn Error + Send + Sync>
            })?;
        let bytes = std::fs::read(path)?;
        self.upload_file_bytes(doctype, docname, file_name, &bytes, is_private, fieldname)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, RwLock};
    use std::time::Duration;

    fn capture_form_post(
        endpoint: &str,
        response: Value,
        send: impl FnOnce(&ErpClient) -> WriteResult<Value>,
    ) -> (Map<String, Value>, Value) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let request_line = format!("POST /api/method/{endpoint} HTTP/1.1\r\n");
        let server = std::thread::spawn(move || {
            let (socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut reader = BufReader::new(socket);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line, request_line);
            let mut headers = String::new();
            loop {
                line.clear();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                headers.push_str(&line.to_ascii_lowercase());
            }
            assert!(headers.contains("content-type: application/x-www-form-urlencoded"));
            assert!(headers.contains("x-frappe-csrf-token: test-csrf"));
            let length: usize = headers.lines().find_map(|line| {
                line.strip_prefix("content-length: ").and_then(|length| length.parse().ok())
            }).unwrap();
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let body = String::from_utf8(body).unwrap();
            let parsed = reqwest::Url::parse(&format!("http://localhost/?{body}")).unwrap();
            let args = parsed.query_pairs().map(|(key, value)| {
                (key.into_owned(), Value::String(value.into_owned()))
            }).collect();
            let response = response.to_string();
            write!(
                reader.get_mut(),
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                response.len()
            ).unwrap();
            args
        });
        let client = ErpClient {
            base_url,
            username: String::new(),
            client: reqwest::blocking::Client::builder().no_proxy()
                .timeout(Duration::from_secs(5)).build().unwrap(),
            csrf_token: Arc::new(RwLock::new(Some("test-csrf".to_owned()))),
            session_cookies: None,
            sysdefaults_cache: Arc::new(RwLock::new(None)),
        };
        let result = send(&client);
        (server.join().unwrap(), result.unwrap())
    }

    #[test]
    fn desk_savedocs_posts_serialized_document_and_action() {
        let doc = json!({"doctype":"Item","name":"A+B","description":"Blue & white"});
        let saved = json!({"doctype":"Item","name":"A+B","modified":"2026-12-02"});
        for action in ["Save", "Submit", "Cancel"] {
            let (args, response) = capture_form_post(
                "frappe.desk.form.save.savedocs",
                json!({"docs":[saved]}),
                |client| client.savedocs(&doc, action),
            );
            assert_eq!(Value::Object(args), json!({"doc":doc.to_string(),"action":action}));
            assert_eq!(response, saved);
        }
    }

    #[test]
    fn validates_link_and_returns_the_unwrapped_fields() {
        let expected = json!({"name":"Baby Care","description":"Catalog group"});
        let (args, validated) = capture_form_post(
            "frappe.client.validate_link_and_fetch",
            json!({"message":expected}),
            |client| client.validate_link_and_fetch("Item Group", "Baby Care", "Item", &["description"]),
        );
        assert_eq!(args["fields_to_fetch"], "[\"description\"]");
        assert_eq!(args["reference_doctype"], "Item");
        assert_eq!(validated, expected);
    }

    #[test]
    fn desk_cancel_posts_document_identity_and_optional_workflow_state() {
        let (args, _) = capture_form_post(
            "frappe.desk.form.save.cancel", json!({}),
            |client| client.cancel_document("Stock Entry", "TEST-ENTRY"),
        );
        assert_eq!(Value::Object(args), json!({"doctype":"Stock Entry","name":"TEST-ENTRY"}));
        let (args, _) = capture_form_post(
            "frappe.desk.form.save.cancel", json!({}),
            |client| client.cancel_form_document(
                "Stock Entry", "TEST-ENTRY", Some(("workflow_state", "Cancelled")),
            ),
        );
        assert_eq!(Value::Object(args), json!({
            "doctype":"Stock Entry","name":"TEST-ENTRY",
            "workflow_state_fieldname":"workflow_state","workflow_state":"Cancelled"
        }));
    }
    #[test]
    fn desk_tags_use_tag_dt_and_dn() {
        for (method, add) in [("add_tag", true), ("remove_tag", false)] {
            let (args, _) = capture_form_post(
                &format!("frappe.desk.doctype.tag.tag.{method}"), json!({}),
                |client| if add {
                    client.add_tag("Item", "A+B", "Blue & white")
                } else {
                    client.remove_tag("Item", "A+B", "Blue & white")
                },
            );
            assert_eq!(Value::Object(args), json!({"tag":"Blue & white","dt":"Item","dn":"A+B"}));
        }
    }

    #[test]
    fn desk_comment_posts_editor_html_and_author() {
        let content = r#"<div class="ql-editor read-mode"><p>Blue &amp; white</p></div>"#;
        let (args, response) = capture_form_post(
            "frappe.desk.form.utils.add_comment", json!({"message":{"name":"probe"}}),
            |client| client.add_comment("Item", "A+B", content, "user@example.com", "User Name"),
        );
        assert_eq!(Value::Object(args), json!({
            "reference_doctype":"Item","reference_name":"A+B","content":content,
            "comment_email":"user@example.com","comment_by":"User Name"
        }));
        assert_eq!(response["name"], "probe");
    }

    #[test]
    fn desk_comment_deletion_posts_comment_identity() {
        let (args, _) = capture_form_post(
            "frappe.client.delete", json!({}),
            |client| client.delete_comment("probe"),
        );
        assert_eq!(Value::Object(args), json!({"doctype":"Comment","name":"probe"}));
    }

    #[test]
    fn desk_assignment_posts_json_user_array_and_dialog_flags() {
        let (args, _) = capture_form_post(
            "frappe.desk.form.assign_to.add", json!({"message":[]}),
            |client| client.assign_to("Item", "A+B", &["user@example.com".to_owned()], "Follow up", true),
        );
        assert_eq!(Value::Object(args), json!({
            "assign_to_me":"1","assign_to":"[\"user@example.com\"]","description":"Follow up",
            "doctype":"Item","name":"A+B","bulk_assign":"false","re_assign":"false"
        }));
    }

    #[test]
    fn single_doctype_detection_handles_nested_and_flat_meta() {
        assert!(is_single_doctype(&json!({"name": "Stock Settings", "issingle": 1})));
        assert!(is_single_doctype(&json!({"docs": [{"name": "Stock Settings", "issingle": 1}]})));
        assert!(!is_single_doctype(&json!({"docs": [{"name": "Item", "issingle": 0}]})));
    }

    #[test]
    fn build_new_doc_populates_defaults_and_overrides() {
        let meta = json!({
            "docs": [{
                "name": "ToDo",
                "issingle": 0,
                "fields": [
                    {"fieldname": "status", "fieldtype": "Select", "default": "Open"},
                    {"fieldname": "priority", "fieldtype": "Data", "default": "Medium"},
                    {"fieldname": "is_active", "fieldtype": "Check", "default": "1"},
                    {"fieldname": "qty", "fieldtype": "Int", "default": "5"},
                    {"fieldname": "rate", "fieldtype": "Currency", "default": "12.5"},
                    {"fieldname": "items", "fieldtype": "Table"},
                    {"fieldname": "sec_1", "fieldtype": "Section Break"}
                ]
            }]
        });
        let doc = build_new_doc(
            "ToDo",
            &meta,
            Some(&json!({"description": "Follow up", "qty": 9})),
        );
        assert_eq!(doc["doctype"], "ToDo");
        assert_eq!(doc["name"], "new-todo-1");
        assert_eq!(doc["docstatus"], 0);
        assert_eq!(doc["__islocal"], 1);
        assert_eq!(doc["status"], "Open");
        assert_eq!(doc["priority"], "Medium");
        assert_eq!(doc["is_active"], 1);
        assert_eq!(doc["qty"], 9);
        assert_eq!(doc["rate"], 12.5);
        assert_eq!(doc["items"], json!([]));
        assert_eq!(doc["description"], "Follow up");
        assert!(doc.get("sec_1").is_none());
    }

    #[test]
    fn build_new_single_doc_sets_name_equal_to_doctype() {
        let meta = json!({"name": "Global Defaults", "issingle": 1, "fields": []});
        let doc = build_new_doc("Global Defaults", &meta, None);
        assert_eq!(doc["name"], "Global Defaults");
        assert!(doc.get("__islocal").is_none());
    }

    #[test]
    fn amend_and_duplicate_reset_identity_and_child_rows() {
        let source = json!({
            "doctype": "Voucher",
            "name": "VCH-0001",
            "docstatus": 2,
            "creation": "2026-01-01 10:00:00",
            "modified": "2026-01-02 10:00:00",
            "owner": "Administrator",
            "posting_date": "2026-01-01",
            "secret_code": "DO-NOT-COPY",
            "lines": [
                {
                    "doctype": "Voucher Line",
                    "name": "row-1",
                    "parent": "VCH-0001",
                    "idx": 5,
                    "docstatus": 2,
                    "item": "ITEM-1"
                }
            ]
        });

        let amended = build_amended_doc(&source);
        assert_eq!(amended["amended_from"], "VCH-0001");
        assert_eq!(amended["docstatus"], 0);
        assert_eq!(amended["__islocal"], 1);
        assert_eq!(amended["name"], "new-voucher-1");
        assert!(amended.get("creation").is_none());
        assert_eq!(amended["lines"][0]["idx"], 1);
        assert_eq!(amended["lines"][0]["__islocal"], 1);
        assert!(amended["lines"][0].get("name").is_none());
        assert!(amended["lines"][0].get("parent").is_none());

        let dup = build_duplicated_doc(&source, &[String::from("secret_code")]);
        assert!(dup.get("amended_from").is_none());
        assert!(dup.get("secret_code").is_none());
        assert_eq!(dup["docstatus"], 0);
        assert_eq!(dup["__islocal"], 1);
        assert_eq!(dup["posting_date"], "2026-01-01");
        assert_eq!(dup["lines"][0]["item"], "ITEM-1");
    }

    #[test]
    fn parse_link_search_and_docinfo_bundle() {
        let search = json!({
            "results": [
                {"value": "ACC-001", "description": "Cash In Hand"},
                {"value": "ACC-002", "label": "Bank Account"}
            ]
        });
        let options = parse_link_search_results(&search);
        assert_eq!(options.len(), 2);
        assert_eq!(options[0].value, "ACC-001");
        assert_eq!(options[0].description, "Cash In Hand");
        assert_eq!(options[1].description, "Bank Account");

        let getdoc = json!({
            "docs": [{"doctype": "ToDo", "name": "TD-1", "status": "Open"}],
            "docinfo": {
                "comments": [{"name": "c1", "comment_by": "Admin", "content": "Checked", "creation": "2026-12-01"}],
                "attachments": [{"name": "f1", "file_name": "proof.pdf", "file_url": "/private/files/proof.pdf", "is_private": 1, "file_size": 2048}],
                "assignments": [{"owner": "staff@example.com", "status": "Open", "description": "Review"}]
            }
        });
        let bundle = parse_docinfo_bundle(&getdoc);
        assert_eq!(bundle.doc["name"], "TD-1");
        assert_eq!(bundle.comments.len(), 1);
        assert_eq!(bundle.comments[0].owner, "Admin");
        assert_eq!(bundle.attachments.len(), 1);
        assert!(bundle.attachments[0].is_private);
        assert_eq!(bundle.attachments[0].file_size, 2048);
        assert_eq!(bundle.assignments.len(), 1);
        assert_eq!(bundle.assignments[0].owner, "staff@example.com");
    }

    #[test]
    fn multipart_upload_body_contains_expected_parts() {
        let bytes = build_multipart_upload_body(
            "BOUND123",
            "receipt.txt",
            b"hello-world",
            "ToDo",
            "TD-1",
            true,
            Some("attachment_field"),
        );
        let text = String::from_utf8(bytes).expect("utf-8 multipart test payload");
        assert!(text.contains("name=\"doctype\"\r\n\r\nToDo"));
        assert!(text.contains("name=\"docname\"\r\n\r\nTD-1"));
        assert!(text.contains("name=\"is_private\"\r\n\r\n1"));
        assert!(text.contains("name=\"fieldname\"\r\n\r\nattachment_field"));
        assert!(text.contains("filename=\"receipt.txt\""));
        assert!(text.contains("hello-world\r\n--BOUND123--\r\n"));
    }
}
