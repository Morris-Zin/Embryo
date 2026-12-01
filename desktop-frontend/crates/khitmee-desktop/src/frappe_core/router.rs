// Khitmee Desktop native Frappe rendering engine.
#![allow(dead_code)]

/// Canonical route mapping for `AppWindow.current-screen`.
///
/// Screen IDs are shared across all shards:
/// - `0` / `4`: Counter Sales
/// - `1`: Counter Stock Transfer
/// - `2`: Legacy Invoice List
/// - `3`: Legacy Invoice Detail
/// - `5`: `FrappeListView`
/// - `6`: `FrappeFormView`
/// - `7`: `FrappeTreeView`
/// - `8`: `FrappeLoginView`
/// - `9`: `FrappeWorkspaceView`
/// - `10`: `FrappeReportView`
/// - `11`: `FrappeDashboardView`
/// - `12`: `FrappeKanbanView`
/// - `13`: `FrappeCalendarView`
/// - `14`: `FrappePrintPreviewView`
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    Home {
        workspace: String,
    },
    List {
        doctype: String,
    },
    Form {
        doctype: String,
        name: String,
    },
    NewForm {
        doctype: String,
    },
    Tree {
        doctype: String,
    },
    Report {
        name: String,
    },
    Dashboard {
        doctype: String,
    },
    Kanban {
        doctype: String,
        board: String,
    },
    Calendar {
        doctype: String,
    },
    Print {
        doctype: String,
        name: String,
        format: String,
    },
    Counter(i32),
    Login,
}

impl Route {
    pub fn screen_id(&self) -> i32 {
        match self {
            Self::Home { .. } => 9,
            Self::List { .. } => 5,
            Self::Form { .. } | Self::NewForm { .. } => 6,
            Self::Tree { .. } => 7,
            Self::Report { .. } => 10,
            Self::Dashboard { .. } => 11,
            Self::Kanban { .. } => 12,
            Self::Calendar { .. } => 13,
            Self::Print { .. } => 14,
            Self::Counter(screen) => *screen,
            Self::Login => 8,
        }
    }

    pub fn is_frappe_screen(screen_id: i32) -> bool {
        matches!(screen_id, 5..=14)
    }

    pub fn uses_shell(&self) -> bool {
        Self::is_frappe_screen(self.screen_id())
    }

    pub fn from_screen_id(screen_id: i32) -> Option<Self> {
        match screen_id {
            0..=4 => Some(Self::Counter(screen_id)),
            5 => Some(Self::List {
                doctype: String::new(),
            }),
            6 => Some(Self::Form {
                doctype: String::new(),
                name: String::new(),
            }),
            7 => Some(Self::Tree {
                doctype: String::new(),
            }),
            8 => Some(Self::Login),
            9 => Some(Self::Home {
                workspace: String::new(),
            }),
            10 => Some(Self::Report {
                name: String::new(),
            }),
            11 => Some(Self::Dashboard {
                doctype: String::new(),
            }),
            12 => Some(Self::Kanban {
                doctype: String::new(),
                board: String::new(),
            }),
            13 => Some(Self::Calendar {
                doctype: String::new(),
            }),
            14 => Some(Self::Print {
                doctype: String::new(),
                name: String::new(),
                format: String::new(),
            }),
            _ => None,
        }
    }

    pub fn page_title(&self) -> String {
        match self {
            Self::Home { workspace } if workspace.is_empty() => "Home".to_string(),
            Self::Home { workspace } => workspace.clone(),
            Self::List { doctype } => format!("{doctype} List"),
            Self::Form { doctype, name } if name.is_empty() => doctype.clone(),
            Self::Form { doctype, name } => format!("{doctype} / {name}"),
            Self::NewForm { doctype } => format!("New {doctype}"),
            Self::Tree { doctype } => format!("{doctype} Tree"),
            Self::Report { name } => name.clone(),
            Self::Dashboard { doctype } => format!("{doctype} Dashboard"),
            Self::Kanban { doctype, board } if board.is_empty() => format!("{doctype} Kanban"),
            Self::Kanban { doctype, board } => format!("{doctype} / {board}"),
            Self::Calendar { doctype } => format!("{doctype} Calendar"),
            Self::Print { doctype, name, .. } if name.is_empty() => format!("Print {doctype}"),
            Self::Print { doctype, name, .. } => format!("Print {doctype} / {name}"),
            Self::Counter(1) => "Stock Transfer".to_string(),
            Self::Counter(2) => "Invoices".to_string(),
            Self::Counter(3) => "Invoice Detail".to_string(),
            Self::Counter(_) => "Sales Counter".to_string(),
            Self::Login => "Login".to_string(),
        }
    }

