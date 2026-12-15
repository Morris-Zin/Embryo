use crate::frappe_write::child_table::{
    add_child_row, child_row_count, delete_child_row, duplicate_child_row,
    extract_child_row_fields, reorder_child_row, update_child_row_field,
};
use crate::frappe_write::state::{
    ConfirmActionKind, FrappeWriteState, WriteMode,
};
use khitmee_erp::write_path::{
    build_amended_doc, build_duplicated_doc, build_new_doc, collect_no_copy_fields,
    is_single_doctype, CommentInfo, LinkSearchOption,
};
use khitmee_erp::ErpClient;
use serde_json::Value;

fn desk_editor_html(text: &str) -> String {
    let escaped = text.trim().replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let paragraphs = escaped.lines().map(|line| {
        if line.is_empty() { "<p><br></p>".to_owned() } else { format!("<p>{line}</p>") }
    }).collect::<String>();
    format!(r#"<div class="ql-editor read-mode">{paragraphs}</div>"#)
}

#[derive(Clone, Debug, PartialEq)]
pub enum ConfirmedActionOutcome {
    Submitted { doc: Value },
    Deleted { doctype: String, name: String },
    Cancelled { doctype: String, name: String, doc: Option<Value> },
    Amended { doc: Value },
}

#[derive(Clone, Debug, Default)]
pub struct FrappeWriteController {
    pub state: FrappeWriteState,
}

impl FrappeWriteController {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn open_single_doctype(
        &mut self,
        client: &ErpClient,
        doctype: &str,
    ) -> Result<Value, String> {
        let bundle = client
            .load_single_doc(doctype)
            .map_err(|err| err.to_string())?;
        self.state.mode = WriteMode::Single;
        self.state.dirty = false;
        self.state.last_error = None;
        self.state.collaboration.apply_docinfo(&bundle);
        Ok(bundle.doc)
    }

    pub fn save_single_doctype(
        &mut self,
        client: &ErpClient,
        doc: &Value,
    ) -> Result<Value, String> {
        let saved = client.save_single_doc(doc).map_err(|err| err.to_string())?;
        self.state.mode = WriteMode::Single;
        self.state.dirty = false;
        self.state.last_error = None;
        Ok(saved)
    }

    pub fn open_new_doc(
        &mut self,
        client: &ErpClient,
        doctype: &str,
        overrides: Option<&Value>,
    ) -> Result<Value, String> {
        let doc = client
            .initialize_new_doc(doctype, overrides)
            .map_err(|err| err.to_string())?;
        self.state.mode = WriteMode::NewLocal;
        self.state.dirty = true;
        self.state.last_error = None;
        Ok(doc)
    }

    pub fn open_new_doc_from_meta(
        &mut self,
        doctype: &str,
        meta: &Value,
        overrides: Option<&Value>,
    ) -> Value {
        let single = is_single_doctype(meta);
        let doc = build_new_doc(doctype, meta, overrides);
        self.state.mode = if single {
            WriteMode::Single
        } else {
            WriteMode::NewLocal
        };
        self.state.dirty = !single;
        self.state.last_error = None;
        doc
    }

    pub fn save_new_doc(&mut self, client: &ErpClient, doc: &Value) -> Result<Value, String> {
        let saved = client.save_new_doc(doc).map_err(|err| err.to_string())?;
        self.state.mode = WriteMode::Existing;
        self.state.dirty = false;
        self.state.last_error = None;
        Ok(saved)
    }

    pub fn try_open_quick_entry(&mut self, doctype: &str, meta: &Value) -> bool {
        self.state.quick_entry.open_from_meta(doctype, meta)
    }

    pub fn edit_quick_entry_field(&mut self, key: &str, value: &str) {
        self.state.quick_entry.update_field(key, value);
    }

    pub fn save_quick_entry(&mut self, client: &ErpClient) -> Result<Value, String> {
        if let Err(missing) = self.state.quick_entry.validate_mandatory() {
            let msg = format!("Missing mandatory fields: {}", missing.join(", "));
            self.state.quick_entry.error_message = msg.clone();
            return Err(msg);
        }
        self.state.quick_entry.busy = true;
        let result = client
            .save_new_doc(&self.state.quick_entry.draft_doc)
            .map_err(|err| khitmee_erp::friendly_message(err.as_ref()));
        self.state.quick_entry.busy = false;
        match result {
            Ok(saved) => {
                self.state.quick_entry.close();
                self.state.mode = WriteMode::Existing;
                self.state.dirty = false;
                Ok(saved)
            }
            Err(err) => {
                self.state.quick_entry.error_message = err.clone();
                Err(err)
            }
        }
    }

    pub fn promote_quick_entry_to_full_form(&mut self) -> Option<Value> {
        if !self.state.quick_entry.open {
            return None;
        }
        let draft = self.state.quick_entry.draft_doc.clone();
        self.state.quick_entry.close();
        self.state.mode = WriteMode::NewLocal;
        self.state.dirty = true;
        Some(draft)
    }

    pub fn trigger_link_search(
        &mut self,
        client: &ErpClient,
        field_key: &str,
        field_label: &str,
        target_doctype: &str,
        query: &str,
        reference_doctype: Option<&str>,
    ) -> Result<Vec<LinkSearchOption>, String> {
        self.state
            .link_popup
            .open_for(field_key, field_label, target_doctype, query);
        let results = client
            .search_link(target_doctype, query, reference_doctype, None, 20)
            .map_err(|err| err.to_string())?;
        self.state.link_popup.set_results(results.clone());
        Ok(results)
    }

    pub fn select_link_option(&mut self, value: &str) -> Option<(String, String)> {
        if !self.state.link_popup.open {
            return None;
        }
        let key = self.state.link_popup.field_key.clone();
        self.state.link_popup.dismiss();
        if self.state.quick_entry.open {
            self.state.quick_entry.update_field(&key, value);
        }
        Some((key, value.to_owned()))
    }

    pub fn dismiss_link_popup(&mut self) {
        self.state.link_popup.dismiss();
    }

    pub fn open_child_row_modal(
        &mut self,
        doc: &Value,
        table_fieldname: &str,
        table_title: &str,
        child_doctype: &str,
        row_index: usize,
        child_meta: Option<&Value>,
        read_only: bool,
        perpetual_inventory: Option<bool>,
    ) -> bool {
        let total = child_row_count(doc, table_fieldname);
        let Some(row) = doc
            .get(table_fieldname)
            .and_then(Value::as_array)
            .and_then(|rows| rows.get(row_index))
        else {
            return false;
        };
        let mut fields = extract_child_row_fields(doc, row, child_meta, perpetual_inventory);
        if doc["doctype"] == "Stock Entry" && table_fieldname == "items"
            && !crate::frappe_core::integration::stock_production::inspection_field_visible(doc, row)
        {
            fields.retain(|field| field.key != "quality_inspection");
        }
        if doc["doctype"] == "Material Request" && table_fieldname == "items" {
            let label = crate::frappe_core::integration::material_request::warehouse_label(doc);
            for field in fields.iter_mut().filter(|field| field.key == "warehouse") {
                field.label = label.into();
            }
        }
        self.state.child_row_modal.open = true;
        self.state.child_row_modal.table_fieldname = table_fieldname.to_owned();
        self.state.child_row_modal.table_title = table_title.to_owned();
        self.state.child_row_modal.child_doctype = child_doctype.to_owned();
        self.state.child_row_modal.row_index = row_index;
        self.state.child_row_modal.total_rows = total;
        self.state.child_row_modal.fields = fields;
        self.state.child_row_modal.read_only = read_only;
        self.state.child_row_modal.perpetual_inventory = perpetual_inventory;
        true
    }

    fn reopen_child_row_modal(
        &mut self,
        doc: &Value,
        table_fieldname: &str,
        table_title: &str,
        child_doctype: &str,
        row_index: usize,
        child_meta: Option<&Value>,
        read_only: bool,
    ) -> bool {
        let perpetual_inventory = self.state.child_row_modal.perpetual_inventory;
        self.open_child_row_modal(
            doc,
            table_fieldname,
            table_title,
            child_doctype,
            row_index,
            child_meta,
            read_only,
            perpetual_inventory,
        )
    }

    pub fn edit_child_row_field(
        &mut self,
        doc: &mut Value,
        fieldname: &str,
        raw_value: &str,
    ) -> bool {
        if !self.state.child_row_modal.open || self.state.child_row_modal.read_only {
            return false;
        }
        let mut fieldtype = "Data".to_owned();
        for field in &mut self.state.child_row_modal.fields {
            if field.key == fieldname {
                fieldtype = field.fieldtype.clone();
                field.value = raw_value.to_owned();
                if matches!(field.fieldtype.as_str(), "Check" | "Pill Check") {
                    field.checked = matches!(raw_value.trim(), "1" | "true" | "True" | "yes");
                }
                break;
            }
        }
        let updated = update_child_row_field(
            doc,
            &self.state.child_row_modal.table_fieldname,
            self.state.child_row_modal.row_index,
            fieldname,
            raw_value,
            &fieldtype,
        );
        if updated {
            doc["__unsaved"] = serde_json::json!(1);
            self.state.dirty = true;
        }
        updated
    }

    pub fn add_child_row_in_modal(
        &mut self,
        doc: &mut Value,
        child_meta: Option<&Value>,
    ) -> Option<usize> {
        if !self.state.child_row_modal.open || self.state.child_row_modal.read_only {
            return None;
        }
        let table = self.state.child_row_modal.table_fieldname.clone();
        let title = self.state.child_row_modal.table_title.clone();
        let child_dt = self.state.child_row_modal.child_doctype.clone();
        let new_index = add_child_row(doc, &table, &child_dt, child_meta);
        self.state.dirty = true;
        self.reopen_child_row_modal(doc, &table, &title, &child_dt, new_index, child_meta, false);
        Some(new_index)
    }

    pub fn duplicate_child_row_in_modal(
        &mut self,
        doc: &mut Value,
        child_meta: Option<&Value>,
    ) -> Option<usize> {
        if !self.state.child_row_modal.open || self.state.child_row_modal.read_only {
            return None;
        }
        let table = self.state.child_row_modal.table_fieldname.clone();
        let title = self.state.child_row_modal.table_title.clone();
        let child_dt = self.state.child_row_modal.child_doctype.clone();
        let idx = self.state.child_row_modal.row_index;
        let dup_idx = duplicate_child_row(doc, &table, idx, child_meta)?;
        self.state.dirty = true;
        self.reopen_child_row_modal(doc, &table, &title, &child_dt, dup_idx, child_meta, false);
        Some(dup_idx)
    }

    pub fn delete_child_row_in_modal(
        &mut self,
        doc: &mut Value,
        child_meta: Option<&Value>,
    ) -> bool {
        if !self.state.child_row_modal.open || self.state.child_row_modal.read_only {
            return false;
        }
        let table = self.state.child_row_modal.table_fieldname.clone();
        let title = self.state.child_row_modal.table_title.clone();
        let child_dt = self.state.child_row_modal.child_doctype.clone();
        let idx = self.state.child_row_modal.row_index;
        if !delete_child_row(doc, &table, idx) {
            return false;
        }
        self.state.dirty = true;
        let remaining = child_row_count(doc, &table);
        if remaining == 0 {
            self.state.child_row_modal.close();
        } else {
            let next_idx = idx.min(remaining - 1);
            self.reopen_child_row_modal(doc, &table, &title, &child_dt, next_idx, child_meta, false);
        }
        true
    }

    pub fn move_child_row_in_modal(
        &mut self,
        doc: &mut Value,
        delta: isize,
        child_meta: Option<&Value>,
    ) -> bool {
        if !self.state.child_row_modal.open || self.state.child_row_modal.read_only {
            return false;
        }
        let from = self.state.child_row_modal.row_index as isize;
        let target = from + delta;
        let total = child_row_count(doc, &self.state.child_row_modal.table_fieldname) as isize;
        if target < 0 || target >= total {
            return false;
        }
        let table = self.state.child_row_modal.table_fieldname.clone();
        let title = self.state.child_row_modal.table_title.clone();
        let child_dt = self.state.child_row_modal.child_doctype.clone();
        if !reorder_child_row(doc, &table, from as usize, target as usize) {
            return false;
        }
        self.state.dirty = true;
        self.reopen_child_row_modal(
            doc,
            &table,
            &title,
            &child_dt,
            target as usize,
            child_meta,
            false,
        );
        true
    }

    pub fn navigate_child_row_in_modal(
        &mut self,
        doc: &Value,
        target_index: usize,
        child_meta: Option<&Value>,
    ) -> bool {
        if !self.state.child_row_modal.open {
            return false;
        }
        let table = self.state.child_row_modal.table_fieldname.clone();
        let title = self.state.child_row_modal.table_title.clone();
        let child_dt = self.state.child_row_modal.child_doctype.clone();
        let read_only = self.state.child_row_modal.read_only;
        self.reopen_child_row_modal(
            doc,
            &table,
            &title,
            &child_dt,
            target_index,
            child_meta,
            read_only,
        )
    }

    pub fn request_confirm(
        &mut self,
        kind: ConfirmActionKind,
        doctype: &str,
        docname: &str,
    ) {
        self.state.confirm_dialog.open_for(kind, doctype, docname);
    }

    pub fn execute_confirmed_action(
        &mut self,
        client: &ErpClient,
        current_doc: Option<&Value>,
    ) -> Result<ConfirmedActionOutcome, String> {
        let Some(kind) = self.state.confirm_dialog.kind else {
            return Err("No confirmation action pending".to_owned());
        };
        let doctype = self.state.confirm_dialog.doctype.clone();
        let docname = self.state.confirm_dialog.docname.clone();
        self.state.confirm_dialog.busy = true;

        let outcome = match kind {
            ConfirmActionKind::BundleQuantity => Err("Confirm the quantity in the bundle selector.".into()),
            ConfirmActionKind::Delete => client
                .delete_document(&doctype, &docname)
                .map(|_| ConfirmedActionOutcome::Deleted {
                    doctype: doctype.clone(),
                    name: docname.clone(),
                })
                .map_err(|err| khitmee_erp::friendly_message(err.as_ref())),
            ConfirmActionKind::Cancel => client
                .cancel_document(&doctype, &docname)
                .map(|response| ConfirmedActionOutcome::Cancelled {
                    doctype: doctype.clone(),
                    name: docname.clone(),
                    doc: response["docs"].as_array().into_iter().flatten().find(|doc| {
                        doc["doctype"] == doctype && doc["name"] == docname && doc["docstatus"] == 2
                    }).cloned(),
                })
                .map_err(|err| khitmee_erp::friendly_message(err.as_ref())),
            ConfirmActionKind::Submit => {
                let doc = current_doc.ok_or_else(|| "Open the document before submitting.".to_owned())?;
                khitmee_erp::views::retry_when_busy(|| client.savedocs(doc, "Submit"))
                    .map(|doc| ConfirmedActionOutcome::Submitted { doc })
                    .map_err(|err| khitmee_erp::friendly_message(err.as_ref()))
            }
            ConfirmActionKind::Amend => {
                let source = current_doc.ok_or_else(|| {
                    "Current document is required to create an amendment".to_owned()
                })?;
                let amended = build_amended_doc(source);
                self.state.mode = WriteMode::Amended;
                self.state.dirty = true;
                Ok(ConfirmedActionOutcome::Amended { doc: amended })
            }
        };

        self.state.confirm_dialog.close();
        if let Err(ref err) = outcome {
            self.state.last_error = Some(err.clone());
        }
        outcome
    }

    pub fn prepare_duplicate_doc(&mut self, doc: &Value, meta: Option<&Value>) -> Value {
        let no_copy = meta.map(collect_no_copy_fields).unwrap_or_default();
        let dup = build_duplicated_doc(doc, &no_copy);
        self.state.mode = WriteMode::NewLocal;
        self.state.dirty = true;
        dup
    }

    pub fn submit_comment(
        &mut self,
        client: &ErpClient,
        doctype: &str,
        docname: &str,
        content: &str,
        user_email: &str,
        user_name: &str,
    ) -> Result<CommentInfo, String> {
        let trimmed = content.trim();
        if trimmed.is_empty() {
            return Err("Comment cannot be empty".to_owned());
        }
        self.state.collaboration.busy = true;
        let result = client
            .add_comment(doctype, docname, &desk_editor_html(trimmed), user_email, user_name)
            .map_err(|err| khitmee_erp::friendly_message(err.as_ref()));
        self.state.collaboration.busy = false;
        let payload = result.inspect_err(|err| {
            self.state.collaboration.status_message = format!("Comment failed: {err}");
        })?;
        let comment = CommentInfo {
            name: payload
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            owner: user_name.to_owned(),
            content: trimmed.to_owned(),
            creation: payload
                .get("creation")
                .and_then(Value::as_str)
                .unwrap_or("Just now")
                .to_owned(),
            comment_type: "Comment".to_owned(),
        };
        self.state.collaboration.comments.insert(0, comment.clone());
        self.state.collaboration.status_message = "Comment posted".to_owned();
        Ok(comment)
    }

    pub fn assign_user(
        &mut self,
        client: &ErpClient,
        doctype: &str,
        docname: &str,
        user: &str,
        description: &str,
    ) -> Result<(), String> {
        self.assign_form_user(client, doctype, docname, user, description, false)
    }

    pub fn assign_form_user(
        &mut self,
        client: &ErpClient,
        doctype: &str,
        docname: &str,
        user: &str,
        description: &str,
        assign_to_me: bool,
    ) -> Result<(), String> {
        let trimmed = user.trim();
        if trimmed.is_empty() {
            return Err("Assignee cannot be empty".to_owned());
        }
        self.state.collaboration.busy = true;
        let description_html = if description.trim().is_empty() {
            String::new()
        } else {
            desk_editor_html(description)
        };
        let result = client
            .assign_to(doctype, docname, &[trimmed.to_owned()], &description_html, assign_to_me)
            .map_err(|err| khitmee_erp::friendly_message(err.as_ref()));
        self.state.collaboration.busy = false;
        result.inspect_err(|err| {
            self.state.collaboration.status_message = format!("Assignment failed: {err}");
        })?;
        self.state
            .collaboration
            .assignments
            .push(khitmee_erp::write_path::AssignmentInfo {
                owner: trimmed.to_owned(),
                status: "Open".to_owned(),
                description: description.to_owned(),
            });
        self.state.collaboration.status_message = format!("Assigned to {trimmed}");
        Ok(())
    }

    pub fn unassign_user(
        &mut self,
        client: &ErpClient,
        doctype: &str,
        docname: &str,
        user: &str,
    ) -> Result<(), String> {
        self.state.collaboration.busy = true;
        let result = client
            .assign_to_remove(doctype, docname, user)
            .map_err(|err| err.to_string());
        self.state.collaboration.busy = false;
        result?;
        self.state
            .collaboration
            .assignments
            .retain(|item| item.owner != user);
        self.state.collaboration.status_message = format!("Removed assignment for {user}");
        Ok(())
    }

    pub fn refresh_docinfo(
        &mut self,
        client: &ErpClient,
        doctype: &str,
        docname: &str,
    ) -> Result<(), String> {
        let bundle = client
            .load_doc_with_info(doctype, docname)
            .map_err(|err| err.to_string())?;
        self.state.collaboration.apply_docinfo(&bundle);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn quick_entry_promote_to_full_form_preserves_edits() {
        let meta = json!({
            "name": "Note",
            "quick_entry": 1,
            "fields": [
                {"fieldname": "title", "label": "Title", "fieldtype": "Data", "reqd": 1},
                {"fieldname": "public", "label": "Public", "fieldtype": "Check", "allow_in_quick_entry": 1}
            ]
        });
        let mut ctrl = FrappeWriteController::new();
        assert!(ctrl.try_open_quick_entry("Note", &meta));
        ctrl.edit_quick_entry_field("title", "Shift Handoff");
        ctrl.edit_quick_entry_field("public", "1");

        let promoted = ctrl
            .promote_quick_entry_to_full_form()
            .expect("promoted draft");
        assert!(!ctrl.state.quick_entry.open);
        assert_eq!(ctrl.state.mode, WriteMode::NewLocal);
        assert_eq!(promoted["title"], "Shift Handoff");
        assert_eq!(promoted["public"], 1);
    }

    #[test]
    fn child_row_modal_lifecycle_mutates_doc_and_marks_dirty() {
        let child_meta = json!({
            "name": "Task Item",
            "fields": [
                {"fieldname": "subject", "label": "Subject", "fieldtype": "Data", "reqd": 1},
                {"fieldname": "hours", "label": "Hours", "fieldtype": "Float", "default": "1"}
            ]
        });
        let mut doc = json!({
            "doctype": "Task Sheet",
            "name": "TS-1",
            "rows": [
                {"doctype": "Task Item", "idx": 1, "subject": "Initial", "hours": 2.0}
            ]
        });
        let mut ctrl = FrappeWriteController::new();
        assert!(ctrl.open_child_row_modal(
            &doc,
            "rows",
            "Rows",
            "Task Item",
            0,
            Some(&child_meta),
            false,
            None
        ));
        assert!(ctrl.edit_child_row_field(&mut doc, "subject", "Updated"));
        assert_eq!(doc["rows"][0]["subject"], "Updated");
        assert!(ctrl.state.dirty);

        let added = ctrl
            .add_child_row_in_modal(&mut doc, Some(&child_meta))
            .expect("added row");
        assert_eq!(added, 1);
        assert_eq!(ctrl.state.child_row_modal.row_index, 1);
        assert_eq!(ctrl.state.child_row_modal.total_rows, 2);

        assert!(ctrl.move_child_row_in_modal(&mut doc, -1, Some(&child_meta)));
        assert_eq!(ctrl.state.child_row_modal.row_index, 0);

        assert!(ctrl.delete_child_row_in_modal(&mut doc, Some(&child_meta)));
        assert_eq!(ctrl.state.child_row_modal.total_rows, 1);
    }

    #[test]
    fn prepare_duplicate_clears_identity_and_sets_new_local_mode() {
        let doc = json!({
            "doctype": "Expense",
            "name": "EXP-009",
            "docstatus": 1,
            "amended_from": "EXP-008",
            "amount": 500
        });
        let mut ctrl = FrappeWriteController::new();
        let dup = ctrl.prepare_duplicate_doc(&doc, None);
        assert_eq!(ctrl.state.mode, WriteMode::NewLocal);
        assert!(ctrl.state.dirty);
        assert_eq!(dup["docstatus"], 0);
        assert_eq!(dup["__islocal"], 1);
        assert!(dup.get("amended_from").is_none());
        assert_eq!(dup["amount"], 500);
    }

    #[test]
    fn comment_editor_html_escapes_user_text_and_preserves_lines() {
        assert_eq!(
            desk_editor_html("Stock < low & order\n\nReview"),
            r#"<div class="ql-editor read-mode"><p>Stock &lt; low &amp; order</p><p><br></p><p>Review</p></div>"#
        );
    }
}
