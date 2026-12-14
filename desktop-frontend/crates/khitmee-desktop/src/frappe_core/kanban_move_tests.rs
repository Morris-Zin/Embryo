use super::desktop_test_support::*;
use super::*;
use crate::frappe_views::kanban::{
    KanbanCardViewModel, KanbanColumnViewModel, KanbanViewState,
};
use i_slint_backend_testing::ElementHandle;
use khitmee_erp::views::{KanbanBoard, KanbanColumn};
use serde_json::{json, Value};
use slint::{platform::{PointerEventButton, WindowEvent}, LogicalPosition, Model};

const SET_VALUE: &str = "POST /api/method/frappe.client.set_value";
const UPDATE_ORDER: &str = "POST /api/method/frappe.desk.doctype.kanban_board.kanban_board.update_order_for_single_card";
const BOARD: &str = "ToDo Status";
const OPEN_CARD: &str = "TODO-OPEN-1";
const CLOSED_CARD: &str = "TODO-CLOSED-1";

fn card(name: &str, column: &str) -> KanbanCardViewModel {
    KanbanCardViewModel {
        name: name.into(),
        title: name.into(),
        subtitle: String::new(),
        meta: String::new(),
        badge: String::new(),
        badge_theme: String::new(),
        column_name: column.into(),
        can_move_left: column == "Closed",
        can_move_right: column == "Open",
        left_column: String::new(),
        right_column: String::new(),
    }
}

fn kanban_state(use_kanban_v2: bool) -> KanbanViewState {
    let columns = vec![
        KanbanColumn {
            column_name: "Open".into(),
            status: "Active".into(),
            indicator: "Orange".into(),
            order: vec![OPEN_CARD.into(), "TODO-OPEN-OTHER".into()],
        },
        KanbanColumn {
            column_name: "Closed".into(),
            status: "Active".into(),
            indicator: "Green".into(),
            order: vec![CLOSED_CARD.into(), "TODO-CLOSED-OTHER".into()],
        },
    ];
    let mut state = KanbanViewState::default();
    state.doctype = DOCTYPE.into();
    state.boards = vec![KanbanBoard {
        name: BOARD.into(),
        reference_doctype: DOCTYPE.into(),
        field_name: "status".into(),
        private: false,
        columns,
        title_field: "name".into(),
        card_fields: vec![],
        filters: "[]".into(),
        use_kanban_v2,
        show_assigned_to: false,
        footer_date_field: "modified".into(),
    }];
    state.active_board_name = BOARD.into();
    state.columns = vec![
        KanbanColumnViewModel {
            name: "Open".into(),
            title: "Open".into(),
            indicator: "orange".into(),
            count_text: "1".into(),
            cards: vec![card(OPEN_CARD, "Open")],
        },
        KanbanColumnViewModel {
            name: "Closed".into(),
            title: "Closed".into(),
            indicator: "green".into(),
            count_text: "1".into(),
            cards: vec![card(CLOSED_CARD, "Closed")],
        },
    ];
    state
}

#[test]
fn dragging_a_card_to_the_closed_lane_writes_its_status() {
    drag_to_closed(true, SET_VALUE, json!({
        "doctype": DOCTYPE, "name": OPEN_CARD, "fieldname": "status", "value": "Closed",
    }));
}

#[test]
fn dragging_a_legacy_kanban_card_writes_both_column_orders() {
    drag_to_closed(false, UPDATE_ORDER, json!({
        "board_name": BOARD, "docname": OPEN_CARD, "from_colname": "Open", "to_colname": "Closed",
        "from_order": ["TODO-OPEN-OTHER"],
        "to_order": [CLOSED_CARD, OPEN_CARD, "TODO-CLOSED-OTHER"],
    }));
}

fn drag_to_closed(v2: bool, method: &'static str, args: Value) {
    run_ui(move |events| {
        let server = DeskServer::new(move |request| {
            if request.route == method {
                assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), args);
                DeskReply::json(json!({"message": {"name": OPEN_CARD, "status": "Closed"}}))
            } else {
                DeskReply::json(json!({"message": {}}))
            }
        });
        let fixture = DeskFixture::signed_in(
            &server.url,
            Route::Kanban {
                doctype: DOCTYPE.into(),
                board: BOARD.into(),
            },
        );
        let app = &fixture.app;
        app.window()
            .set_size(slint::LogicalSize::new(1366.0, 768.0));
        {
            let mut desk = fixture.desk.borrow_mut();
            desk.views.active_doctype = DOCTYPE.into();
            desk.views.active_view = FrappeViewMode::Kanban;
            desk.views.kanban = kanban_state(v2);
            sync_views_to_ui(app, &desk);
        }
        app.show().unwrap();
        events.until("kanban card and closed lane", || {
            visible_element(app, OPEN_CARD).is_some()
                && ElementHandle::find_by_accessible_label(app, "Closed").any(|element| {
                    let size = element.size();
                    element.computed_opacity() > 0.0 && size.width > 100.0 && size.height > 100.0
                })
        });

        let source = visible_element(app, OPEN_CARD).expect("visible source card");
        let destination = visible_element(app, CLOSED_CARD).expect("visible destination card");
        let origin = destination.absolute_position();
        let size = destination.size();
        let target = LogicalPosition::new(
            origin.x + size.width / 2.0,
            origin.y + 0.75 * size.height,
        );
        let before = server.requests.lock().unwrap().len();
        if v2 {
            source.mock_drag(target, PointerEventButton::Left);
        } else {
            slint::platform::update_timers_and_animations();
            let origin = source.absolute_position();
            let size = source.size();
            let start = LogicalPosition::new(origin.x + size.width / 2.0, origin.y + size.height / 2.0);
            let button = PointerEventButton::Left;
            app.window().dispatch_event(WindowEvent::PointerPressed { position: start, button });
            app.window().dispatch_event(WindowEvent::PointerMoved {
                position: LogicalPosition::new(start.x + 12.0, start.y),
            });
            app.window().dispatch_event(WindowEvent::PointerReleased { position: target, button });
        }

        assert!(app.get_kanban_loading());
        events.until("Kanban drop", || !app.get_kanban_loading());
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), before + 1);
        assert_eq!(requests[before].route, method);
        let source = app.get_kanban_columns().row_data(0).unwrap();
        let destination = app.get_kanban_columns().row_data(1).unwrap();
        assert_eq!(source.cards.row_count(), 0);
        assert_eq!(destination.cards.row_data(0).unwrap().name, CLOSED_CARD);
        assert_eq!(destination.cards.row_data(1).unwrap().name, OPEN_CARD);
        assert_eq!(destination.cards.row_data(1).unwrap().column_name, "Closed");
    });
}

