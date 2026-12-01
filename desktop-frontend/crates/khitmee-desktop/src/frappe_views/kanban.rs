use khitmee_erp::views::{KanbanBoard, KanbanColumn};
use khitmee_erp::ErpClient;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KanbanColumnViewModel {
    pub name: String,
    pub title: String,
    pub indicator: String,
    pub count_text: String,
    pub cards: Vec<KanbanCardViewModel>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KanbanViewState {
    pub doctype: String,
    pub boards: Vec<KanbanBoard>,
    pub active_board_name: String,
    pub columns: Vec<KanbanColumnViewModel>,
    pub status_message: String,
    pub loading: bool,
}

impl KanbanViewState {
    pub fn load_from_erp(
        client: &ErpClient,
        doctype: &str,
        preferred_board: Option<&str>,
    ) -> Result<Self, String> {
        let boards = client
            .get_kanban_boards(doctype)
            .map_err(|err| format!("Failed to load Kanban boards for {doctype}: {err}"))?;
        if boards.is_empty() {
            return Ok(Self {
                doctype: doctype.to_owned(),
                boards,
                active_board_name: String::new(),
                columns: Vec::new(),
                status_message: format!("No Kanban boards configured for {doctype}."),
                loading: false,
            });
        }

        let active_board = preferred_board
            .and_then(|wanted| boards.iter().find(|b| b.name == wanted))
            .unwrap_or(&boards[0])
            .clone();

        let field_name = if active_board.field_name.is_empty() {
            "status".to_owned()
        } else {
            active_board.field_name.clone()
        };

        let docs_payload = client
            .document_list_raw(
                doctype,
                &[field_name.clone(), "modified".to_owned(), "owner".to_owned()],
                json!([]),
                0,
                200,
                "modified desc",
            )
            .unwrap_or(Value::Null);
        let doc_index = index_kanban_documents(&docs_payload, &field_name);
        let columns = build_kanban_columns(&active_board, &doc_index);

        Ok(Self {
            doctype: doctype.to_owned(),
            active_board_name: active_board.name.clone(),
            boards,
            columns,
            status_message: String::new(),
            loading: false,
        })
    }

    pub fn select_board(&mut self, board_name: &str) -> bool {
        let Some(board) = self.boards.iter().find(|b| b.name == board_name).cloned() else {
            return false;
        };
        self.active_board_name = board.name.clone();
        self.columns = build_kanban_columns(&board, &HashMap::new());
        true
    }

    pub fn move_card_local(
        &mut self,
        card_name: &str,
        from_column: &str,
        to_column: &str,
    ) -> Result<(usize, usize, Vec<String>), String> {
        if from_column == to_column {
            return Err("Source and destination columns are identical.".to_owned());
        }
        let from_idx = self
            .columns
            .iter()
            .position(|c| c.name == from_column)
            .ok_or_else(|| format!("Source column '{from_column}' not found."))?;
        let to_idx = self
            .columns
            .iter()
            .position(|c| c.name == to_column)
            .ok_or_else(|| format!("Destination column '{to_column}' not found."))?;

        let card_pos = self.columns[from_idx]
            .cards
            .iter()
            .position(|c| c.name == card_name)
            .ok_or_else(|| format!("Card '{card_name}' not found in '{from_column}'."))?;

        let mut card = self.columns[from_idx].cards.remove(card_pos);
        card.column_name = to_column.to_owned();
        card.badge = to_column.to_owned();
        let new_index = self.columns[to_idx].cards.len();
        self.columns[to_idx].cards.push(card);

        refresh_column_metadata(&mut self.columns);

        let updated_order: Vec<String> = self.columns[to_idx]
            .cards
            .iter()
            .map(|c| c.name.clone())
            .collect();

        if let Some(board) = self
            .boards
            .iter_mut()
            .find(|b| b.name == self.active_board_name)
        {
            for col in &mut board.columns {
                if col.column_name == from_column {
                    col.order.retain(|name| name != card_name);
                } else if col.column_name == to_column {
                    col.order = updated_order.clone();
                }
            }
        }

        Ok((card_pos, new_index, updated_order))
    }

    pub fn move_card_and_sync(
        &mut self,
        client: &ErpClient,
        card_name: &str,
        from_column: &str,
        to_column: &str,
    ) -> Result<(), String> {
        let (old_index, new_index, updated_order) =
            self.move_card_local(card_name, from_column, to_column)?;
        let board_name = self.active_board_name.clone();
        if let Err(single_err) = client.update_kanban_order_for_single_card(
            &board_name,
            card_name,
            from_column,
            to_column,
            old_index,
            new_index,
        ) {
            client
                .update_kanban_order(&board_name, to_column, &updated_order)
                .map_err(|order_err| {
                    format!("Kanban sync failed ({single_err}; fallback: {order_err})")
                })?;
        }
        self.status_message = format!("Moved {card_name} → {to_column}");
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct KanbanDocRecord {
    pub name: String,
    pub status: String,
    pub subtitle: String,
    pub meta: String,
}

pub fn index_kanban_documents(
    payload: &Value,
    field_name: &str,
) -> HashMap<String, KanbanDocRecord> {
    let mut map = HashMap::new();
    let Some(keys) = payload.get("keys").and_then(Value::as_array) else {
        return map;
    };
    let Some(values) = payload.get("values").and_then(Value::as_array) else {
        return map;
    };
    let key_names: Vec<&str> = keys.iter().filter_map(Value::as_str).collect();
    let name_idx = key_names.iter().position(|k| *k == "name").unwrap_or(0);
    let field_idx = key_names.iter().position(|k| *k == field_name);
    let owner_idx = key_names.iter().position(|k| *k == "owner");
    let modified_idx = key_names.iter().position(|k| *k == "modified");

    for row in values {
        let Some(cells) = row.as_array() else {
            continue;
        };
        let Some(name) = cells.get(name_idx).and_then(Value::as_str) else {
            continue;
        };
        let status = field_idx
            .and_then(|i| cells.get(i))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let owner = owner_idx
            .and_then(|i| cells.get(i))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let modified = modified_idx
            .and_then(|i| cells.get(i))
            .and_then(Value::as_str)
            .map(|s| s.chars().take(10).collect::<String>())
            .unwrap_or_default();
        map.insert(
            name.to_owned(),
            KanbanDocRecord {
                name: name.to_owned(),
                status,
                subtitle: owner,
                meta: modified,
            },
        );
    }
    map
}

pub fn build_kanban_columns(
    board: &KanbanBoard,
    doc_index: &HashMap<String, KanbanDocRecord>,
) -> Vec<KanbanColumnViewModel> {
    let active_cols: Vec<&KanbanColumn> = board
        .columns
        .iter()
        .filter(|c| !c.status.eq_ignore_ascii_case("Archived"))
        .collect();

    let mut placed: HashMap<String, bool> = HashMap::new();
    let mut columns: Vec<KanbanColumnViewModel> = active_cols
        .iter()
        .map(|col| {
            let theme = indicator_to_theme(&col.indicator);
            let mut cards = Vec::new();
            for doc_name in &col.order {
                placed.insert(doc_name.clone(), true);
                let rec = doc_index.get(doc_name);
                cards.push(KanbanCardViewModel {
                    name: doc_name.clone(),
                    title: doc_name.clone(),
                    subtitle: rec.map(|r| r.subtitle.clone()).unwrap_or_default(),
                    meta: rec.map(|r| r.meta.clone()).unwrap_or_default(),
                    badge: col.column_name.clone(),
                    badge_theme: theme.clone(),
                    column_name: col.column_name.clone(),
                    can_move_left: false,
                    can_move_right: false,
                    left_column: String::new(),
                    right_column: String::new(),
                });
            }
            KanbanColumnViewModel {
                name: col.column_name.clone(),
                title: col.column_name.clone(),
                indicator: col.indicator.clone(),
                count_text: cards.len().to_string(),
                cards,
            }
        })
        .collect();

    // Append documents whose status matches a column even if not yet listed in `order`.
    for rec in doc_index.values() {
        if placed.contains_key(&rec.name) {
            continue;
        }
        if let Some(col) = columns.iter_mut().find(|c| c.name == rec.status) {
            let theme = indicator_to_theme(&col.indicator);
            col.cards.push(KanbanCardViewModel {
                name: rec.name.clone(),
                title: rec.name.clone(),
                subtitle: rec.subtitle.clone(),
                meta: rec.meta.clone(),
                badge: col.name.clone(),
                badge_theme: theme,
                column_name: col.name.clone(),
                can_move_left: false,
                can_move_right: false,
                left_column: String::new(),
                right_column: String::new(),
            });
        }
    }

    refresh_column_metadata(&mut columns);
    columns
}

fn refresh_column_metadata(columns: &mut [KanbanColumnViewModel]) {
    let col_names: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
    let total = col_names.len();
    for (idx, col) in columns.iter_mut().enumerate() {
        col.count_text = col.cards.len().to_string();
        let left = if idx > 0 {
            col_names[idx - 1].clone()
        } else {
            String::new()
        };
        let right = if idx + 1 < total {
            col_names[idx + 1].clone()
        } else {
            String::new()
        };
        let theme = indicator_to_theme(&col.indicator);
        for card in &mut col.cards {
            card.column_name = col.name.clone();
            card.badge_theme = theme.clone();
            card.can_move_left = idx > 0;
            card.can_move_right = idx + 1 < total;
            card.left_column = left.clone();
            card.right_column = right.clone();
        }
    }
}

fn indicator_to_theme(indicator: &str) -> String {
    match indicator.trim().to_ascii_lowercase().as_str() {
        "green" => "green".to_owned(),
        "blue" | "cyan" => "blue".to_owned(),
        "red" => "red".to_owned(),
        "orange" | "amber" | "yellow" => "amber".to_owned(),
        "purple" => "purple".to_owned(),
        _ => "gray".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_board() -> KanbanBoard {
        KanbanBoard {
            name: "Work Orders".to_owned(),
            reference_doctype: "Task".to_owned(),
            field_name: "status".to_owned(),
            private: false,
            columns: vec![
                KanbanColumn {
                    column_name: "Open".to_owned(),
                    status: "Active".to_owned(),
                    indicator: "Blue".to_owned(),
                    order: vec!["TASK-001".to_owned(), "TASK-002".to_owned()],
                },
                KanbanColumn {
                    column_name: "Working".to_owned(),
                    status: "Active".to_owned(),
                    indicator: "Orange".to_owned(),
                    order: vec!["TASK-003".to_owned()],
                },
                KanbanColumn {
                    column_name: "Completed".to_owned(),
                    status: "Active".to_owned(),
                    indicator: "Green".to_owned(),
                    order: vec![],
                },
            ],
        }
    }

    #[test]
    fn moves_card_between_columns_and_updates_neighbors() {
        let board = sample_board();
        let columns = build_kanban_columns(&board, &HashMap::new());
        let mut state = KanbanViewState {
            doctype: "Task".to_owned(),
            active_board_name: board.name.clone(),
            boards: vec![board],
            columns,
            status_message: String::new(),
            loading: false,
        };

        assert!(!state.columns[0].cards[0].can_move_left);
        assert!(state.columns[0].cards[0].can_move_right);
        assert_eq!(state.columns[0].cards[0].right_column, "Working");

        let (old_idx, new_idx, order) = state
            .move_card_local("TASK-001", "Open", "Working")
            .expect("move should succeed");
        assert_eq!(old_idx, 0);
        assert_eq!(new_idx, 1);
        assert_eq!(order, vec!["TASK-003", "TASK-001"]);
        assert_eq!(state.columns[0].count_text, "1");
        assert_eq!(state.columns[1].count_text, "2");
        assert!(state.columns[1].cards[1].can_move_left);
        assert!(state.columns[1].cards[1].can_move_right);
        assert_eq!(state.columns[1].cards[1].left_column, "Open");
        assert_eq!(state.columns[1].cards[1].right_column, "Completed");
    }
}
