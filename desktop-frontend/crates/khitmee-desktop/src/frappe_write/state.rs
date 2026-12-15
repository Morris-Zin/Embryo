use khitmee_erp::write_path::{
    build_new_doc, extract_doctype_meta, value_is_truthy, AssignmentInfo, AttachmentInfo,
    CommentInfo, DocInfoBundle, LinkSearchOption,
};
use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteMode {
    Existing,
    NewLocal,
    Single,
    Amended,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfirmActionKind {
    Delete,
    Cancel,
    Submit,
    Amend,
    BundleQuantity,
}

impl ConfirmActionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Delete => "delete",
            Self::Cancel => "cancel",
            Self::Submit => "submit",
            Self::Amend => "amend",
            Self::BundleQuantity => "bundle-quantity",
        }
    }

    pub fn from_action_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "delete" => Some(Self::Delete),
            "cancel" => Some(Self::Cancel),
            "submit" => Some(Self::Submit),
            "amend" => Some(Self::Amend),
            "bundle-quantity" => Some(Self::BundleQuantity),
            _ => None,
        }
    }

    pub fn dialog_copy(self, doctype: &str, docname: &str) -> (String, String, String, bool) {
        match self {
            Self::Delete => (
                "Confirm".to_owned(),
                format!("Permanently delete {docname}?"),
                "Delete".to_owned(),
                true,
            ),
            Self::Cancel => (
                "Confirm".to_owned(),
                format!("Permanently Cancel {docname}?"),
                "Yes".to_owned(),
                true,
            ),
            Self::Submit => (
                "Confirm".to_owned(),
                format!("Permanently Submit {docname}?"),
                "Yes".to_owned(),
                false,
            ),
            Self::BundleQuantity => ("Confirm".into(), String::new(), "Yes".into(), false),
            Self::Amend => (
                format!("Amend {doctype}"),
                format!(
                    "Create a new draft amended from cancelled {doctype} {docname}?"
                ),
                "Amend".to_owned(),
                false,
            ),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DialogFieldSpec {
    pub key: String,
    pub label: String,
    pub value: String,
    pub fieldtype: String,
    pub options: String,
    pub required: bool,
    pub checked: bool,
    pub read_only: bool,
    pub description: String,
}

pub fn json_value_to_display_string(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Bool(flag)) => {
            if *flag {
                "1".to_owned()
            } else {
                "0".to_owned()
            }
        }
        Some(Value::Number(num)) => num.to_string(),
        Some(other) => other.to_string(),
    }
}

