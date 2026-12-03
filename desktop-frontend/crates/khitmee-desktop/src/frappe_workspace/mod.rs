pub mod controller;
pub mod state;

pub use controller::{
    format_number_card_value_display, workspace_icon_key, AwesomebarItemViewModel, NumberCardValueDisplay,
    WorkspaceChartCardViewModel, WorkspaceController, WorkspaceLinkCardGroupViewModel,
    WorkspaceLinkEntryViewModel, WorkspaceNumberCardViewModel, WorkspaceShortcutViewModel,
    WorkspaceSidebarViewModel, WorkspaceViewSnapshot,
};
pub use state::{
    awesomebar_result_to_target, default_config_path, load_remembered_server,
    save_remembered_server, AwesomebarActivation, AwesomebarState, LoginFormState,
    RememberedServerConfig, WorkspaceNavigationTarget, WorkspaceState, AWESOMEBAR_MAX_RESULTS,
    DEFAULT_SERVER_URL,
};

#[cfg(test)]
mod tests {
    use super::*;
    use khitmee_erp::workspace::{
        parse_workspace_page, parse_workspace_sidebar_items, AwesomebarResult,
        AwesomebarResultKind, SessionInfo,
    };
    use serde_json::json;

    #[test]
    fn login_form_validation_and_session_lifecycle() {
        let mut form = LoginFormState::new("http://127.0.0.1:18087/");
        assert!(form.validate().is_err());

        form.username = "Administrator".to_owned();
        form.password = "admin".to_owned();
        let (url, user) = form.validate().expect("valid credentials");
        assert_eq!(url, "http://127.0.0.1:18087");
        assert_eq!(user, "Administrator");

        form.mark_authenticated(&SessionInfo {
            user: "Administrator".to_owned(),
            full_name: Some("System Admin".to_owned()),
            base_url: "http://127.0.0.1:18087".to_owned(),
            authenticated: true,
        });
        assert!(form.authenticated);
        assert!(form.password.is_empty());
        assert_eq!(form.user_display_name(), "System Admin");

        form.mark_logged_out();
        assert!(!form.authenticated);
        assert_eq!(form.user_display_name(), "Guest");
    }

    #[test]
    fn remembered_server_roundtrips_through_disk() {
        let dir = std::env::temp_dir().join("khitmee_workspace_test_cfg");
        let path = dir.join("server_config.json");
        let cfg = RememberedServerConfig {
            server_url: "http://127.0.0.1:18087".to_owned(),
            last_username: "Administrator".to_owned(),
            remember_server: true,
            dark_mode: true,
        };
        save_remembered_server(&path, &cfg).expect("save config");
        let loaded = load_remembered_server(&path).expect("load config");
        assert_eq!(loaded, cfg);
        assert!(loaded.dark_mode);
        let legacy: RememberedServerConfig = serde_json::from_str(
            r#"{"server_url":"http://127.0.0.1:18087","last_username":"Administrator","remember_server":true}"#,
        )
        .expect("legacy config without dark_mode deserializes");
        assert!(!legacy.dark_mode);

        let controller = WorkspaceController::with_config_path("http://localhost:8000", path.clone());
        assert_eq!(controller.login.server_url, "http://127.0.0.1:18087");
        assert_eq!(controller.login.username, "Administrator");
        let _ = std::fs::remove_file(&path);
    }


