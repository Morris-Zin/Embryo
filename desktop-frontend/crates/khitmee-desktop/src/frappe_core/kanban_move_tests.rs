use super::desktop_test_support::*;
use super::*;
use crate::frappe_views::kanban::{
    KanbanCardViewModel, KanbanColumnViewModel, KanbanViewState,
};
use i_slint_backend_testing::ElementHandle;
use khitmee_erp::views::{KanbanBoard, KanbanColumn};
use serde_json::{json, Value};
use slint::platform::{PointerEventButton, WindowEvent};
use slint::LogicalPosition;

const SET_VALUE: &str = "POST /api/method/frappe.client.set_value";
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

fn kanban_state() -> KanbanViewState {
    let columns = vec![
        KanbanColumn {
            column_name: "Open".into(),
            status: "Active".into(),
            indicator: "Orange".into(),
            order: vec![],
        },
        KanbanColumn {
            column_name: "Closed".into(),
            status: "Active".into(),
            indicator: "Green".into(),
            order: vec![],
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
        use_kanban_v2: true,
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

fn visible_lane(app: &AppWindow, name: &str) -> ElementHandle {
    ElementHandle::find_by_accessible_label(app, name)
        .find(|element| {
            let size = element.size();
            element.computed_opacity() > 0.0 && size.width > 100.0 && size.height > 100.0
        })
        .unwrap_or_else(|| panic!("missing visible Kanban lane {name:?}"))
}

fn drag_like_slint_mcp(app: &AppWindow, source: &ElementHandle, target: LogicalPosition) {
    let origin = source.absolute_position();
    let size = source.size();
    let start = LogicalPosition::new(origin.x + size.width / 2.0, origin.y + size.height / 2.0);
    let button = PointerEventButton::Left;
    app.window()
        .dispatch_event(WindowEvent::PointerMoved { position: start });
    app.window()
        .dispatch_event(WindowEvent::PointerPressed { position: start, button });
    let dx = target.x - start.x;
    let dy = target.y - start.y;
    let distance = (dx * dx + dy * dy).sqrt();
    let steps = (distance / 5.0).ceil().max(1.0) as usize;
    for step in 1..=steps {
        let position = LogicalPosition::new(
            start.x + dx * step as f32 / steps as f32,
            start.y + dy * step as f32 / steps as f32,
        );
        app.window()
            .dispatch_event(WindowEvent::PointerMoved { position });
    }
    app.window()
        .dispatch_event(WindowEvent::PointerMoved { position: target });
    app.window()
        .dispatch_event(WindowEvent::PointerReleased { position: target, button });
}

#[test]
fn dragging_a_card_to_the_closed_lane_writes_its_status() {
    run_ui(|events| {
        let server = DeskServer::new(|request| match request.route.as_str() {
            SET_VALUE => DeskReply::json(json!({"message": {"name": OPEN_CARD}})),
            _ => DeskReply::json(json!({"message": {}})),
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
            desk.views.kanban = kanban_state();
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
        let lane = visible_lane(app, "Closed");
        let lane_origin = lane.absolute_position();
        let lane_size = lane.size();
        let target = LogicalPosition::new(
            lane_origin.x + lane_size.width / 2.0,
            lane_origin.y + 56.0f32.min(lane_size.height / 2.0),
        );
        source.mock_drag(target, PointerEventButton::Left);

        events.until("kanban status write", || {
            server
                .requests
                .lock()
                .unwrap()
                .iter()
                .any(|request| request.route == SET_VALUE)
        });
        let requests = server.requests.lock().unwrap();
        let write = requests
            .iter()
            .find(|request| request.route == SET_VALUE)
            .expect("status write request");
        let body: Value = serde_json::from_str(&write.body).unwrap();
        assert_eq!(
            body,
            json!({
                "doctype": DOCTYPE,
                "name": OPEN_CARD,
                "fieldname": "status",
                "value": "Closed",
            })
        );
    });
}
