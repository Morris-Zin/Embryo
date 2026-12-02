use crate::frappe_core::Route;
use crate::frappe_workspace::WorkspaceNavigationTarget;

pub use crate::frappe_core::router::frappe_router_slug as frappe_slug;
use crate::frappe_core::router::RouteTables;

pub fn route_to_frappe_path(route: &Route) -> String {
    match route {
        Route::Counter(1) => "/app/khitmee-stock-transfer".to_owned(),
        Route::Counter(2) => "/app/khitmee-sales/invoices".to_owned(),
        Route::Counter(3) => "/app/khitmee-sales/invoice-detail".to_owned(),
        Route::Counter(_) => "/app/khitmee-sales".to_owned(),
        Route::Login => "/login".to_owned(),
        route => route.format(),
    }
}

pub fn route_from_frappe_path(path: &str, tables: &RouteTables) -> Option<Route> {
    let path_without_query = path.split('?').next().unwrap_or_default();
    match path_without_query.trim_end_matches('/') {
        "/login" => Some(Route::Login),
        "/app/khitmee-sales" => Some(Route::Counter(0)),
        "/app/khitmee-stock-transfer" => Some(Route::Counter(1)),
        "/app/khitmee-sales/invoices" => Some(Route::Counter(2)),
        "/app/khitmee-sales/invoice-detail" => Some(Route::Counter(3)),
        list_view if list_view.ends_with("/view/list") => {
            let list_path = list_view.strip_suffix("/view/list")?;
            Route::parse_with_tables(list_path, tables).ok()
        }
        _ => Route::parse_with_tables(path, tables).ok(),
    }
}