    #[test]
    fn dark_mode_toggle_persists_in_remembered_server_config() {
        let path = std::env::temp_dir().join("khitmee_workspace_dark_mode_cfg.json");
        let _ = std::fs::remove_file(&path);
        let mut controller = WorkspaceController::with_config_path(
            "http://127.0.0.1:18087",
            path.clone(),
        );
        assert!(!controller.dark_mode());
        assert!(controller.toggle_dark_mode().expect("toggle dark mode"));
        assert!(controller.dark_mode());
        let loaded = load_remembered_server(&path).expect("load dark mode config");
        assert!(loaded.dark_mode);
        let controller = WorkspaceController::with_config_path(
            "http://127.0.0.1:18087",
            path.clone(),
        );
        assert!(controller.dark_mode());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn workspace_snapshot_and_navigation_targets_project_cleanly() {
        let mut controller = WorkspaceController::with_config_path(
            "http://127.0.0.1:18087",
            std::env::temp_dir().join("khitmee_nonexistent_cfg.json"),
        );
        let sidebar = parse_workspace_sidebar_items(&json!({
            "pages": [
                { "name": "Accounting", "label": "Accounting", "module": "Accounts", "sequence_id": 1.0 },
                { "name": "Stock", "label": "Stock", "module": "Stock", "parent_page": "Accounting", "sequence_id": 2.0 }
            ]
        }));
        let page = parse_workspace_page(
            "Accounting",
            &json!({
                "title": "Accounting",
                "shortcuts": {
                    "items": [
                        { "label": "Chart of Accounts", "link_to": "Account", "type": "DocType", "doc_view": "Tree", "count": 18, "color": "Green" },
                        { "label": "General Ledger", "link_to": "General Ledger", "type": "Report" }
                    ]
                },
                "number_cards": {
                    "items": [
                        { "number_card_name": "Outgoing Bills", "label": "Outgoing Bills", "document_type": "Sales Invoice", "value": 9876, "color": "Blue" }
                    ]
                },
                "cards": {
                    "items": [
                        {
                            "label": "Masters",
                            "links": [
                                { "label": "Customer", "link_to": "Customer", "link_type": "DocType" }
                            ]
                        }
                    ]
                },
                "charts": {
                    "items": [
                        { "chart_name": "Revenue", "label": "Revenue", "type": "Bar", "values": [20.0, 50.0, 100.0], "labels": ["Jan", "Feb", "Mar"], "series_name": "Revenue" }
                    ]
                }
            }),
        );

        controller.workspace.set_sidebar_items(sidebar);
        controller.workspace.set_current_page(page);

        let snap = controller.snapshot();
        assert_eq!(snap.workspace_title, "Accounting");
        assert_eq!(snap.sidebar_items.len(), 2);
        assert!(snap.sidebar_items[0].active);
        assert_eq!(snap.sidebar_items[1].indent, 1);
        assert_eq!(snap.shortcuts.len(), 2);
        assert_eq!(snap.shortcuts[0].badge_theme, "green");
        assert_eq!(snap.number_cards[0].value_text, "9.9K");
        assert_eq!(snap.number_cards[0].full_value_text, "9,876");
        assert_eq!(snap.number_cards[0].icon, "clipboard-list");
        assert_eq!(snap.link_groups.len(), 1);
        assert_eq!(snap.links.len(), 1);
        assert_eq!(snap.charts.len(), 1);
        assert_eq!(snap.charts[0].points.len(), 3);
        assert!((snap.charts[0].points[2].ratio - 1.0).abs() < 0.001);
        assert_eq!(snap.charts[0].max_text, "100");
        assert_eq!(snap.charts[0].points[0].label, "Jan");
        assert_eq!(snap.charts[0].legend_text, "Revenue");

        assert_eq!(
            controller.handle_shortcut_click("DocType", "Account", "Tree"),
            WorkspaceNavigationTarget::DocTypeTree {
                doctype: "Account".to_owned()
            }
        );
        assert_eq!(
            controller.handle_shortcut_click("Report", "General Ledger", ""),
            WorkspaceNavigationTarget::Report {
                report_name: "General Ledger".to_owned()
            }
        );
        assert_eq!(
            controller.handle_link_click("DocType", "Customer"),
            WorkspaceNavigationTarget::DocTypeList {
                doctype: "Customer".to_owned(),
                view: None
            }
        );
    }

    #[test]
    fn workspace_icons_map_frappe_workspace_names_to_bundled_keys() {
        assert_eq!(workspace_icon_key("home", "Home", ""), "home");
        assert_eq!(workspace_icon_key("accounting", "Accounting", "Accounts"), "chart-column");
        assert_eq!(workspace_icon_key("selling", "Selling", "Selling"), "shopping-cart");
        assert_eq!(workspace_icon_key("stock", "Stock", "Stock"), "boxes");
        assert_eq!(workspace_icon_key("", "Unknown Workspace", ""), "file-text");
    }

    #[test]
    fn number_card_values_are_compact_with_grouped_full_values() {
        let defaults = khitmee_erp::sysdefaults::SysDefaults::default();

        let count = format_number_card_value_display("14,828", "Count", &defaults);
        assert_eq!(count.compact, "14.8K");
        assert_eq!(count.full, "14,828");
        assert_eq!(count.icon, "clipboard-list");

        let small_count = format_number_card_value_display("987", "Count", &defaults);
        assert_eq!(small_count.compact, "987");
        assert_eq!(small_count.full, "987");
    }

    #[test]
    fn currency_number_cards_use_compact_currency_and_full_currency_tooltip() {
        let defaults = khitmee_erp::sysdefaults::SysDefaults::default();

        let sum = format_number_card_value_display("35567862.52", "Sum", &defaults);
        assert_eq!(sum.compact, "35.6M MMK");
        assert_eq!(sum.full, "MMK 35,567,862.52");
        assert_eq!(sum.icon, "chart-column");
    }

    #[test]
    fn nonnumeric_number_card_values_survive_without_fabricating_zero() {
        let defaults = khitmee_erp::sysdefaults::SysDefaults::default();
        let display = format_number_card_value_display("No data", "Sum", &defaults);
        assert_eq!(display.compact, "No data");
        assert_eq!(display.full, "No data");
    }

    #[test]
    fn number_card_displays_a_dash_for_the_legacy_empty_value() {
        let defaults = khitmee_erp::sysdefaults::SysDefaults::default();
        let display = format_number_card_value_display("â€”", "", &defaults);
        assert_eq!(display.compact, "—");
        assert_eq!(display.full, "—");
    }

    #[test]
    fn awesomebar_keyboard_navigation_wraps_and_activates_target() {
        let mut controller = WorkspaceController::with_config_path(
            "http://127.0.0.1:18087",
            std::env::temp_dir().join("khitmee_nonexistent_cfg2.json"),
        );
        controller.workspace.set_sidebar_items(parse_workspace_sidebar_items(&json!({
            "pages": [
                { "name": "Accounting", "label": "Accounting", "module": "Accounts", "sequence_id": 1.0 },
                { "name": "Stock", "label": "Stock", "module": "Stock", "sequence_id": 2.0 }
            ]
        })));
        controller.open_awesomebar();
        assert!(controller.awesomebar.open);
        assert_eq!(controller.awesomebar.visible_results.len(), 2);

        controller.awesomebar.set_remote_results(vec![AwesomebarResult {
            title: "ACC-SINV-2026-0001".to_owned(),
            subtitle: "Sales Invoice".to_owned(),
            kind: AwesomebarResultKind::Document,
            route_type: "Form".to_owned(),
            doctype: "Sales Invoice".to_owned(),
            target: "ACC-SINV-2026-0001".to_owned(),
            score: 120,
        }]);
        assert_eq!(controller.awesomebar.selected_index, 0);

        // Wrap upward from 0 to last item
        controller.move_awesomebar_selection(-1);
        assert_eq!(
            controller.awesomebar.selected_index,
            controller.awesomebar.visible_results.len() - 1
        );

        // Move down wraps back to 0 (the highest-scored document)
        controller.move_awesomebar_selection(1);
        assert_eq!(controller.awesomebar.selected_index, 0);

        let target = controller.activate_awesomebar(None).expect("activated target");
        assert!(!controller.awesomebar.open);
        assert_eq!(
            target,
            WorkspaceNavigationTarget::DocumentForm {
                doctype: "Sales Invoice".to_owned(),
                name: "ACC-SINV-2026-0001".to_owned()
            }
        );
    }

    #[test]
    fn awesomebar_global_search_is_explicit_and_ignores_stale_results() {
        let mut controller = WorkspaceController::new(DEFAULT_SERVER_URL);
        controller.install_awesomebar_catalog(Default::default());
        controller.open_awesomebar();
        controller.query_awesomebar("KM-BUNDLE");
        assert!(controller.begin_awesomebar_hook().is_none());
        assert!(matches!(
            controller.awesomebar.activate_action(None),
            Some(AwesomebarActivation::GlobalSearch(query)) if query == "KM-BUNDLE"
        ));
        let stale = controller.awesomebar.revision;
        controller.query_awesomebar("general ledger");
        controller.finish_awesomebar_results(
            stale,
            vec![AwesomebarResult {
                title: "Stale item".into(),
                subtitle: String::new(),
                kind: AwesomebarResultKind::Document,
                route_type: "Form".into(),
                doctype: "Item".into(),
                target: "Stale item".into(),
                score: 9_999,
            }],
        );
        assert_eq!(
            controller.awesomebar.visible_results[0].title,
            "Search for general ledger"
        );
    }
}
