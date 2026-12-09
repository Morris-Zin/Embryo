use crate::frappe_core::boot::{frappe_boolish, frappe_fields, frappe_root_meta};
use khitmee_erp::report::{BuilderAggregate, BuilderField, BuilderGroup, ReportColumn};
use serde_json::{json, Value};

pub(super) fn setting_values(group: &BuilderGroup) -> (String, Option<String>, &'static str) {
    let (source, function) = match &group.aggregate {
        BuilderAggregate::Count => (None, "count"),
        BuilderAggregate::Sum(field) => (Some(field.sql_name()), "sum"),
        BuilderAggregate::Average(field) => (Some(field.sql_name()), "avg"),
    };
    (group.field.sql_name(), source, function)
}

#[derive(Clone, Debug)]
pub(super) struct GroupOption {
    pub field: BuilderField,
    column: ReportColumn,
}

#[derive(Clone, Debug, Default)]
pub(super) struct GroupOptions {
    pub fields: Vec<GroupOption>,
    pub numbers: Vec<GroupOption>,
}

impl GroupOptions {
    pub fn new(root: &str, meta: &Value, bundle: &Value) -> Self {
        let mut choices = Self::default();
        choices.add(root, root, meta);
        choices.add(root, root, &json!({"fields": [
            {"fieldname":"owner", "label":"Created By", "fieldtype":"Link", "options":"User"},
            {"fieldname":"modified_by", "label":"Last Updated By", "fieldtype":"Link", "options":"User"},
            {"fieldname":"_user_tags", "label":"Tags", "fieldtype":"Data"},
            {"fieldname":"docstatus", "label":"Document Status", "fieldtype":"Int"}
        ]}));
        for table in frappe_fields(meta).iter().filter(|table| {
            matches!(table["fieldtype"].as_str(), Some("Table" | "Table MultiSelect"))
                && !frappe_boolish(table.get("hidden"))
        }) {
            if let Some(child) = table["options"].as_str() {
                if let Some(meta) = frappe_root_meta(bundle, child) {
                    choices.add(root, child, &meta);
                }
            }
        }
        choices.fields.sort_by_cached_key(|choice| {
            (choice.field.doctype != root, choice.field.doctype.clone(), choice.column.label.to_lowercase())
        });
        choices
    }

    fn add(&mut self, root: &str, doctype: &str, meta: &Value) {
        for df in frappe_fields(meta) {
            let Some(fieldname) = df["fieldname"].as_str() else { continue };
            let fieldtype = df["fieldtype"].as_str().unwrap_or_default();
            if frappe_boolish(df.get("is_virtual")) || (root != doctype &&
                (frappe_boolish(df.get("report_hide")) || matches!(fieldtype,
                    "Section Break" | "Column Break" | "Tab Break" | "HTML" | "Button" | "Fold" |
                    "Image" | "Table" | "Table MultiSelect" | "Heading" | "Attachment Gallery" |
                    "Vue Component"))) {
                continue;
            }
            let option = GroupOption {
                field: BuilderField { doctype: doctype.into(), fieldname: fieldname.into() },
                column: ReportColumn {
                    fieldname: fieldname.into(),
                    label: df["label"].as_str().unwrap_or(fieldname).into(),
                    fieldtype: fieldtype.into(),
                    options: df["options"].as_str().unwrap_or_default().into(),
                    width: 0.0,
                    hidden: false,
                },
            };
            if root != doctype || matches!(fieldtype, "Select" | "Link" | "Data" | "Int" |
                "Check" | "Dynamic Link" | "Autocomplete" | "Date") {
                if !self.fields.iter().any(|other| other.field == option.field) {
                    self.fields.push(option.clone());
                }
            }
            if fieldname != "docstatus" && matches!(fieldtype, "Int" | "Float" | "Currency" | "Percent" | "Duration")
                && !self.numbers.iter().any(|other| other.field == option.field) {
                self.numbers.push(option);
            }
        }
    }

    pub fn labels(options: &[GroupOption], root: &str) -> Vec<String> {
        options.iter().map(|option| {
            if option.field.doctype == root { option.column.label.clone() }
            else { format!("{} ({})", option.column.label, option.field.doctype) }
        }).collect()
    }

    pub fn saved(&self, root: &str, settings: &Value) -> Option<BuilderGroup> {
        let find = |options: &[GroupOption], key: &str| {
            let name = settings[key].as_str()?;
            options.iter().find(|option| option.field.sql_name() == name ||
                (option.field.fieldname == name && (key != "group_by" || option.field.doctype == root)))
                .map(|option| option.field.clone())
        };
        let field = find(&self.fields, "group_by")?;
        let aggregate = match settings["aggregate_function"].as_str()? {
            "count" => BuilderAggregate::Count,
            "sum" => BuilderAggregate::Sum(find(&self.numbers, "aggregate_on")?),
            "avg" => BuilderAggregate::Average(find(&self.numbers, "aggregate_on")?),
            _ => return None,
        };
        let source = match &aggregate {
            BuilderAggregate::Sum(source) | BuilderAggregate::Average(source) => &source.doctype,
            BuilderAggregate::Count => root,
        };
        (source == root || source == field.doctype).then_some(BuilderGroup { field, aggregate })
    }

    pub fn apply_columns(&self, group: &BuilderGroup, columns: &mut [ReportColumn]) {
        let Some((group_column, aggregates)) = columns.split_first_mut() else { return };
        if let Some(option) = self.fields.iter().find(|option| option.field == group.field) {
            *group_column = ReportColumn { fieldname: group_column.fieldname.clone(), ..option.column.clone() };
        }
        let Some(column) = aggregates.iter_mut().find(|column| column.fieldname == "_aggregate_column") else { return };
        let (field, function) = match &group.aggregate {
            BuilderAggregate::Count => {
                column.label = "Count".into();
                column.fieldtype = "Int".into();
                column.width = 200.0;
                return;
            }
            BuilderAggregate::Sum(field) => (field, "Sum"),
            BuilderAggregate::Average(field) => (field, "Average"),
        };
        if let Some(option) = self.numbers.iter().find(|option| &option.field == field) {
            column.label = format!("{function} of {}", option.column.label);
            column.fieldtype = option.column.fieldtype.clone();
            column.options = option.column.options.clone();
            if (function == "Average" && column.fieldtype == "Int") ||
                (column.fieldtype == "Currency" && !column.options.is_empty() &&
                    !column.options.contains(':') && column.options != group.field.fieldname) {
                column.fieldtype = "Float".into();
                column.options.clear();
            }
            if column.fieldtype == "Currency" && column.options == group.field.fieldname {
                if field.doctype == group.field.doctype {
                    column.options.clone_from(&group_column.fieldname);
                } else {
                    column.options.clear();
                }
            }
        }
    }
}
