use crate::frappe_core::Route;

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
        _ => Route::parse_with_tables(path, tables).ok(),
    }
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
    fn boot_registry_resolves_exact_desk_routes() {
        let mut tables = RouteTables::new();
        tables.extend_from_boot(&serde_json::json!({
            "user": { "can_read": ["GL Entry"] },
            "workspaces": { "pages": [{ "name": "GL Entry" }, { "name": "CRM" }] },
        }));
        for (path, expected) in [
            ("/app/crm", Route::Home { workspace: "CRM".into() }),
            ("/app/gl-entry/view/list", Route::List { doctype: "GL Entry".into() }),
            ("/app/gl-entry/new", Route::NewForm { doctype: "GL Entry".into() }),
            ("/app/gl-entry/view/kanban/Board%20Two", Route::Kanban {
                doctype: "GL Entry".into(),
                board: "Board Two".into(),
            }),
            ("/app/print/GL-Entry/ACC%2F1?print-format=Custom%20Format", Route::Print {
                doctype: "GL Entry".into(),
                name: "ACC/1".into(),
                format: "Custom Format".into(),
            }),
        ] {
            assert_eq!(route_from_frappe_path(path, &tables), Some(expected));
        }
    }
}