pub fn coerce_field_json_value(fieldtype: &str, raw_value: &str) -> Value {
    match fieldtype {
        "Check" | "Pill Check" => {
            let checked = matches!(raw_value.trim(), "1" | "true" | "True" | "yes");
            json!(if checked { 1 } else { 0 })
        }
        "Int" => raw_value
            .trim()
            .parse::<i64>()
            .map(|val| json!(val))
            .unwrap_or_else(|_| Value::String(raw_value.to_owned())),
        "Float" | "Currency" | "Percent" => raw_value
            .trim()
            .parse::<f64>()
            .map(|val| json!(val))
            .unwrap_or_else(|_| Value::String(raw_value.to_owned())),
        _ => Value::String(raw_value.to_owned()),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GridLinkCell {
    pub table: String,
    pub index: usize,
    pub name: Option<String>,
    pub revision: u64,
}

impl GridLinkCell {
    pub fn row<'a>(&self, doc: &'a Value) -> Option<&'a Value> {
        doc.get(&self.table)?.as_array()?.get(self.index)
            .filter(|row| {
                row["name"].as_str() == self.name.as_deref()
                    && (self.name.is_some()
                        || crate::frappe_write::child_table::child_rows_revision() == self.revision)
            })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LinkAutocompleteState {
    pub open: bool,
    pub field_key: String,
    pub field_label: String,
    pub target_doctype: String,
    pub query: String,
    pub options: Vec<LinkSearchOption>,
    pub selected_index: usize,
    pub loading: bool,
    pub generation: u64,
    pub grid_cell: Option<GridLinkCell>,
}

impl LinkAutocompleteState {
    pub fn open_for(
        &mut self,
        field_key: &str,
        field_label: &str,
        target_doctype: &str,
        initial_query: &str,
    ) {
        self.grid_cell = None;
        self.generation = self.generation.wrapping_add(1);
        self.open = true;
        self.field_key = field_key.to_owned();
        self.field_label = field_label.to_owned();
        self.target_doctype = target_doctype.to_owned();
        self.query = initial_query.to_owned();
        self.selected_index = 0;
        self.options.clear();
        self.loading = true;
    }

    pub fn set_results(&mut self, options: Vec<LinkSearchOption>) {
        self.options = options;
        self.loading = false;
        if self.selected_index >= self.options.len() {
            self.selected_index = 0;
        }
    }

    pub fn move_down(&mut self) {
        if !self.options.is_empty() && self.selected_index + 1 < self.options.len() {
            self.selected_index += 1;
        }
    }

    pub fn move_up(&mut self) {
        if self.selected_index > 0 {
            self.selected_index -= 1;
        }
    }

    pub fn selected_value(&self) -> Option<&str> {
        self.options
            .get(self.selected_index)
            .map(|option| option.value.as_str())
    }

    pub fn dismiss(&mut self) {
        self.grid_cell = None;
        self.open = false;
        self.loading = false;
        self.options.clear();
        self.selected_index = 0;
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct QuickEntryState {
    pub open: bool,
    pub doctype: String,
    pub title: String,
    pub primary_action: String,
    pub description: String,
    pub fields: Vec<DialogFieldSpec>,
    pub draft_doc: Value,
    pub error_message: String,
    pub busy: bool,
    pub link_source: Option<String>,
}

impl QuickEntryState {
    pub fn supports_quick_entry(meta: &Value) -> bool {
        let resolved = extract_doctype_meta(meta, "").unwrap_or_else(|| meta.clone());
        if value_is_truthy(resolved.get("issingle")) {
            return false;
        }
        value_is_truthy(resolved.get("quick_entry")) && !resolved["fields"].as_array().is_some_and(|fields| {
            // Desk's Quick Entry cannot collect mandatory child rows.
            fields.iter().any(|field| {
                field["fieldtype"] == "Table"
                    && (value_is_truthy(field.get("reqd")) || value_is_truthy(field.get("allow_in_quick_entry")))
                    && !value_is_truthy(field.get("read_only"))
                    && !value_is_truthy(field.get("is_virtual"))
            })
        })
    }

    pub fn collect_quick_entry_fields(meta: &Value, draft_doc: &Value) -> Vec<DialogFieldSpec> {
        let resolved = extract_doctype_meta(meta, "").unwrap_or_else(|| meta.clone());
        let Some(fields) = resolved.get("fields").and_then(Value::as_array) else {
            return Vec::new();
        };
        let prompt_name = resolved["autoname"]
            .as_str()
            .filter(|rule| rule.eq_ignore_ascii_case("prompt"))
            .map(|_| {
                let doctype = draft_doc["doctype"].as_str().unwrap_or_default();
                serde_json::json!({
                    "fieldname": "__newname",
                    "fieldtype": "Data",
                    "label": format!("{doctype} Name"),
                    "reqd": 1
                })
            });
        prompt_name
            .iter()
            .chain(fields)
            .filter_map(|field| {
                let fieldtype = field.get("fieldtype").and_then(Value::as_str).unwrap_or("");
                if matches!(
                    fieldtype,
                    "Section Break"
                        | "Column Break"
                        | "Tab Break"
                        | "HTML"
                        | "Button"
                        | "Heading"
                        | "Table"
                        | "Table MultiSelect"
                ) {
                    return None;
                }
                if value_is_truthy(field.get("hidden")) {
                    return None;
                }
                let mandatory = value_is_truthy(field.get("reqd"));
                let allow_quick = value_is_truthy(field.get("allow_in_quick_entry"));
                if !mandatory && !allow_quick {
                    return None;
                }
                let key = field.get("fieldname").and_then(Value::as_str)?.to_owned();
                if key.is_empty() {
                    return None;
                }
                let label = field
                    .get("label")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&key)
                    .to_owned();
                let current_val = draft_doc.get(&key);
                let checked = value_is_truthy(current_val);
                let value = json_value_to_display_string(current_val);
                Some(DialogFieldSpec {
                    key,
                    label,
                    value,
                    fieldtype: fieldtype.to_owned(),
                    options: field
                        .get("options")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    required: mandatory,
                    checked,
                    read_only: value_is_truthy(field.get("read_only")),
                    description: field
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                })
            })
            .collect()
    }

    pub fn open_from_meta(&mut self, doctype: &str, meta: &Value) -> bool {
        if !Self::supports_quick_entry(meta) {
            return false;
        }
        let draft = build_new_doc(doctype, meta, None);
        let fields = Self::collect_quick_entry_fields(meta, &draft);
        if fields.is_empty() {
            return false;
        }
        self.open = true;
        self.link_source = None;
        self.title.clear();
        self.primary_action.clear();
        self.description.clear();
        self.doctype = doctype.to_owned();
        self.fields = fields;
        self.draft_doc = draft;
        self.error_message.clear();
        self.busy = false;
        true
    }

    pub fn update_field(&mut self, key: &str, raw_value: &str) {
        let mut fieldtype = "Data".to_owned();
        for field in &mut self.fields {
            if field.key == key {
                fieldtype = field.fieldtype.clone();
                field.value = raw_value.to_owned();
                if matches!(field.fieldtype.as_str(), "Check" | "Pill Check") {
                    field.checked = matches!(raw_value.trim(), "1" | "true" | "True" | "yes");
                }
                break;
            }
        }
        if let Some(obj) = self.draft_doc.as_object_mut() {
            obj.insert(
                key.to_owned(),
                coerce_field_json_value(&fieldtype, raw_value),
            );
        }
        self.error_message.clear();
    }

    pub fn validate_mandatory(&self) -> Result<(), Vec<String>> {
        let missing: Vec<String> = self
            .fields
            .iter()
            .filter(|field| {
                field.required
                    && if field.fieldtype == "Check" {
                        !field.checked
                    } else {
                        field.value.trim().is_empty()
                    }
            })
            .map(|field| field.label.clone())
            .collect();
        if missing.is_empty() {
            Ok(())
        } else {
            Err(missing)
        }
    }

    pub fn close(&mut self) {
        self.open = false;
        self.link_source = None;
        self.title.clear();
        self.primary_action.clear();
        self.description.clear();
        self.busy = false;
        self.error_message.clear();
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChildRowModalState {
    pub open: bool,
    pub table_fieldname: String,
    pub table_title: String,
    pub child_doctype: String,
    pub row_index: usize,
    pub total_rows: usize,
    pub fields: Vec<DialogFieldSpec>,
    pub read_only: bool,
    pub perpetual_inventory: Option<bool>,
}

impl ChildRowModalState {
    pub fn close(&mut self) {
        self.open = false;
        self.fields.clear();
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConfirmDialogState {
    pub open: bool,
    pub kind: Option<ConfirmActionKind>,
    pub doctype: String,
    pub docname: String,
    pub title: String,
    pub message: String,
    pub confirm_label: String,
    pub destructive: bool,
    pub busy: bool,
}

impl ConfirmDialogState {
    pub fn open_for(&mut self, kind: ConfirmActionKind, doctype: &str, docname: &str) {
        let (title, message, confirm_label, destructive) = kind.dialog_copy(doctype, docname);
        self.open = true;
        self.kind = Some(kind);
        self.doctype = doctype.to_owned();
        self.docname = docname.to_owned();
        self.title = title;
        self.message = message;
        self.confirm_label = confirm_label;
        self.destructive = destructive;
        self.busy = false;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.kind = None;
        self.busy = false;
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommentAssignState {
    pub active_tab: usize,
    pub comments: Vec<CommentInfo>,
    pub assignments: Vec<AssignmentInfo>,
    pub attachments: Vec<AttachmentInfo>,
    pub status_message: String,
    pub busy: bool,
}

impl CommentAssignState {
    pub fn apply_docinfo(&mut self, bundle: &DocInfoBundle) {
        self.comments = bundle.comments.clone();
        self.assignments = bundle.assignments.clone();
        self.attachments = bundle.attachments.clone();
    }

    pub fn format_file_size(bytes: u64) -> String {
        if bytes >= 1024 * 1024 {
            format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
        } else if bytes >= 1024 {
            format!("{:.1} KB", bytes as f64 / 1024.0)
        } else {
            format!("{bytes} B")
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct FrappeWriteState {
    pub mode: WriteMode,
    pub dirty: bool,
    pub link_popup: LinkAutocompleteState,
    pub quick_entry: QuickEntryState,
    pub child_row_modal: ChildRowModalState,
    pub confirm_dialog: ConfirmDialogState,
    pub collaboration: CommentAssignState,
    pub last_error: Option<String>,
}

impl Default for FrappeWriteState {
    fn default() -> Self {
        Self {
            mode: WriteMode::Existing,
            dirty: false,
            link_popup: LinkAutocompleteState::default(),
            quick_entry: QuickEntryState::default(),
            child_row_modal: ChildRowModalState::default(),
            confirm_dialog: ConfirmDialogState::default(),
            collaboration: CommentAssignState::default(),
            last_error: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsaved_grid_link_cell_is_invalidated_by_row_structure_changes() {
        let mut doc = json!({"doctype": "Sales Order", "items": []});
        for _ in 0..2 {
            crate::frappe_write::child_table::add_child_row(&mut doc, "items", "Sales Order Item", None);
        }
        let cell = GridLinkCell {
            table: "items".into(), index: 0, name: None,
            revision: crate::frappe_write::child_table::child_rows_revision(),
        };
        assert!(cell.row(&doc).is_some());
        crate::frappe_write::child_table::delete_child_row(&mut doc, "items", 0);
        assert!(cell.row(&doc).is_none());
    }

    #[test]
    fn link_autocomplete_keyboard_selection_bounds() {
        let mut popup = LinkAutocompleteState::default();
        popup.open_for("customer", "Customer", "Customer", "kh");
        popup.set_results(vec![
            LinkSearchOption {
                value: "CUST-01".to_owned(),
                description: "Main Store".to_owned(),
            },
            LinkSearchOption {
                value: "CUST-02".to_owned(),
                description: "Wholesale".to_owned(),
            },
        ]);
        assert_eq!(popup.selected_value(), Some("CUST-01"));
        popup.move_down();
        assert_eq!(popup.selected_value(), Some("CUST-02"));
        popup.move_down();
        assert_eq!(popup.selected_value(), Some("CUST-02"));
        popup.move_up();
        assert_eq!(popup.selected_value(), Some("CUST-01"));
        popup.dismiss();
        assert!(!popup.open);
        assert!(popup.options.is_empty());
    }

    #[test]
    fn quick_entry_collects_mandatory_fields_and_validates() {
        let meta = json!({
            "name": "Contact",
            "quick_entry": 1,
            "fields": [
                {"fieldname": "first_name", "label": "First Name", "fieldtype": "Data", "reqd": 1},
                {"fieldname": "email_id", "label": "Email", "fieldtype": "Data", "allow_in_quick_entry": 1},
                {"fieldname": "notes", "label": "Notes", "fieldtype": "Small Text", "reqd": 0},
                {"fieldname": "is_primary", "label": "Primary", "fieldtype": "Check", "allow_in_quick_entry": 1}
            ]
        });
        let mut qe = QuickEntryState::default();
        assert!(qe.open_from_meta("Contact", &meta));
        assert_eq!(qe.fields.len(), 3);
        assert_eq!(qe.validate_mandatory(), Err(vec!["First Name".to_owned()]));

        qe.update_field("first_name", "Aung");
        qe.update_field("is_primary", "1");
        assert!(qe.validate_mandatory().is_ok());
        assert_eq!(qe.draft_doc["first_name"], "Aung");
        assert_eq!(qe.draft_doc["is_primary"], 1);
    }

    #[test]
    fn quick_entry_prompt_name_is_required_and_written_to_draft() {
        let mut state = QuickEntryState::default();
        let meta = json!({
            "name": "Stock Entry Type",
            "quick_entry": 1,
            "autoname": "Prompt",
            "fields": []
        });
        assert!(state.open_from_meta("Stock Entry Type", &meta));
        assert_eq!(state.validate_mandatory(), Err(vec!["Stock Entry Type Name".into()]));
        state.update_field("__newname", "e2e-parity-transfer");
        assert_eq!(state.validate_mandatory(), Ok(()));
        assert_eq!(state.draft_doc["__newname"], "e2e-parity-transfer");
    }

    #[test]
    fn quick_entry_routes_to_full_form_when_child_rows_are_required() {
        let meta = json!({
            "name": "Transaction",
            "quick_entry": 1,
            "fields": [
                {"fieldname": "company", "fieldtype": "Link", "reqd": 1},
                {"fieldname": "items", "fieldtype": "Table", "reqd": 1}
            ]
        });
        assert!(!QuickEntryState::default().open_from_meta("Transaction", &meta));
    }

    #[test]
    fn confirm_dialog_generates_expected_copy() {
        let mut dialog = ConfirmDialogState::default();
        dialog.open_for(ConfirmActionKind::Amend, "Voucher", "VCH-001");
        assert!(dialog.open);
        assert!(!dialog.destructive);
        assert_eq!(dialog.confirm_label, "Amend");
        assert!(dialog.message.contains("VCH-001"));
    }

    #[test]
    fn file_size_formatting_scales_cleanly() {
        assert_eq!(CommentAssignState::format_file_size(512), "512 B");
        assert_eq!(CommentAssignState::format_file_size(2048), "2.0 KB");
        assert_eq!(CommentAssignState::format_file_size(3 * 1024 * 1024), "3.0 MB");
    }
}