    pub fn window_title(&self) -> String {
        format!("Khitmee ERPNext — {}", self.page_title())
    }

    pub fn breadcrumb(&self) -> String {
        match self {
            Self::Home { workspace } if workspace.is_empty() => "Home".to_string(),
            Self::Home { workspace } => format!("Home / {workspace}"),
            Self::List { doctype } => format!("Home / {doctype}"),
            Self::Form { doctype, name } if name.is_empty() => format!("Home / {doctype}"),
            Self::Form { doctype, name } => format!("Home / {doctype} / {name}"),
            Self::NewForm { doctype } => format!("Home / {doctype} / New"),
            Self::Tree { doctype } => format!("Home / {doctype} / Tree"),
            Self::Report { name } => format!("Home / Reports / {name}"),
            Self::Dashboard { doctype } => format!("Home / {doctype} / Dashboard"),
            Self::Kanban { doctype, board } if board.is_empty() => {
                format!("Home / {doctype} / Kanban")
            }
            Self::Kanban { doctype, board } => format!("Home / {doctype} / Kanban / {board}"),
            Self::Calendar { doctype } => format!("Home / {doctype} / Calendar"),
            Self::Print { doctype, name, .. } if name.is_empty() => {
                format!("Home / {doctype} / Print")
            }
            Self::Print { doctype, name, .. } => format!("Home / {doctype} / {name} / Print"),
            Self::Counter(_) | Self::Login => self.page_title(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Router {
    history: Vec<Route>,
    cursor: usize,
}

impl Router {
    pub fn new(initial: Route) -> Self {
        Self {
            history: vec![initial],
            cursor: 0,
        }
    }

    pub fn current(&self) -> &Route {
        &self.history[self.cursor]
    }

    pub fn navigate(&mut self, route: Route) -> &Route {
        if self.current() == &route {
            return self.current();
        }
        self.history.truncate(self.cursor + 1);
        self.history.push(route);
        self.cursor += 1;
        self.current()
    }

    pub fn back(&mut self) -> Option<&Route> {
        if self.can_go_back() {
            self.cursor -= 1;
            Some(self.current())
        } else {
            None
        }
    }

    pub fn forward(&mut self) -> Option<&Route> {
        if self.can_go_forward() {
            self.cursor += 1;
            Some(self.current())
        } else {
            None
        }
    }

    pub fn can_go_back(&self) -> bool {
        self.cursor > 0
    }

    pub fn can_go_forward(&self) -> bool {
        self.cursor + 1 < self.history.len()
    }

    pub fn history(&self) -> &[Route] {
        &self.history
    }

    pub fn alt_arrow(&mut self, alt: bool, right: bool) -> Option<&Route> {
        if !alt {
            return None;
        }
        if right {
            self.forward()
        } else {
            self.back()
        }
    }
}

impl Default for Router {
    fn default() -> Self {
        Self::new(Route::Home {
            workspace: String::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Route, Router};

    fn list(doctype: &str) -> Route {
        Route::List {
            doctype: doctype.to_string(),
        }
    }

    #[test]
    fn screen_ids_match_shell_contract() {
        assert_eq!(Route::Counter(0).screen_id(), 0);
        assert_eq!(Route::Counter(4).screen_id(), 4);
        assert_eq!(list("Sales Invoice").screen_id(), 5);
        assert_eq!(
            Route::Form {
                doctype: "Sales Invoice".into(),
                name: "SINV-0001".into()
            }
            .screen_id(),
            6
        );
        assert_eq!(
            Route::NewForm {
                doctype: "Item".into()
            }
            .screen_id(),
            6
        );
        assert_eq!(
            Route::Tree {
                doctype: "Account".into()
            }
            .screen_id(),
            7
        );
        assert_eq!(Route::Login.screen_id(), 8);
        assert_eq!(
            Route::Home {
                workspace: "Home".into()
            }
            .screen_id(),
            9
        );
        assert_eq!(
            Route::Report {
                name: "General Ledger".into()
            }
            .screen_id(),
            10
        );
        assert_eq!(
            Route::Dashboard {
                doctype: "Sales Invoice".into()
            }
            .screen_id(),
            11
        );
        assert_eq!(
            Route::Kanban {
                doctype: "Task".into(),
                board: "Default".into()
            }
            .screen_id(),
            12
        );
        assert_eq!(
            Route::Calendar {
                doctype: "Sales Invoice".into()
            }
            .screen_id(),
            13
        );
        assert_eq!(
            Route::Print {
                doctype: "Sales Invoice".into(),
                name: "SINV-0001".into(),
                format: "Standard".into()
            }
            .screen_id(),
            14
        );
    }

    #[test]
    fn navigate_pushes_history_and_truncates_forward_entries() {
        let mut router = Router::new(Route::Home {
            workspace: "Home".into(),
        });
        router.navigate(list("Sales Invoice"));
        router.navigate(list("Item"));
        assert_eq!(router.history().len(), 3);
        assert_eq!(router.back(), Some(&list("Sales Invoice")));
        assert_eq!(router.history().len(), 3);
        router.navigate(list("Customer"));
        assert_eq!(router.history().len(), 3);
        assert_eq!(router.current(), &list("Customer"));
        assert!(!router.can_go_forward());
    }

    #[test]
    fn duplicate_navigation_does_not_push_history() {
        let mut router = Router::new(Route::Home {
            workspace: "Home".into(),
        });
        router.navigate(list("Sales Invoice"));
        router.navigate(list("Sales Invoice"));
        assert_eq!(router.history().len(), 2);
    }

    #[test]
    fn back_and_forward_follow_browser_semantics() {
        let mut router = Router::new(Route::Home {
            workspace: "Home".into(),
        });
        assert_eq!(router.back(), None);
        router.navigate(list("Sales Invoice"));
        assert!(router.can_go_back());
        assert_eq!(
            router.back(),
            Some(&Route::Home {
                workspace: "Home".into()
            })
        );
        assert!(router.can_go_forward());
        assert_eq!(router.forward(), Some(&list("Sales Invoice")));
        assert_eq!(router.forward(), None);
    }

    #[test]
    fn alt_arrows_navigate_history() {
        let mut router = Router::new(Route::Home {
            workspace: "Home".into(),
        });
        router.navigate(list("Sales Invoice"));
        assert_eq!(router.alt_arrow(false, false), None);
        assert_eq!(
            router.alt_arrow(true, false),
            Some(&Route::Home {
                workspace: "Home".into()
            })
        );
        assert_eq!(router.alt_arrow(true, true), Some(&list("Sales Invoice")));
    }

    #[test]
    fn titles_and_breadcrumbs_include_route_context() {
        let route = Route::Print {
            doctype: "Sales Invoice".into(),
            name: "SINV-0001".into(),
            format: "Standard".into(),
        };
        assert_eq!(
            route.window_title(),
            "Khitmee ERPNext — Print Sales Invoice / SINV-0001"
        );
        assert_eq!(
            route.breadcrumb(),
            "Home / Sales Invoice / SINV-0001 / Print"
        );
    }

    #[test]
    fn every_shell_screen_id_roundtrips() {
        for id in 5..=14 {
            let route = Route::from_screen_id(id).expect("known shell screen");
            assert_eq!(route.screen_id(), id);
        }
        assert!(Route::from_screen_id(5).unwrap().uses_shell());
        assert!(Route::from_screen_id(14).unwrap().uses_shell());
        assert!(!Route::Counter(0).uses_shell());
    }
}