#[test]
fn kanban_v2_uses_the_saved_column_and_removes_cards_saved_off_board() {
    run_ui(|events| {
        for saved in ["Open", "Archived"] {
            let server = DeskServer::new(move |request| {
                if request.route != SET_VALUE {
                    return DeskReply::json(json!({}));
                }
                assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), json!({
                    "doctype": DOCTYPE, "name": OPEN_CARD, "fieldname": "status", "value": "Closed",
                }));
                DeskReply::json(json!({"message": {"name": OPEN_CARD, "status": saved}}))
            });
            let fixture = DeskFixture::signed_in(&server.url, Route::Kanban {
                doctype: DOCTYPE.into(), board: BOARD.into(),
            });
            let app = &fixture.app;
            {
                let mut desk = fixture.desk.borrow_mut();
                desk.views.active_doctype = DOCTYPE.into();
                desk.views.active_view = FrappeViewMode::Kanban;
                let mut kanban = kanban_state(true);
                kanban.columns[0].cards.insert(0, card("TODO-OPEN-OTHER", "Open"));
                kanban.columns[0].count_text = "2".into();
                desk.views.kanban = kanban;
                sync_views_to_ui(app, &desk);
            }
            app.invoke_kanban_card_moved(OPEN_CARD.into(), "Open".into(), "Closed".into(), 0.0);
            assert!(app.get_kanban_loading());
            events.until("Kanban v2 saved column", || !app.get_kanban_loading());
            let open = app.get_kanban_columns().row_data(0).unwrap();
            let closed = app.get_kanban_columns().row_data(1).unwrap();
            assert_eq!(closed.cards.row_count(), 1);
            assert_eq!(closed.count_text, "1");
            let expected = if saved == "Open" { vec![OPEN_CARD, "TODO-OPEN-OTHER"] }
                else { vec!["TODO-OPEN-OTHER"] };
            assert_eq!(open.cards.iter().map(|card| card.name.to_string()).collect::<Vec<_>>(), expected);
            assert_eq!(open.count_text.to_string(), expected.len().to_string());
            assert_eq!(app.get_view_error_message(), "The card was saved in another column");
            assert_eq!(server.requests.lock().unwrap().iter().filter(|request| request.route == SET_VALUE).count(), 1);
        }
    });
}

#[test]
fn dragging_within_a_legacy_kanban_lane_persists_the_new_order() {
    run_ui(|events| {
        const OTHER: &str = "TODO-OPEN-OTHER";
        let server = DeskServer::new(|request| {
            if request.route == UPDATE_ORDER {
                let order = [OTHER, OPEN_CARD, "TODO-NOT-LOADED"];
                assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), json!({
                    "board_name": BOARD, "docname": OPEN_CARD,
                    "from_colname": "Open", "to_colname": "Open",
                    "from_order": order, "to_order": order,
                }));
            }
            DeskReply::json(json!({"message": {}}))
        });
        let fixture = DeskFixture::signed_in(&server.url, Route::Kanban {
            doctype: DOCTYPE.into(), board: BOARD.into(),
        });
        let app = &fixture.app;
        app.window().set_size(slint::LogicalSize::new(1366.0, 768.0));
        {
            let mut desk = fixture.desk.borrow_mut();
            desk.views.active_doctype = DOCTYPE.into();
            desk.views.active_view = FrappeViewMode::Kanban;
            let mut kanban = kanban_state(false);
            kanban.columns[0].cards.push(card(OTHER, "Open"));
            kanban.columns[0].count_text = "3".into();
            kanban.boards[0].columns[0].order.push("TODO-NOT-LOADED".into());
            desk.views.kanban = kanban;
            sync_views_to_ui(app, &desk);
        }
        app.show().unwrap();
        events.until("both open cards", || visible_element(app, OTHER).is_some());
        let source = visible_element(app, OPEN_CARD).unwrap();
        let destination = visible_element(app, OTHER).unwrap();
        let origin = destination.absolute_position();
        let size = destination.size();
        let before = server.requests.lock().unwrap().len();
        source.mock_drag(
            LogicalPosition::new(origin.x + size.width / 2.0, origin.y + 0.75 * size.height),
            PointerEventButton::Left,
        );
        events.until("in-lane drop", || !app.get_kanban_loading());
        let lane = app.get_kanban_columns().row_data(0).unwrap();
        assert_eq!(lane.cards.row_data(0).unwrap().name, OTHER);
        assert_eq!(lane.cards.row_data(1).unwrap().name, OPEN_CARD);
        assert_eq!(lane.count_text, "3");
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), before + 1);
        assert_eq!(requests[before].route, UPDATE_ORDER);
    });
}
