use crate::frappe_core::Route;
use crate::frappe_workspace::WorkspaceNavigationTarget;

pub fn frappe_slug(value: &str) -> String {
    value
        .trim()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("-")
        .to_lowercase()
}

fn percent_encode(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(*byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn percent_decode(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return None;
            }
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).ok()?;
            decoded.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

fn encoded_slug(value: &str) -> String {
    percent_encode(&frappe_slug(value))
}

pub fn route_to_frappe_path(route: &Route) -> String {
    match route {
        Route::Home { workspace } if workspace.trim().is_empty() => "/app".to_owned(),
        Route::Home { workspace } => format!("/app/{}", encoded_slug(workspace)),
        Route::List { doctype } => format!("/app/{}", encoded_slug(doctype)),
        Route::Form { doctype, name } if name.trim().is_empty() => {
            format!("/app/{}", encoded_slug(doctype))
        }
        Route::Form { doctype, name } => {
            format!("/app/{}/{}", encoded_slug(doctype), percent_encode(name))
        }
        Route::NewForm { doctype } => format!("/app/{}/new", encoded_slug(doctype)),
        Route::Tree { doctype } => format!("/app/{}/view/tree", encoded_slug(doctype)),
        Route::Report { name } => format!("/app/query-report/{}", percent_encode(name)),
        Route::Dashboard { doctype } => format!("/app/{}/view/dashboard", encoded_slug(doctype)),
        Route::Kanban { doctype, board } if board.trim().is_empty() => {
            format!("/app/{}/view/kanban", encoded_slug(doctype))
        }
        Route::Kanban { doctype, board } => format!(
            "/app/{}/view/kanban/{}",
            encoded_slug(doctype),
            percent_encode(board)
        ),
        Route::Calendar { doctype } => format!("/app/{}/view/calendar", encoded_slug(doctype)),
        Route::Print {
            doctype,
            name,
            format: _,
        } => format!(
            "/app/print/{}/{}",
            encoded_slug(doctype),
            percent_encode(name)
        ),
        Route::Counter(1) => "/app/khitmee-stock-transfer".to_owned(),
        Route::Counter(2) => "/app/khitmee-sales/invoices".to_owned(),
        Route::Counter(3) => "/app/khitmee-sales/invoice-detail".to_owned(),
        Route::Counter(_) => "/app/khitmee-sales".to_owned(),
        Route::Login => "/login".to_owned(),
    }
}

fn decode_segments(path: &str) -> Option<Vec<String>> {
    let path = path.split(['?', '#']).next().unwrap_or_default();
    let mut segments = Vec::new();
    for segment in path.trim_matches('/').split('/') {
        if segment.is_empty() {
            continue;
        }
        segments.push(percent_decode(segment)?);
    }
    Some(segments)
}

fn unslug(value: &str) -> String {
    value
        .split('-')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn slug_in_workspace(slug: &str, workspace_slugs: &[String]) -> bool {
    workspace_slugs.iter().any(|workspace| workspace == slug)
}

pub fn route_from_frappe_path(path: &str, workspace_slugs: &[String]) -> Option<Route> {
    let segments = decode_segments(path)?;
    if segments.is_empty() {
        return None;
    }
    if segments[0] == "login" {
        return Some(Route::Login);
    }
    if segments[0] != "app" {
        return None;
    }
    if segments.len() == 1 {
        return Some(Route::Home {
            workspace: String::new(),
        });
    }
    if segments.len() >= 3 && segments[1] == "query-report" {
        return Some(Route::Report {
            name: segments[2..].join("/"),
        });
    }
    if segments.len() >= 4 && segments[1] == "print" {
        return Some(Route::Print {
            doctype: unslug(&segments[2]),
            name: segments[3..].join("/"),
            format: String::new(),
        });
    }
    if segments.len() == 2 {
        if segments[1] == "khitmee-sales" {
            return Some(Route::Counter(0));
        }
        if segments[1] == "khitmee-stock-transfer" {
            return Some(Route::Counter(1));
        }
        if slug_in_workspace(&segments[1], workspace_slugs) {
            return Some(Route::Home {
                workspace: unslug(&segments[1]),
            });
        }
        return Some(Route::List {
            doctype: unslug(&segments[1]),
        });
    }
    if segments.len() == 3 && segments[1] == "khitmee-sales" {
        return Some(match segments[2].as_str() {
            "invoices" => Route::Counter(2),
            "invoice-detail" => Route::Counter(3),
            _ => Route::Counter(0),
        });
    }
    if segments.len() == 3 && segments[1] == "khitmee-stock-transfer" {
        return Some(Route::Counter(1));
    }
    let doctype = unslug(&segments[1]);
    if segments.len() == 3 {
        return if segments[2] == "new" {
            Some(Route::NewForm { doctype })
        } else {
            Some(Route::Form {
                doctype,
                name: segments[2].clone(),
            })
        };
    }
    if segments.len() >= 4 && segments[2] == "view" {
        return match segments[3].as_str() {
            "tree" => Some(Route::Tree { doctype }),
            "dashboard" => Some(Route::Dashboard { doctype }),
            "kanban" => Some(Route::Kanban {
                doctype,
                board: segments.get(4).cloned().unwrap_or_default(),
            }),
            "calendar" => Some(Route::Calendar { doctype }),
            "list" => Some(Route::List { doctype }),
            _ => None,
        };
    }
    if segments.len() > 3 {
        return Some(Route::Form {
            doctype,
            name: segments[2..].join("/"),
        });
    }
    None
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
        Route::List { doctype }
        | Route::NewForm { doctype }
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
        Route::Home { .. } | Route::Counter(_) | Route::Login => {}
    }
    launch
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frappe_slug_matches_desk_shape() {
        assert_eq!(frappe_slug("Sales Invoice"), "sales-invoice");
        assert_eq!(frappe_slug("  Item   Group  "), "item-group");
    }

    #[test]
    fn list_route_round_trips_as_desk_path() {
        let route = Route::List {
            doctype: "Sales Invoice".to_owned(),
        };
        let path = route_to_frappe_path(&route);
        assert_eq!(path, "/app/sales-invoice");
        assert_eq!(route_from_frappe_path(&path, &[]), Some(route));
    }

    #[test]
    fn form_route_round_trips_with_encoded_name() {
        let route = Route::Form {
            doctype: "Sales Invoice".to_owned(),
            name: "ACC/SINV 2026".to_owned(),
        };
        let path = route_to_frappe_path(&route);
        assert_eq!(path, "/app/sales-invoice/ACC%2FSINV%202026");
        assert_eq!(route_from_frappe_path(&path, &[]), Some(route));
    }

    #[test]
    fn report_and_print_round_trip() {
        let report = Route::Report {
            name: "General Ledger".to_owned(),
        };
        assert_eq!(
            route_from_frappe_path(&route_to_frappe_path(&report), &[]),
            Some(report)
        );
        let print = Route::Print {
            doctype: "Sales Invoice".to_owned(),
            name: "ACC-SINV-1".to_owned(),
            format: "Standard".to_owned(),
        };
        assert_eq!(
            route_from_frappe_path(&route_to_frappe_path(&print), &[]),
            Some(Route::Print {
                doctype: "Sales Invoice".to_owned(),
                name: "ACC-SINV-1".to_owned(),
                format: String::new(),
            })
        );
    }

    #[test]
    fn workspace_slugs_disambiguate_two_segment_paths() {
        assert_eq!(
            route_from_frappe_path("/app/accounts", &["accounts".to_owned()]),
            Some(Route::Home {
                workspace: "Accounts".to_owned()
            })
        );
        assert_eq!(
            route_from_frappe_path("/app/sales-invoice", &["accounts".to_owned()]),
            Some(Route::List {
                doctype: "Sales Invoice".to_owned()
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
