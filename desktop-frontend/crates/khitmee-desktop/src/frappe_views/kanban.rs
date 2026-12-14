//! Kanban board (`/app/<doctype>/view/kanban/<board>`), see `ORACLE.md` section 2.
//!
//! Slint card structs are filled field-by-field by `frappe_core`, so the card
//! footer travels as `left_column` (assignee initial), `right_column` (further
//! assignees) and `meta` (age).

use crate::format;
use crate::frappe_views::tidy_error;
use crate::frappe_core::boot::frappe_tz_offset_secs;
use chrono::NaiveDateTime;
use khitmee_erp::sysdefaults::SysDefaults;
use khitmee_erp::views::{retry_when_busy, KanbanBoard, KanbanCardField};
use khitmee_erp::ErpClient;
use serde_json::{json, Map, Value};
use std::collections::HashSet;

/// Card name the view sends through `card-moved` to ask for a column's next page.
pub const LOAD_MORE_CARD: &str = "__more__";
const PAGE_LENGTH: usize = 20;
const MAX_CARD_FIELDS: usize = 6;
const SYSTEM_FIELDS: [&str; 6] = [
    "name",
    "docstatus",
    "creation",
    "modified",
    "owner",
    "modified_by",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KanbanCardViewModel {
    pub name: String,
    pub title: String,
    pub subtitle: String,
    pub meta: String,
    pub badge: String,
    pub badge_theme: String,
    pub column_name: String,
    pub can_move_left: bool,
    pub can_move_right: bool,
    pub left_column: String,
    pub right_column: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KanbanColumnViewModel {
    pub name: String,
    pub title: String,
    pub indicator: String,
    pub count_text: String,
    pub cards: Vec<KanbanCardViewModel>,
}

/// What is needed to reload a board when only the board name arrives.
#[derive(Clone)]
pub struct KanbanSource {
    client: ErpClient,
    context: CardContext,
}

impl std::fmt::Debug for KanbanSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("KanbanSource")
    }
}

#[derive(Clone, Debug, Default)]
pub struct KanbanViewState {
    pub doctype: String,
    pub boards: Vec<KanbanBoard>,
    pub active_board_name: String,
    pub columns: Vec<KanbanColumnViewModel>,
    pub status_message: String,
    pub move_error: String,
    pub loading: bool,
    pub standard_filters: std::collections::BTreeMap<String, String>,
    pub(super) source: Option<KanbanSource>,
}

/// DocType facts needed to turn a document into a card.
#[derive(Clone, Debug, Default)]
pub struct CardContext {
    pub fields: Vec<Value>,
    pub title_field: String,
    pub defaults: SysDefaults,
    /// Current wall-clock time in the site's time zone.
    pub site_now: Option<NaiveDateTime>,
}