pub fn navigation_target_for_route(route: &Route) -> Option<WorkspaceNavigationTarget> {
    match route {
        Route::Home { workspace } if workspace.trim().is_empty() => None,
        Route::Home { workspace } => Some(WorkspaceNavigationTarget::Workspace {
            name: workspace.clone(),
        }),
        Route::List { doctype } => Some(WorkspaceNavigationTarget::DocTypeList {
            doctype: doctype.clone(),
            view: None,
        }),
        Route::ListReport { doctype } => Some(WorkspaceNavigationTarget::DocTypeList {
            doctype: doctype.clone(),
            view: Some("report".to_owned()),
        }),
        Route::Page { page } => Some(WorkspaceNavigationTarget::Page {
            page_name: page.clone(),
        }),
        Route::Form { doctype, name } => Some(WorkspaceNavigationTarget::DocumentForm {
            doctype: doctype.clone(),
            name: name.clone(),
        }),
        Route::NewForm { doctype } => Some(WorkspaceNavigationTarget::DocTypeList {
            doctype: doctype.clone(),
            view: Some("new".to_owned()),
        }),
        Route::Tree { doctype } => Some(WorkspaceNavigationTarget::DocTypeTree {
            doctype: doctype.clone(),
        }),
        Route::Report { name } => Some(WorkspaceNavigationTarget::Report {
            report_name: name.clone(),
        }),
        Route::Dashboard { doctype } => Some(WorkspaceNavigationTarget::DocTypeList {
            doctype: doctype.clone(),
            view: Some("dashboard".to_owned()),
        }),
        Route::Kanban { doctype, .. } => Some(WorkspaceNavigationTarget::DocTypeList {
            doctype: doctype.clone(),
            view: Some("kanban".to_owned()),
        }),
        Route::Calendar { doctype } => Some(WorkspaceNavigationTarget::DocTypeList {
            doctype: doctype.clone(),
            view: Some("calendar".to_owned()),
        }),
        Route::Print { .. } | Route::Counter(_) | Route::Login => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LegacyRouteLaunch {
    pub initial_screen: i32,
    pub doctype: Option<String>,
    pub document: Option<String>,
    pub report: Option<String>,
}

pub fn legacy_launch_for_route(route: &Route) -> LegacyRouteLaunch {
    let mut launch = LegacyRouteLaunch {
        initial_screen: route.screen_id(),
        doctype: None,
        document: None,
        report: None,
    };
    match route {
        Route::NewForm { .. } | Route::ListReport { .. } => {
            // Legacy bootstrap cannot express these routes. Avoid loading an existing
            // document (or an unrelated report) while waiting for authentication.
            launch.initial_screen = Route::Home { workspace: String::new() }.screen_id();
        }
        Route::List { doctype }
        | Route::Tree { doctype }
        | Route::Dashboard { doctype }
        | Route::Kanban { doctype, .. }
        | Route::Calendar { doctype } => launch.doctype = Some(doctype.clone()),
        Route::Form { doctype, name } => {
            launch.doctype = Some(doctype.clone());
            launch.document = Some(name.clone());
        }
        Route::Print {
            doctype,
            name,
            format: _,
        } => {
            launch.doctype = Some(doctype.clone());
            launch.document = Some(name.clone());
        }
        Route::Report { name } => launch.report = Some(name.clone()),
        Route::Home { .. } | Route::Page { .. } | Route::Counter(_) | Route::Login => {}
    }
    launch
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frappe_slug_matches_desk_shape() {
        assert_eq!(frappe_slug("Sales Invoice"), "sales-invoice");
    }

    #[test]
    fn list_route_round_trips_as_desk_path() {
        let route = Route::List {
            doctype: "Sales Invoice".to_owned(),
        };
        let path = route_to_frappe_path(&route);
        assert_eq!(path, "/app/sales-invoice");
        assert_eq!(route_from_frappe_path(&path, &RouteTables::default()), Some(route));
    }

    #[test]
    fn form_route_round_trips_with_encoded_name() {
        let route = Route::Form {
            doctype: "Sales Invoice".to_owned(),
            name: "ACC/SINV 2026".to_owned(),
        };
        let path = route_to_frappe_path(&route);
        assert_eq!(path, "/app/sales-invoice/ACC%2FSINV%202026");
        assert_eq!(route_from_frappe_path(&path, &RouteTables::default()), Some(route));
    }

    #[test]
    fn report_and_print_round_trip() {
        let report = Route::Report {
            name: "General Ledger".to_owned(),
        };
        assert_eq!(
            route_from_frappe_path(&route_to_frappe_path(&report), &RouteTables::default()),
            Some(report)
        );
        let print = Route::Print {
            doctype: "Sales Invoice".to_owned(),
            name: "ACC-SINV-1".to_owned(),
            format: "Standard".to_owned(),
        };
        assert_eq!(
            route_from_frappe_path(&route_to_frappe_path(&print), &RouteTables::default()),
            Some(print)
        );
    }

    #[test]
    fn workspace_slugs_disambiguate_two_segment_paths() {
        let mut tables = RouteTables::new();
        tables.insert_workspace("Accounts");
        tables.insert_doctype("GL Entry");
        assert_eq!(
            route_from_frappe_path("/app/accounts", &tables),
            Some(Route::Home {
                workspace: "Accounts".to_owned()
            })
        );
        assert_eq!(
            route_from_frappe_path("/app/gl-entry", &tables),
            Some(Route::List {
                doctype: "GL Entry".to_owned()
            })
        );
    }

    #[test]
    fn legacy_launch_carries_route_context() {
        assert_eq!(
            legacy_launch_for_route(&Route::Form {
                doctype: "Sales Invoice".to_owned(),
                name: "ACC-SINV-1".to_owned(),
            }),
            LegacyRouteLaunch {
                initial_screen: 6,
                doctype: Some("Sales Invoice".to_owned()),
                document: Some("ACC-SINV-1".to_owned()),
                report: None,
            }
        );
    }

    #[test]
    fn navigation_target_reflects_forwarded_route() {
        let target = navigation_target_for_route(&Route::Form {
            doctype: "Sales Invoice".to_owned(),
            name: "ACC-SINV-0001".to_owned(),
        });
        assert_eq!(
            target,
            Some(WorkspaceNavigationTarget::DocumentForm {
                doctype: "Sales Invoice".to_owned(),
                name: "ACC-SINV-0001".to_owned(),
            })
        );
    }
}