impl CardContext {
    pub fn from_meta(metadata: &Value, doctype: &str, defaults: SysDefaults) -> Self {
        let document = metadata
            .get("docs")
            .and_then(Value::as_array)
            .and_then(|docs| docs.iter().find(|doc| text(doc, "name") == doctype));
        Self {
            fields: document
                .and_then(|doc| doc.get("fields"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            title_field: document
                .map(|doc| text(doc, "title_field").to_owned())
                .unwrap_or_default(),
            defaults,
            site_now: None,
        }
    }

    fn field(&self, fieldname: &str) -> Option<&Value> {
        self.fields
            .iter()
            .find(|field| text(field, "fieldname") == fieldname)
    }

    fn has(&self, fieldname: &str) -> bool {
        SYSTEM_FIELDS.contains(&fieldname) || self.field(fieldname).is_some()
    }

    fn title_field_for(&self, board: &KanbanBoard) -> String {
        let usable = |name: &str| {
            self.field(name).is_some_and(|field| {
                matches!(
                    text(field, "fieldtype"),
                    "Data" | "Text" | "Small Text" | "Text Editor"
                )
            })
        };
        if board.title_field == "name" {
            return "name".to_owned();
        }
        [&board.title_field, &self.title_field]
            .into_iter()
            .find(|name| usable(name))
            .cloned()
            .or_else(|| {
                self.fields
                    .iter()
                    .map(|field| text(field, "fieldname"))
                    .find(|name| usable(name))
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| "name".to_owned())
    }

    /// The rows shown on a card: the board's card fields, else the DocType's
    /// list-view (or mandatory) value fields.
    pub fn card_fields(&self, board: &KanbanBoard) -> Vec<KanbanCardField> {
        let title = self.title_field_for(board);
        let configured: Vec<KanbanCardField> = board
            .card_fields
            .iter()
            .filter(|field| self.has(&field.fieldname))
            .cloned()
            .collect();
        let chosen = if configured.is_empty() {
            let by_flag = |flag: &str| -> Vec<KanbanCardField> {
                self.fields
                    .iter()
                    .filter(|field| flagged(field, flag) && is_card_value_field(field))
                    .take(MAX_CARD_FIELDS)
                    .map(|field| KanbanCardField {
                        fieldname: text(field, "fieldname").to_owned(),
                        label: String::new(),
                        icon: String::new(),
                    })
                    .collect()
            };
            let listed = by_flag("in_list_view");
            if listed.is_empty() {
                by_flag("reqd")
            } else {
                listed
            }
        } else {
            configured
        };
        chosen
            .into_iter()
            .filter(|field| {
                field.fieldname != title
                    && field.fieldname != "name"
                    && field.fieldname != board.field_name
            })
            .collect()
    }

    /// Fields requested from `get_kanban_board_data`.
    pub fn query_fields(&self, board: &KanbanBoard) -> Vec<String> {
        let mut fields: Vec<String> = ["name", "docstatus", "creation", "modified", "owner"]
            .iter()
            .map(|field| (*field).to_owned())
            .collect();
        let mut add = |name: &str| {
            if !name.is_empty() && !fields.iter().any(|field| field == name) {
                fields.push(name.to_owned());
            }
        };
        add(&board.field_name);
        for name in ["_assign", "_liked_by", "_user_tags"] {
            add(name);
        }
        for name in ["priority", "color", "exp_end_date", "end_date", "due_date"] {
            if self.field(name).is_some() {
                add(name);
            }
        }
        let title = self.title_field_for(board);
        let cards = self.card_fields(board);
        for name in cards.iter().map(|field| field.fieldname.as_str())
            .chain([self.title_field.as_str(), title.as_str()])
        {
            add(name);
            if let Some(field) = self.field(name).filter(|field| text(field, "fieldtype") == "Currency") {
                let options = text(field, "options").trim();
                if self.field(options).is_some() {
                    add(options);
                }
            }
        }
        fields
    }

    fn display(&self, document: &Map<String, Value>, fieldname: &str) -> String {
        let value = document.get(fieldname).unwrap_or(&Value::Null);
        let field = self.field(fieldname).unwrap_or(&Value::Null);
        let fieldtype = text(field, "fieldtype");
        if fieldtype == "Currency" {
            let number = value.as_f64().or_else(|| value.as_str()?.trim().parse().ok());
            if let Some(number) = number {
                let currency = format::currency_from_options(text(field, "options"), |key| document.get(key)?.as_str());
                return format::format_currency(number, currency, &self.defaults);
            }
        }
        match value {
            Value::Null => String::new(),
            Value::String(raw) if raw.is_empty() => String::new(),
            Value::String(raw) if matches!(fieldtype, "Date" | "Datetime") => {
                format::format_date(raw, &self.defaults)
            }
            Value::String(raw) => raw.split_whitespace().collect::<Vec<_>>().join(" "),
            Value::Number(number) => {
                let number = number.as_f64().unwrap_or(0.0);
                match fieldtype {
                    "Float" | "Percent" => {
                        format::format_number(number, self.defaults.float_precision, &self.defaults)
                    }
                    _ => format::format_number(number, 0, &self.defaults),
                }
            }
            other => other.to_string(),
        }
    }

    pub fn card(
        &self,
        board: &KanbanBoard,
        column: &str,
        document: &Map<String, Value>,
    ) -> Option<KanbanCardViewModel> {
        let name = match document.get("name")? {
            Value::String(name) => name.clone(),
            other => other.to_string(),
        };
        let title = Some(self.display(document, &self.title_field_for(board)))
            .filter(|title| !title.is_empty())
            .unwrap_or_else(|| name.clone());
        let mut rows = Vec::new();
        let mut priority = String::new();
        for field in self.card_fields(board) {
            let value = self.display(document, &field.fieldname);
            if field.fieldname == "priority" {
                priority = value;
                continue;
            }
            let label = if field.label.is_empty() {
                self.field(&field.fieldname)
                    .map(|meta| text(meta, "label").to_owned())
                    .filter(|label| !label.is_empty())
                    .unwrap_or_else(|| field.fieldname.clone())
            } else {
                field.label.clone()
            };
            rows.push(match (value.is_empty(), field.icon.is_empty()) {
                (false, false) => value,
                (false, true) => format!("{label}: {value}"),
                (true, false) => format!("Set {label}…"),
                (true, true) => format!("{label}: —"),
            });
        }
        let badge_theme = match priority.to_ascii_lowercase().as_str() {
            "high" | "urgent" => "red",
            "medium" => "amber",
            _ => "grey",
        };
        let assignees: Vec<String> = document
            .get("_assign")
            .and_then(Value::as_str)
            .and_then(|raw| serde_json::from_str(raw).ok())
            .unwrap_or_default();
        let age_field = if board.footer_date_field.eq_ignore_ascii_case("creation") {
            "creation"
        } else {
            "modified"
        };
        let age = document
            .get(age_field)
            .and_then(Value::as_str)
            .zip(self.site_now)
            .map(|(stamp, now)| short_age(stamp, now))
            .unwrap_or_default();
        Some(KanbanCardViewModel {
            name,
            title,
            subtitle: rows.join("\n"),
            meta: age,
            badge: priority,
            badge_theme: badge_theme.to_owned(),
            column_name: column.to_owned(),
            can_move_left: false,
            can_move_right: false,
            left_column: assignees
                .first()
                .filter(|_| board.show_assigned_to)
                .and_then(|user| user.chars().next())
                .map(|initial| initial.to_uppercase().to_string())
                .unwrap_or_default(),
            right_column: if board.show_assigned_to && assignees.len() > 1 {
                format!("+{}", assignees.len() - 1)
            } else {
                String::new()
            },
        })
    }
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn flagged(field: &Value, key: &str) -> bool {
    field.get(key).and_then(Value::as_i64).unwrap_or(0) != 0
}

fn is_card_value_field(field: &Value) -> bool {
    !flagged(field, "hidden")
        && !matches!(
            text(field, "fieldtype"),
            "Section Break"
                | "Column Break"
                | "Tab Break"
                | "HTML"
                | "Button"
                | "Table"
                | "Table MultiSelect"
                | "Check"
                | "Fold"
                | "Heading"
                | "Image"
        )
}

/// The web's short "pretty date": `5 m`, `3 h`, `2 d`, `1 w`, `4 M`, `1 y`.
pub fn short_age(stamp: &str, now: NaiveDateTime) -> String {
    let Some(then) = stamp
        .get(..19)
        .and_then(|stamp| NaiveDateTime::parse_from_str(stamp, "%Y-%m-%d %H:%M:%S").ok())
    else {
        return String::new();
    };
    let seconds = (now - then).num_seconds().max(0);
    let days = (now.date() - then.date()).num_days().max(0);
    match (days, seconds) {
        (0, 0..=59) => "now".to_owned(),
        (0, 60..=3599) => format!("{} m", seconds / 60),
        (0, _) => format!("{} h", seconds / 3600),
        (1..=6, _) => format!("{days} d"),
        (7..=30, _) => format!("{} w", days / 7),
        (31..=364, _) => format!("{} M", days / 30),
        _ => format!("{} y", days / 365),
    }
}

fn site_now(client: &ErpClient) -> Option<NaiveDateTime> {
    let zone = client
        .post_method(
            "frappe.client.get_value",
            &json!({"doctype": "System Settings", "filters": "System Settings", "fieldname": "time_zone"}),
        )
        .ok()?;
    let now = chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now()).naive_utc();
    Some(now + chrono::Duration::seconds(frappe_tz_offset_secs(text(&zone, "time_zone"))))
}

/// Documents of one column of a `get_kanban_board_data` reply (`keys`/`values`).
pub fn expand_cards(cards: Option<&Value>) -> Vec<Map<String, Value>> {
    let Some(cards) = cards else {
        return Vec::new();
    };
    let Some(keys) = cards.get("keys").and_then(Value::as_array) else {
        return Vec::new();
    };
    cards
        .get("values")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(Value::as_array)
                .map(|row| {
                    keys.iter()
                        .zip(row)
                        .filter_map(|(key, value)| Some((key.as_str()?.to_owned(), value.clone())))
                        .collect()
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Board columns (archived ones skipped) filled from `get_kanban_board_data`.
pub fn build_kanban_columns(
    board: &KanbanBoard,
    data: &Value,
    context: &CardContext,
) -> Vec<KanbanColumnViewModel> {
    let mut columns: Vec<KanbanColumnViewModel> = board
        .columns
        .iter()
        .filter(|column| column.status != "Archived")
        .map(|column| {
            let entry = data
                .get("columns")
                .and_then(|columns| columns.get(&column.column_name));
            let mut cards: Vec<KanbanCardViewModel> =
                expand_cards(entry.and_then(|entry| entry.get("cards")))
                    .iter()
                    .filter_map(|document| context.card(board, &column.column_name, document))
                    .collect();
            if !board.use_kanban_v2 {
                sort_cards_by_saved_order(&mut cards, &column.order);
            }
            let total = entry
                .and_then(|entry| entry.get("total"))
                .and_then(Value::as_u64)
                .map(|total| total as usize)
                .unwrap_or(cards.len());
            KanbanColumnViewModel {
                name: column.column_name.clone(),
                title: column.column_name.clone(),
                indicator: column.indicator.to_ascii_lowercase(),
                count_text: total.max(cards.len()).to_string(),
                cards,
            }
        })
        .collect();
    refresh_move_flags(&mut columns);
    columns
}

fn refresh_move_flags(columns: &mut [KanbanColumnViewModel]) {
    let last = columns.len().saturating_sub(1);
    for (index, column) in columns.iter_mut().enumerate() {
        for card in &mut column.cards {
            card.column_name = column.name.clone();
            card.can_move_left = index > 0;
            card.can_move_right = index < last;
        }
    }
}

fn adjust_count(column: &mut KanbanColumnViewModel, delta: isize) {
    let count = column.count_text.parse::<isize>().unwrap_or(0) + delta;
    column.count_text = count.max(0).to_string();
}

fn sort_cards_by_saved_order(cards: &mut [KanbanCardViewModel], order: &[String]) {
    let mut ranks = std::collections::HashMap::with_capacity(order.len());
    for (index, name) in order.iter().enumerate() {
        ranks.entry(name.as_str()).or_insert(index);
    }
    cards.sort_by_key(|card| ranks.get(card.name.as_str()).copied().unwrap_or(usize::MAX));
}

impl KanbanViewState {
    pub fn load_from_erp(
        client: &ErpClient,
        doctype: &str,
        preferred_board: Option<&str>,
        standard_filters: std::collections::BTreeMap<String, String>,
    ) -> Result<Self, String> {
        let boards = retry_when_busy(|| client.get_kanban_boards(doctype))
            .map_err(|err| format!("Failed to load Kanban boards for {doctype}: {err}"))?;
        let mut state = Self {
            doctype: doctype.to_owned(),
            boards,
            standard_filters,
            ..Self::default()
        };
        let Some(first) = state.boards.first() else {
            return Ok(state);
        };
        let name = preferred_board
            .filter(|wanted| state.boards.iter().any(|board| board.name == *wanted))
            .unwrap_or(&first.name)
            .to_owned();
        let metadata = retry_when_busy(|| client.doctype_metadata_with_parent(doctype))
            .map_err(|err| format!("Failed to load {doctype}: {err}"))?;
        let mut context = CardContext::from_meta(&metadata, doctype, client.system_defaults());
        context.site_now = site_now(client);
        state.source = Some(KanbanSource {
            client: client.clone(),
            context,
        });
        state.load_board(&name)?;
        Ok(state)
    }

    pub fn failed(doctype: &str, message: &str) -> Self {
        Self {
            doctype: doctype.to_owned(),
            status_message: message.to_owned(),
            ..Self::default()
        }
    }

    fn load_board(&mut self, name: &str) -> Result<(), String> {
        let source = self.source.as_ref().ok_or("Not signed in.")?;
        let failed = |err: String| tidy_error(&format!("Failed to load Kanban board {name}: {err}"));
        let board = retry_when_busy(|| source.client.get_kanban_board(name))
            .map_err(|err| failed(err.to_string()))?;
        let fields = source.context.query_fields(&board);
        let query_board = self.with_standard_filters(&board);
        let data = retry_when_busy(|| source.client.kanban_board_data(&query_board, &self.doctype, &fields))
            .map_err(|err| failed(err.to_string()))?;
        self.columns = build_kanban_columns(&board, &data, &source.context);
        self.active_board_name = board.name.clone();
        if let Some(slot) = self.boards.iter_mut().find(|item| item.name == board.name) {
            *slot = board;
        }
        self.status_message.clear();
        Ok(())
    }

    pub fn select_board(&mut self, board_name: &str) -> bool {
        if !self.boards.iter().any(|board| board.name == board_name) {
            return false;
        }
        if let Err(message) = self.load_board(board_name) {
            self.status_message = message;
            return false;
        }
        true
    }

    pub fn active_board(&self) -> Option<&KanbanBoard> {
        self.boards
            .iter()
            .find(|board| board.name == self.active_board_name)
    }

    pub fn standard_filter_fields(&self) -> impl Iterator<Item = (&str, &str, &str)> {
        self.source.iter().flat_map(|source| &source.context.fields)
            .filter(|field| flagged(field, "in_standard_filter"))
            .filter_map(|field| {
                let key = field["fieldname"].as_str()?;
                Some((key, field["label"].as_str().unwrap_or(key),
                    self.standard_filters.get(key).map(String::as_str).unwrap_or_default()))
            })
    }

    fn with_standard_filters(&self, board: &KanbanBoard) -> KanbanBoard {
        let mut board = board.clone();
        let mut filters = serde_json::from_str::<Vec<Value>>(&board.filters).unwrap_or_default();
        filters.extend(self.standard_filters.iter().map(|(field, value)| {
            let fieldtype = self.source.as_ref()
                .and_then(|source| source.context.fields.iter().find(|item| item["fieldname"] == *field))
                .and_then(|field| field["fieldtype"].as_str());
            if fieldtype == Some("Data") {
                serde_json::json!([self.doctype, field, "like", format!("%{value}%")])
            } else {
                serde_json::json!([self.doctype, field, "=", value])
            }
        }));
        board.filters = serde_json::Value::Array(filters).to_string();
        board
    }

    /// Appends the next page of a column.
    pub fn load_more(&mut self, column_name: &str) -> Result<(), String> {
        let active_board = self.boards.iter().find(|board| board.name == self.active_board_name);
        let (Some(source), Some(board)) = (self.source.as_ref(), active_board) else {
            return Ok(());
        };
        let Some(index) = self.columns.iter().position(|column| column.name == column_name) else {
            return Ok(());
        };
        let page = source.client.kanban_column_page(
            &self.with_standard_filters(board),
            &self.doctype,
            &source.context.query_fields(board),
            column_name,
            self.columns[index].cards.len(),
            PAGE_LENGTH,
        );
        match page {
            Ok(page) => {
                let cards: Vec<KanbanCardViewModel> = expand_cards(page.get("cards"))
                    .iter()
                    .filter_map(|document| source.context.card(board, column_name, document))
                    .collect();
                self.columns[index].cards.extend(cards);
                if !board.use_kanban_v2 {
                    if let Some(column) = board.columns.iter().find(|column| column.column_name == column_name) {
                        sort_cards_by_saved_order(&mut self.columns[index].cards, &column.order);
                    }
                }
                refresh_move_flags(&mut self.columns);
                Ok(())
            }
            Err(err) => {
                self.status_message = format!("Could not load more cards: {err}");
                Err(self.status_message.clone())
            }
        }
    }

    /// Returns the old and new indices within their respective columns.
    pub fn move_card_local(
        &mut self,
        card_name: &str,
        from_column: &str,
        to_column: &str,
        slot: usize,
    ) -> Result<(usize, usize), String> {
        let position = |name: &str| {
            self.columns
                .iter()
                .position(|column| column.name == name)
                .ok_or_else(|| format!("Column '{name}' not found."))
        };
        let from = position(from_column)?;
        let to = position(to_column)?;
        let old = self.columns[from]
            .cards
            .iter()
            .position(|card| card.name == card_name)
            .ok_or_else(|| format!("Card '{card_name}' not found in '{from_column}'."))?;
        let card = self.columns[from].cards.remove(old);
        let new = slot.min(self.columns[to].cards.len());
        self.columns[to].cards.insert(new, card);
        if from != to {
            adjust_count(&mut self.columns[from], -1);
            adjust_count(&mut self.columns[to], 1);
        }
        refresh_move_flags(&mut self.columns);
        Ok((old, new))
    }

    /// Moves a card and rolls it back if Desk rejects the write.
    pub fn move_card_and_sync(
        &mut self,
        client: &ErpClient,
        card_name: &str,
        from_column: &str,
        to_column: &str,
        slot: usize,
    ) -> Result<(), String> {
        let Some(board_index) = self.boards.iter().position(|board| board.name == self.active_board_name) else {
            return Err("No active Kanban board.".to_owned());
        };
        let same_column = from_column == to_column;
        if same_column && self.boards[board_index].use_kanban_v2 {
            return Ok(());
        }
        let before = self.columns.clone();
        let (old, new) = self.move_card_local(card_name, from_column, to_column, slot)?;
        if same_column && old == new {
            return Ok(());
        }
        let board = &mut self.boards[board_index];
        let written = if board.use_kanban_v2 {
            client.set_field_value(&self.doctype, card_name, &board.field_name, to_column)
                .map(|document| document[&board.field_name].as_str()
                    .filter(|saved| *saved != to_column).map(str::to_owned))
        } else {
            let order_for = |column: &str| {
                let saved = board.columns.iter().find(|entry| entry.column_name == column)
                    .into_iter().flat_map(|entry| entry.order.iter());
                let loaded = before.iter().find(|entry| entry.name == column)
                    .into_iter().flat_map(|entry| entry.cards.iter().map(|card| &card.name));
                let mut seen = HashSet::new();
                saved.chain(loaded)
                    .filter(|name| name.as_str() != card_name && seen.insert(name.as_str()))
                    .cloned()
                    .collect::<Vec<_>>()
            };
            let mut to_order = order_for(to_column);
            let cards = &self.columns.iter().find(|column| column.name == to_column).unwrap().cards;
            let rank = |card: &KanbanCardViewModel| to_order.iter().position(|name| name == &card.name);
            let index = cards.get(new + 1).and_then(rank)
                .or_else(|| new.checked_sub(1).and_then(|prev| rank(&cards[prev])).map(|rank| rank + 1))
                .unwrap_or(new.min(to_order.len()));
            to_order.insert(index, card_name.to_owned());
            let from_order = if same_column { to_order.clone() } else { order_for(from_column) };
            client.update_kanban_order_for_single_card(
                &board.name, card_name, from_column, to_column, &from_order, &to_order,
            ).map(|_| {
                for (name, order) in [(from_column, from_order), (to_column, to_order)] {
                    if let Some(column) = board.columns.iter_mut().find(|entry| entry.column_name == name) {
                        column.order = order;
                    }
                }
                None
            })
        };
        match written {
            Ok(saved) => {
                self.status_message.clear();
                self.move_error.clear();
                if let Some(saved) = saved {
                    if self.columns.iter().any(|column| column.name == saved) {
                        self.move_card_local(card_name, to_column, &saved, 0)?;
                    } else if let Some(column) = self.columns.iter_mut().find(|column| column.name == to_column) {
                        column.cards.remove(new);
                        adjust_count(column, -1);
                    }
                    self.move_error = "The card was saved in another column".into();
                }
                Ok(())
            }
            Err(err) => {
                self.columns = before;
                self.move_error = khitmee_erp::friendly_message(err.as_ref());
                Err(self.move_error.clone())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use khitmee_erp::views::parse_kanban_boards;

    fn board() -> KanbanBoard {
        parse_kanban_boards(&json!([{
            "name": "Task Status", "reference_doctype": "Task", "field_name": "status",
            "title_field": "subject", "show_assigned_to": 1, "use_kanban_v2": 1,
            "card_fields": [
                {"fieldname": "project", "label": "", "icon": "folder"},
                {"fieldname": "exp_end_date", "label": "", "icon": "calendar"},
                {"fieldname": "priority", "label": "", "icon": "flag"}
            ],
            "columns": [
                {"column_name": "Open", "status": "Active", "indicator": "Orange"},
                {"column_name": "Working", "status": "Active", "indicator": "Blue"},
                {"column_name": "Old", "status": "Archived", "indicator": "Gray"}
            ]
        }]))
        .remove(0)
    }

    fn context() -> CardContext {
        let mut context = CardContext::from_meta(
            &json!({"docs": [{"name": "Task", "title_field": "subject", "fields": [
                {"fieldname": "subject", "label": "Subject", "fieldtype": "Data"},
                {"fieldname": "project", "label": "Project", "fieldtype": "Link"},
                {"fieldname": "exp_end_date", "label": "Expected End Date", "fieldtype": "Datetime"},
                {"fieldname": "priority", "label": "Priority", "fieldtype": "Select", "in_list_view": 1},
                {"fieldname": "status", "label": "Status", "fieldtype": "Select", "in_list_view": 1}
            ]}]}),
            "Task",
            SysDefaults::default(),
        );
        context.site_now =
            NaiveDateTime::parse_from_str("2026-12-02 10:00:00", "%Y-%m-%d %H:%M:%S").ok();
        context
    }

    fn data() -> Value {
        json!({"columns": {"Open": {"total": 3, "cards": {
            "keys": ["name", "subject", "priority", "modified", "_assign", "exp_end_date", "project"],
            "values": [
                ["TASK-1", "First", "High", "2026-11-30 10:00:00.000000", "[\"admin@x.com\",\"b@x.com\"]", "2026-12-05 00:00:00", null],
                ["TASK-2", "Second", "Low", "2026-12-02 09:00:00", null, null, "PROJ-1"]
            ]}}, "Working": {"total": 0, "cards": []}}})
    }

    #[test]
    fn builds_columns_and_cards_like_the_web() {
        let columns = build_kanban_columns(&board(), &data(), &context());
        assert_eq!(columns.len(), 2, "archived columns are skipped");
        assert_eq!(columns[0].count_text, "3");
        assert_eq!(columns[0].indicator, "orange");
        let first = &columns[0].cards[0];
        assert_eq!(first.title, "First");
        assert_eq!(first.subtitle, "Set Project…\n2026-12-05");
        assert_eq!((first.badge.as_str(), first.badge_theme.as_str()), ("High", "red"));
        assert_eq!(first.meta, "2 d");
        assert_eq!((first.left_column.as_str(), first.right_column.as_str()), ("A", "+1"));
        assert!(first.can_move_right && !first.can_move_left);
        assert_eq!(columns[0].cards[1].meta, "1 h");
        assert_eq!(columns[0].cards[1].subtitle, "PROJ-1\nSet Expected End Date…");
        assert!(columns[1].cards.is_empty());
    }

    #[test]
    fn query_fields_include_title_column_and_card_fields() {
        let fields = context().query_fields(&board());
        for wanted in ["name", "subject", "status", "_assign", "priority", "exp_end_date", "project"] {
            assert!(fields.iter().any(|field| field == wanted), "{wanted}");
        }
        let mut plain = board();
        plain.card_fields.clear();
        let listed = context().card_fields(&plain);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].fieldname, "priority");
    }

    #[test]
    fn moves_cards_and_keeps_counts() {
        let mut state = KanbanViewState {
            columns: build_kanban_columns(&board(), &data(), &context()),
            ..KanbanViewState::default()
        };
        state.move_card_local("TASK-2", "Open", "Working", 0).unwrap();
        assert_eq!(state.columns[0].count_text, "2");
        assert_eq!(state.columns[1].count_text, "1");
        assert_eq!(state.columns[1].cards[0].column_name, "Working");
        assert!(state.columns[1].cards[0].can_move_left);
        assert_eq!(state.move_card_local("TASK-2", "Working", "Working", 0), Ok((0, 0)));
        assert!(state.move_card_local("TASK-9", "Open", "Working", 0).is_err());
    }

    #[test]
    fn tolerates_odd_payloads() {
        for payload in [json!(null), json!({"columns": 3}), json!({"columns": {"Open": {"cards": {"keys": 1}}}})] {
            let columns = build_kanban_columns(&board(), &payload, &context());
            assert!(columns.iter().all(|column| column.cards.is_empty()));
        }
        assert_eq!(short_age("nonsense", context().site_now.unwrap()), "");
    }
}
